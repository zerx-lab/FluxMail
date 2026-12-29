//! Mail server discovery and configuration through the engine protocol, and
//! what goes with a removed account.

use fluxmail_proto::{
    Account, AccountId, AccountRemovalImpact, Command, EmailAddress, OutboxId, Query, Response,
    ServerSettings,
};

use super::{Message, Store};

impl Store {
    /// Whether to ask about removing the account `id`: `false` while an
    /// earlier request is still under way. [`Self::end_removal`] ends one.
    pub(crate) fn begin_removal(self, id: AccountId) -> bool {
        self.removals.with(|removals| {
            let begins = !removals.contains(&id);
            if begins {
                removals.push(id);
            }
            begins
        })
    }

    pub(crate) fn end_removal(self, id: AccountId) {
        self.removals
            .with(|removals| removals.retain(|known| *known != id));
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

    pub(crate) async fn configure_mail_servers(
        self,
        id: AccountId,
        settings: ServerSettings,
        password: String,
        review: Option<(&ServerSettings, &[OutboxId])>,
    ) -> Result<(), Message> {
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
            message => message.at(&servers, None),
        })
    }
}
