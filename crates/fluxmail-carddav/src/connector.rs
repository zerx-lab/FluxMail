use fluxmail_engine::{
    AddressBookConnector, AddressBookSession, Login, RemoteError, RemoteErrorKind,
};
use fluxmail_net::Network;

use crate::http::{Http, protocol};
use crate::session::CardDavSession;

/// Opens CardDAV sessions (RFC 6352) over HTTPS.
///
/// An account's address books are one URL and a credential: a password
/// (HTTP Basic), a bearer token (an OAuth 2.0 access token) or a TLS client
/// certificate. The URL may be a bare host, a principal, the address book
/// home or an address book (see the crate documentation for what discovery
/// does with it).
///
/// Connections go through the [`Network`] it is given: its proxy, trusted
/// certificate authorities and pins.
#[derive(Debug, Clone)]
pub struct CardDavConnector {
    network: Network,
    https_only: bool,
}

impl CardDavConnector {
    /// A connector that talks HTTPS only.
    pub fn new(network: Network) -> Self {
        Self {
            network,
            https_only: true,
        }
    }

    /// A connector that also talks to plain `http://` servers, for tests
    /// against a loopback server.
    #[cfg(test)]
    pub(crate) fn plain_http() -> Self {
        Self {
            network: Network::new(),
            https_only: false,
        }
    }
}

impl AddressBookConnector for CardDavConnector {
    fn connect(
        &self,
        url: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        let url = url.trim();
        let encrypted = url
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
        let plain = url
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"));
        if !encrypted && !plain {
            return Err(protocol(format!(
                "a CardDAV server is reached by an https:// URL, not {url}"
            )));
        }
        if !encrypted && self.https_only {
            return Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                format!("a CardDAV server is reached over HTTPS only, not {url}"),
            ));
        }
        login.credential.require_encryption(encrypted)?;
        let http = Http::new(&self.network, url, login, self.https_only)?;
        Ok(Box::new(CardDavSession::new(http, url.to_owned())))
    }
}
