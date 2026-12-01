use fluxmail_engine::{Login, RemoteError, StoreConnector, StoreSession};

use crate::api::protocol;
use crate::client::JmapSession;
use crate::http::Http;
use crate::session::{Session, session_url};

/// Opens JMAP sessions (RFC 8620, 8621) over HTTPS.
///
/// A JMAP account is one URL, the session resource, and a credential: a
/// password (HTTP Basic) or a bearer token (an OAuth 2.0 access token or a
/// static API token). The URL may be a bare host or lack a path; the
/// server's `/.well-known/jmap` is then used (RFC 8620 §2.2).
#[derive(Debug, Clone)]
pub struct JmapConnector {
    https_only: bool,
}

impl JmapConnector {
    /// A connector that talks HTTPS only: the session URL and every URL the
    /// server announces must be `https://`.
    pub fn new() -> Self {
        Self { https_only: true }
    }

    /// A connector that also talks to plain `http://` servers, for tests
    /// against a loopback server.
    #[cfg(test)]
    pub(crate) fn plain_http() -> Self {
        Self { https_only: false }
    }
}

impl Default for JmapConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreConnector for JmapConnector {
    fn connect(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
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
        let http = Http::new(login, self.https_only)?;
        let session = Session::fetch(&http, &url)?;
        Ok(Box::new(JmapSession::new(http, url, session)))
    }
}
