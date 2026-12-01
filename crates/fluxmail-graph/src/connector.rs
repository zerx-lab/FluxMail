use fluxmail_engine::{
    Credential, Login, RemoteError, RemoteErrorKind, StoreConnector, StoreSession,
};

use crate::http::Http;
use crate::session::GraphSession;

/// Where Microsoft Graph's mail API lives.
const GRAPH_API: &str = "https://graph.microsoft.com/v1.0";

/// Opens sessions to the Microsoft Graph mail API of the signed-in user
/// (`/me`). It signs in with an OAuth 2.0 access token (a
/// [`Credential::Bearer`]) and has no use for a password.
#[derive(Debug, Clone)]
pub struct GraphConnector {
    api: String,
    https_only: bool,
}

impl GraphConnector {
    /// A connector to `https://graph.microsoft.com/v1.0`.
    pub fn new() -> Self {
        Self {
            api: GRAPH_API.to_owned(),
            https_only: true,
        }
    }

    /// A connector to a server at `api` (`http://127.0.0.1:PORT/v1.0`) that
    /// speaks plain HTTP: the loopback servers of the tests.
    #[cfg(test)]
    pub(crate) fn at(api: &str) -> Self {
        Self {
            api: api.to_owned(),
            https_only: false,
        }
    }
}

impl Default for GraphConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreConnector for GraphConnector {
    /// `endpoint` is not used: Graph has one address.
    fn connect(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        let token = match login.credential {
            Credential::Bearer(token) if !token.is_empty() => token,
            Credential::Bearer(_) => {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "the access token for Graph is empty",
                ));
            }
            Credential::Password(_) => {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "Graph signs in with an OAuth access token, not a password",
                ));
            }
        };
        let http = Http::new(&self.api, token, self.https_only);
        Ok(Box::new(GraphSession::open(http)?))
    }
}
