//! Mail server discovery and configuration through the engine protocol.

use fluxmail_proto::{Account, AccountId, Command, EmailAddress, Query, Response, ServerSettings};

use super::{Message, Store};

impl Store {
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
        .map_err(|message| message.at(&servers, None))
    }
}
