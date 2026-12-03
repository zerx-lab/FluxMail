use std::net::TcpStream;
use std::time::Duration;

use fluxmail_engine::{BearerMechanism, Connector, Credential, Login, MailSession, RemoteError};
use fluxmail_net::{ClientIdentity, Network, Timeouts, Transport};
use fluxmail_proto::{Endpoint, Security};

use crate::error::from_connect;
use crate::login::{self, Credentials};
use crate::session::ImapSession;
use crate::starttls;

/// Opens IMAP sessions: over TLS from the first byte, upgraded with
/// STARTTLS, or, when the person configured it by hand, unencrypted. The
/// proxy, the trusted certificate authorities and the pins are those of the
/// [`Network`] it is given.
///
/// Timeouts: 10 seconds to resolve the server's name, 15 seconds to connect
/// to each of its addresses, 30 seconds for any single read or write. Change
/// the last two with [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct ImapConnector {
    network: Network,
    timeouts: Timeouts,
}

impl ImapConnector {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            timeouts: Timeouts::default(),
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write (a long download keeps going while
    /// bytes arrive).
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = self.timeouts.with(connect, io);
        self
    }

    fn open(
        &self,
        server: &Endpoint,
        credentials: Credentials<'_>,
        identity: Option<&ClientIdentity>,
    ) -> Result<ImapSession, RemoteError> {
        let tcp = self
            .network
            .connect(&server.host, server.port, self.timeouts)
            .map_err(from_connect)?;
        let user = credentials.username().to_owned();
        let mut session = match server.security {
            Security::Plain => login::open(Transport::plain(tcp), credentials)?,
            Security::Tls => login::open(self.secure(server, tcp, identity)?, credentials)?,
            Security::StartTls => {
                let tcp = starttls::negotiate(tcp)?;
                login::open_greeted(self.secure(server, tcp, identity)?, credentials)?
            }
        };
        session.set_origin(&user, &server.host, server.port);
        Ok(session)
    }

    fn secure(
        &self,
        server: &Endpoint,
        tcp: TcpStream,
        identity: Option<&ClientIdentity>,
    ) -> Result<Transport, RemoteError> {
        let config = self
            .network
            .tls(&server.host, server.port, identity)
            .map_err(from_connect)?;
        Transport::tls(&config, &server.host, tcp).map_err(from_connect)
    }
}

impl Connector for ImapConnector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        login
            .credential
            .require_encryption(server.security != Security::Plain)?;
        let (credentials, identity) = match login.credential {
            Credential::Password(password) => (Credentials::new(login.username, password)?, None),
            credential @ (Credential::Bearer(token) | Credential::OAuth { token, .. }) => (
                Credentials::bearer(login.username, token, &server.host, server.port)?
                    .with_mechanisms(
                        credential.bearer_mechanisms(BearerMechanism::OAUTHBEARER_FIRST),
                    ),
                None,
            ),
            Credential::ClientCertificate(certificate) => (
                Credentials::certificate(),
                Some(
                    ClientIdentity::from_parts(certificate.certificates, certificate.private_key)
                        .map_err(from_connect)?,
                ),
            ),
        };
        Ok(Box::new(self.open(
            server,
            credentials,
            identity.as_ref(),
        )?))
    }
}
