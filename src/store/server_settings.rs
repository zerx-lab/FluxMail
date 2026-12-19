//! Mail server discovery and configuration through the engine protocol.

use fluxmail_proto::{
    Account, AccountId, Command, EmailAddress, NewAccount, Query, Response, ServerSettings,
};

use super::{Message, Store, gmail};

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
    pub(crate) fn has_account(self, address: &EmailAddress) -> bool {
        self.accounts.with_untracked(|accounts| {
            accounts.iter().any(|account| {
                account
                    .address
                    .as_str()
                    .eq_ignore_ascii_case(address.as_str())
            })
        })
    }

    /// Adds an account with its servers in one go: the engine adds the
    /// address, the browser signs in where `settings` take OAuth 2.0, and
    /// the engine signs in with `settings` and `secret` before keeping
    /// them. Any failure removes the account again. `Ok` means the account
    /// syncs.
    pub(crate) async fn add_account_with_servers(
        self,
        display_name: &str,
        address: EmailAddress,
        settings: ServerSettings,
        secret: Option<String>,
    ) -> Result<(), Message> {
        let (reply, result) = async_channel::bounded(1);
        self.gmail_requests
            .get()
            .send(gmail::Request {
                account: NewAccount {
                    display_name: display_name.trim().to_owned(),
                    address,
                },
                setup: gmail::Setup::Servers { settings, secret },
                reply,
            })
            .await
            .map_err(|_| Message::NotReady)?;
        result.recv().await.map_err(|_| Message::NotReady)?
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
