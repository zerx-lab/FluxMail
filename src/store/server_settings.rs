//! Mail server discovery and configuration through the engine protocol, and
//! what goes with a removed account.

use fluxmail_proto::{
    Account, AccountId, AccountRemovalImpact, Command, EmailAddress, Endpoint, OutboxId, Query,
    Response, ServerSettings,
};

use std::time::Duration;

use nsh_core::prelude::timer;

use super::{
    Message, Store,
    gmail::{Either, race},
};

/// How long saving new servers waits to learn their ManageSieve server. The
/// lookup asks many places in turn, and the form cannot be left meanwhile.
const FILTER_LOOKUP: Duration = Duration::from_secs(5);

/// The incoming server of `settings` and the ManageSieve server beside it, for
/// protocols that may have one.
fn filter_server(settings: &mut ServerSettings) -> Option<(&Endpoint, &mut Option<Endpoint>)> {
    match settings {
        ServerSettings::Imap(imap) => Some((&imap.incoming, &mut imap.sieve)),
        ServerSettings::Pop3(pop3) => Some((&pop3.incoming, &mut pop3.sieve)),
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => None,
    }
}

impl Store {
    /// Keep every removal control for this account disabled through the
    /// final release of downloads, including after the person cancels.
    pub(crate) fn removal_pending(self, id: AccountId) -> bool {
        self.removals.with(|removals| removals.contains(&id))
    }

    /// Whether to ask about removing the account `id`: `false` while an
    /// earlier request is still under way. [`Self::end_removal`] ends one.
    pub(crate) fn begin_removal(self, id: AccountId) -> bool {
        if self
            .removals
            .with_untracked(|removals| removals.contains(&id))
        {
            return false;
        }
        self.removals.update(|removals| removals.push(id));
        true
    }

    pub(crate) fn end_removal(self, id: AccountId) {
        self.removals
            .update(|removals| removals.retain(|known| *known != id));
    }

    /// Holds what the account would download while its removal is asked
    /// about; `false` lets it go on.
    pub(crate) async fn hold_downloads(self, id: AccountId, hold: bool) -> Result<(), Message> {
        self.send(Command::HoldDownloads { id, hold }).await
    }

    /// Lets every account asked about download again: the question of a
    /// hidden window may wait for days. An answer given after new mail came
    /// is refused, and can be asked again.
    pub(crate) fn release_held_downloads(self) {
        for id in self.removals.get_untracked() {
            self.run_operation(async move {
                if let Err(message) = self.hold_downloads(id, false).await {
                    self.report("notifications.remove_account", message);
                }
            });
        }
    }

    /// Get one fresh inventory, including changes not yet applied to UI caches.
    pub(crate) async fn removal_losses(
        self,
        account: &Account,
    ) -> Result<AccountRemovalImpact, Message> {
        match self
            .request(Query::AccountRemovalImpact(account.id))
            .await?
        {
            Response::AccountRemovalImpact(review)
                if review.account == account.id
                    && self.accounts.with_untracked(|accounts| {
                        accounts
                            .iter()
                            .any(|known| known.id == account.id && known.address == account.address)
                    }) =>
            {
                Ok(review)
            }
            Response::AccountRemovalImpact(_) => Err(Message::NotFound),
            _ => Err(Message::Internal(
                "unexpected removal review response".into(),
            )),
        }
    }

    pub(crate) fn server_settings_account(self, id: AccountId) -> Option<Account> {
        self.accounts
            .with(|accounts| accounts.iter().find(|account| account.id == id).cloned())
    }

    pub(crate) async fn discover_server_settings(
        self,
        address: EmailAddress,
    ) -> Result<Vec<ServerSettings>, Message> {
        match self.request(Query::ServerSettings { address }).await? {
            Response::ServerSettings(settings) => Ok(settings),
            _ => Err(Message::Internal(
                "unexpected server settings response".into(),
            )),
        }
    }

    /// Whether an account of `address` is already added, whatever its case.
    /// One a cancelled setup is about to remove does not count.
    pub(crate) fn has_account(self, address: &EmailAddress) -> bool {
        let same = |known: &EmailAddress| known.as_str().eq_ignore_ascii_case(address.as_str());
        let ending = self.cancelled_setups.with(|ending| ending.iter().any(same));
        self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .any(|account| same(&account.address) && !(ending && account.settings.is_none()))
        })
    }

    pub(crate) async fn outgoing_server_change(
        self,
        account: AccountId,
        settings: &ServerSettings,
    ) -> Result<Vec<OutboxId>, Message> {
        match self
            .request(Query::OutgoingServerChange {
                account,
                settings: Box::new(settings.clone()),
            })
            .await?
        {
            Response::OutgoingServerChange(ids) => Ok(ids),
            _ => Err(Message::Internal(
                "unexpected outgoing server change response".into(),
            )),
        }
    }

    /// Gives `settings` the ManageSieve server that goes with their incoming
    /// one, where the account had one and its new servers name none: without
    /// it the rules and the automatic reply on the server are out of reach.
    /// The password goes there too, so only the account's own domain can name
    /// it, and only beside the very incoming server chosen.
    async fn find_filter_server(self, id: AccountId, settings: &mut ServerSettings) {
        let Some((incoming, sieve)) = filter_server(settings).filter(|(_, sieve)| sieve.is_none())
        else {
            return;
        };
        let address = self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|account| account.id == id)
                .filter(|account| {
                    let settings = account.settings.as_ref();
                    settings.is_some_and(|settings| settings.sieve().is_some())
                })
                .map(|account| account.address.clone())
        });
        let Some(address) = address else {
            return;
        };
        match race(self.discover_server_settings(address), timer(FILTER_LOOKUP)).await {
            Either::First(Ok(found)) => {
                *sieve = found.into_iter().find_map(|mut found| {
                    let (named, sieve) = filter_server(&mut found)?;
                    named
                        .host
                        .eq_ignore_ascii_case(&incoming.host)
                        .then(|| sieve.take())
                        .flatten()
                });
            }
            Either::First(Err(error)) => {
                log::warn!("no filter server was looked up: {}", error.text());
            }
            Either::Second(()) => log::warn!("no filter server was found in time"),
        }
    }

    pub(crate) async fn configure_mail_servers(
        self,
        id: AccountId,
        mut settings: ServerSettings,
        password: String,
        review: Option<(&ServerSettings, &[OutboxId])>,
    ) -> Result<(), Message> {
        self.find_filter_server(id, &mut settings).await;
        let password = super::gmail::entered_secret(&settings, password);
        let servers = settings.clone();
        let command = match review {
            Some((previous, expected)) => Command::ConfigureAccountChecked {
                id,
                previous: Box::new(previous.clone()),
                settings,
                secret: Some(password),
                expected: expected.to_vec(),
            },
            None => Command::ConfigureAccount {
                id,
                settings,
                secret: Some(password),
            },
        };
        self.send(command).await.map_err(|message| match message {
            Message::Conflict if review.is_some() => Message::Conflict,
            // The account is known already: what conflicts is a message its
            // outgoing server has not answered for yet.
            Message::Conflict => Message::Label("accounts.server.submission_pending"),
            message => message.at(&servers, Some(id)),
        })
    }
}
