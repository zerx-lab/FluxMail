//! Mail server discovery and configuration through the engine protocol, and
//! what goes with a removed account.

use fluxmail_proto::{
    Account, AccountId, Command, EmailAddress, MailboxRole, OutboxItem, OutboxKind, Query,
    Response, ServerSettings,
};

use super::{Message, Store};

/// What only this device has of an account, lost when it is removed.
pub(crate) struct RemovalLosses {
    pub(crate) local: fluxmail_proto::LocalMailCoverage,
    /// Messages and drafts that have not reached a server.
    pub(crate) unsent: usize,
    /// Whether it has folders no server knows.
    pub(crate) local_folders: bool,
    /// Whether it has OpenPGP or S/MIME keys of the person's own.
    pub(crate) private_keys: bool,
    /// Whether one of its identities signs with a DKIM key kept here.
    pub(crate) signing_keys: bool,
}

/// Whether `item` is lost with its account: neither taken by a server for
/// everyone nor held by one until its time.
fn is_unsent(item: &OutboxItem) -> bool {
    let on_server = item.scheduled.is_some_and(|scheduled| scheduled.on_server)
        || item.undo.is_some_and(|undo| undo.on_server);
    let sent = item.accepted && !item.partial && item.undelivered.is_empty();
    item.kind == OutboxKind::SaveDraft || !(sent || on_server)
}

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

    pub(crate) async fn removal_losses(self, account: &Account) -> Result<RemovalLosses, Message> {
        let id = account.id;
        let private_keys = match self.request(Query::Keys).await? {
            Response::Keys(keys) => keys.iter().any(|key| key.secret && key.account == Some(id)),
            _ => return Err(Message::Internal("unexpected keys response".into())),
        };
        let mut signing_keys = false;
        let identities = self.identities().await?;
        for identity in identities.iter().filter(|known| known.account == id) {
            match self
                .request(Query::DkimKey {
                    identity: identity.id,
                })
                .await?
            {
                Response::DkimKey(key) => signing_keys = key.is_some(),
                _ => return Err(Message::Internal("unexpected DKIM key response".into())),
            }
            if signing_keys {
                break;
            }
        }
        let unsent = self.outbox.with_untracked(|items| {
            items
                .iter()
                .filter(|item| item.account == id && is_unsent(item))
                .count()
        });
        // Only a POP3 account keeps folders here; its inbox is the server's.
        let local_folders = matches!(account.settings, Some(ServerSettings::Pop3(_)))
            && self.mailboxes.with_untracked(|mailboxes| {
                mailboxes
                    .iter()
                    .any(|folder| folder.account == id && folder.role != MailboxRole::Inbox)
            });
        Ok(RemovalLosses {
            local: self
                .local_mail_coverage(fluxmail_proto::SearchScope::Account(id))
                .await?,
            unsent,
            local_folders,
            private_keys,
            signing_keys,
        })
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

    pub(crate) async fn configure_mail_servers(
        self,
        id: AccountId,
        settings: ServerSettings,
        password: String,
    ) -> Result<(), Message> {
        let servers = settings.clone();
        self.send(Command::ConfigureAccount {
            id,
            settings,
            secret: Some(password),
        })
        .await
        .map_err(|message| match message {
            // The account is known already: what conflicts is a message its
            // outgoing server has not answered for yet.
            Message::Conflict => Message::Label("accounts.server.submission_pending"),
            message => message.at(&servers, None),
        })
    }
}
