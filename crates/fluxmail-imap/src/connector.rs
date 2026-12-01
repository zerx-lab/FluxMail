use std::net::TcpStream;
use std::time::Duration;

use fluxmail_engine::{Connector, Credential, Login, MailSession, RemoteError};
use fluxmail_net::{Timeouts, TlsConfig, Transport};
use fluxmail_proto::{Endpoint, Security};

use crate::error::from_connect;
use crate::login::{self, Credentials};
use crate::session::ImapSession;
use crate::starttls;

/// Opens IMAP sessions over TLS, with certificates verified against the
/// Mozilla root set and the server's host name.
///
/// Timeouts: 15 seconds to connect to each address of the server, 30
/// seconds for any single read or write. Change them with
/// [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct ImapConnector {
    timeouts: Timeouts,
    tls: TlsConfig,
}

impl ImapConnector {
    pub fn new() -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: TlsConfig::default(),
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write (a long download keeps going while
    /// bytes arrive).
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = Timeouts { connect, io };
        self
    }

    /// A connector that trusts `roots` instead of the web's.
    #[cfg(test)]
    pub(crate) fn with_roots(roots: rustls::RootCertStore) -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: TlsConfig::with_roots(roots),
        }
    }

    fn open(
        &self,
        server: &Endpoint,
        credentials: Credentials<'_>,
    ) -> Result<ImapSession, RemoteError> {
        let tcp =
            fluxmail_net::connect(&server.host, server.port, self.timeouts).map_err(from_connect)?;
        match server.security {
            Security::Tls => login::open(self.secure(&server.host, tcp)?, credentials),
            Security::StartTls => {
                let tcp = starttls::negotiate(tcp)?;
                login::open_greeted(self.secure(&server.host, tcp)?, credentials)
            }
        }
    }

    fn secure(&self, host: &str, tcp: TcpStream) -> Result<Transport, RemoteError> {
        Transport::tls(&self.tls, host, tcp).map_err(from_connect)
    }
}

impl Default for ImapConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl Connector for ImapConnector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        let credentials = match login.credential {
            Credential::Password(password) => Credentials::new(login.username, password)?,
            Credential::Bearer(token) => {
                Credentials::bearer(login.username, token, &server.host, server.port)?
            }
        };
        Ok(Box::new(self.open(server, credentials)?))
    }
}
