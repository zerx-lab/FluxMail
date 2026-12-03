use fluxmail_engine::{
    AddressBookSession, Credential, Login, RemoteError, RemoteErrorKind, StoreConnector,
    StoreSession,
};

use fluxmail_net::Network;

use crate::contacts::ContactSession;
use crate::http::Http;
use crate::session::GraphSession;

/// Where Microsoft Graph's mail API lives.
const GRAPH_API: &str = "https://graph.microsoft.com/v1.0";

/// Opens sessions to the Microsoft Graph mail API: of the signed-in user
/// (`/me`), or of a shared mailbox that user may open
/// (`/users/{address}`). It signs in with an OAuth 2.0 access token (a
/// [`Credential::Bearer`]) and has no use for a password or a certificate.
/// Connections go through the [`Network`] it is given: its proxy, trusted
/// certificate authorities and pins.
#[derive(Debug, Clone)]
pub struct GraphConnector {
    network: Network,
    api: String,
    https_only: bool,
}

impl GraphConnector {
    /// A connector to `https://graph.microsoft.com/v1.0`.
    pub fn new(network: Network) -> Self {
        Self {
            network,
            api: GRAPH_API.to_owned(),
            https_only: true,
        }
    }

    /// A connector to a server at `api` (`http://127.0.0.1:PORT/v1.0`) that
    /// speaks plain HTTP: the loopback servers of the tests.
    #[cfg(test)]
    pub(crate) fn at(api: &str) -> Self {
        Self {
            network: Network::new(),
            api: api.to_owned(),
            https_only: false,
        }
    }

    /// A signed-in `Http` for `login`: the OAuth access token it carries,
    /// for the mailbox its username names.
    fn http(&self, login: &Login<'_>) -> Result<Http, RemoteError> {
        let token = match login.credential {
            Credential::Bearer(token) | Credential::OAuth { token, .. } if !token.is_empty() => {
                token
            }
            Credential::Bearer(_) | Credential::OAuth { .. } => {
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
            Credential::ClientCertificate(_) => {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "Graph signs in with an OAuth access token, not a TLS client certificate",
                ));
            }
        };
        Ok(Http::new(
            &self.network,
            &self.api,
            token,
            self.https_only,
            login.username,
        ))
    }
}

impl StoreConnector for GraphConnector {
    /// `endpoint` is not used: Graph has one address. `login.username` is
    /// the shared mailbox to open; empty opens the signed-in person's own.
    /// A mailbox the person cannot open fails here, before any mail is read.
    fn connect(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        Ok(Box::new(GraphSession::open(self.http(login)?)?))
    }

    /// The contacts of the mailbox `login` names, in its contact folders.
    /// The token needs the Contacts scope; one without it is refused as
    /// unsupported, when connecting.
    fn address_book(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        Ok(Box::new(ContactSession::open(self.http(login)?)?))
    }
}
