use std::sync::Arc;

use fluxmail_engine::{AddressBookSession, Login, RemoteError, StoreConnector, StoreSession};
use fluxmail_net::Network;
use fluxmail_proto::JmapAccount;

use crate::api::protocol;
use crate::client::JmapSession;
use crate::contacts::ContactSession;
use crate::gate::Registry;
use crate::http::Http;
use crate::session::{self, Session, session_url};

/// Opens JMAP sessions (RFC 8620, 8621) over HTTPS.
///
/// A JMAP account is one URL, the session resource, and a credential: a
/// password (HTTP Basic), a bearer token (an OAuth 2.0 access token or a
/// static API token) or a TLS client certificate. The URL may be a bare host
/// or lack a path; the server's `/.well-known/jmap` is then used (RFC 8620
/// §2.2).
///
/// Connections go through the [`Network`] it is given: its proxy, trusted
/// certificate authorities and pins. The sessions it opens for one account
/// share the server's limits on concurrent requests and uploads.
#[derive(Debug, Clone)]
pub struct JmapConnector {
    network: Network,
    https_only: bool,
    registry: Arc<Registry>,
}

impl JmapConnector {
    /// A connector that talks HTTPS only: the session URL and every URL the
    /// server announces must be `https://`.
    pub fn new(network: Network) -> Self {
        Self {
            network,
            https_only: true,
            registry: Arc::default(),
        }
    }

    /// A connector that also talks to plain `http://` servers, for tests
    /// against a loopback server.
    #[cfg(test)]
    pub(crate) fn plain_http() -> Self {
        Self {
            network: Network::new(),
            https_only: false,
            registry: Arc::default(),
        }
    }
}

impl StoreConnector for JmapConnector {
    fn connect(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        self.connect_account(endpoint, login, None)
    }

    /// Opens the mail account `account` of the session resource: a shared
    /// or delegated one, or a personal one that is not the primary. The
    /// primary mail account when `None`.
    fn connect_account(
        &self,
        endpoint: &str,
        login: &Login<'_>,
        account: Option<&str>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        Ok(Box::new(self.open(endpoint, login, account)?))
    }

    fn accounts(&self, endpoint: &str, login: &Login<'_>) -> Result<Vec<JmapAccount>, RemoteError> {
        let (http, url) = self.http(endpoint, login)?;
        session::accounts(&http.get_json(&url)?.0)
    }

    /// The account's contacts (RFC 9610), on the same server and sign-in.
    fn address_book(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        Ok(Box::new(ContactSession::new(
            self.open(endpoint, login, None)?,
        )))
    }
}

impl JmapConnector {
    /// The client that signs in with `login`, and the session resource.
    fn http(&self, endpoint: &str, login: &Login<'_>) -> Result<(Http, String), RemoteError> {
        let url = session_url(endpoint);
        if self.https_only
            && !url
                .get(..8)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        {
            return Err(protocol(format!(
                "a JMAP server is reached over HTTPS only, not {endpoint}"
            )));
        }
        Ok((Http::new(&self.network, login, self.https_only)?, url))
    }

    fn open(
        &self,
        endpoint: &str,
        login: &Login<'_>,
        account: Option<&str>,
    ) -> Result<JmapSession, RemoteError> {
        let (http, url) = self.http(endpoint, login)?;
        let session = Session::fetch(&http, &url, account)?;
        // The server limits requests and uploads per user: the sessions of
        // one account share the limits.
        let key = format!("{}\n{}", session.api_url, login.username);
        let gates = self.registry.gates(key, &session.limits);
        Ok(JmapSession::new(
            http,
            url,
            session,
            account.map(str::to_owned),
            gates,
        ))
    }
}
