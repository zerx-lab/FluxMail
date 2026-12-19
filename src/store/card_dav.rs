//! CardDAV settings and discovery through the engine protocol.

use fluxmail_proto::{AccountId, CardDavSettings, Command, Query, Response};

use super::{Message, Store};

impl Store {
    /// The account's CardDAV settings, or `None` when it has no server.
    pub(crate) async fn card_dav(
        self,
        account: AccountId,
    ) -> Result<Option<CardDavSettings>, Message> {
        match self.request(Query::CardDav { account }).await? {
            Response::CardDav(settings) => Ok(settings),
            _ => Err(Message::Internal(
                "unexpected CardDAV settings response".to_owned(),
            )),
        }
    }

    /// Finds the account's CardDAV server: `username`/`password` when given,
    /// else the account's login and mail password.
    pub(crate) async fn discover_card_dav(
        self,
        account: AccountId,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<Option<CardDavSettings>, Message> {
        match self
            .request(Query::DiscoverCardDav {
                account,
                username,
                password,
            })
            .await?
        {
            Response::DiscoverCardDav(settings) => Ok(settings),
            _ => Err(Message::Internal(
                "unexpected CardDAV discovery response".to_owned(),
            )),
        }
    }

    /// Keeps the account's CardDAV server, or removes it with `None`.
    pub(crate) async fn set_card_dav(
        self,
        account: AccountId,
        settings: Option<CardDavSettings>,
        password: Option<String>,
    ) -> Result<(), Message> {
        self.send(Command::SetCardDav {
            account,
            settings,
            password,
        })
        .await
    }
}
