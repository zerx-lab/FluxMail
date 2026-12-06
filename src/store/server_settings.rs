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

    pub(crate) async fn configure_mail_servers(
        self,
        id: AccountId,
        settings: ServerSettings,
        password: String,
    ) -> Result<(), Message> {
        self.send(Command::ConfigureAccount {
            id,
            settings,
            secret: Some(password),
        })
        .await
    }
}
