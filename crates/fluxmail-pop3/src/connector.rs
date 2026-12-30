use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    Credential, Login, PopConnector, PopSession, RemoteError, RemoteErrorKind, sasl,
};
use fluxmail_net::{ClientIdentity, Network, Timeouts, Transport};
use fluxmail_proto::{Endpoint, Security};

use crate::capa::{self, Capabilities};
use crate::error::{from_connect, protocol};
use crate::login;
use crate::session::Pop3Session;
use crate::transport::Link;
use crate::wire::{Conn, Reply};

/// Opens POP3 sessions: over TLS from the first byte (port 995), upgraded
/// with `STLS` (RFC 2595, port 110) before any credential is sent, or, when
/// the person configured it by hand, unencrypted. The proxy, the trusted
/// certificate authorities and the pins are those of the [`Network`] it is
/// given.
///
/// Timeouts: 10 seconds to resolve the server's name, 15 seconds to connect
/// to each of its addresses, 30 seconds for any single read or write. Change
/// the last two with [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct Pop3Connector {
    network: Network,
    timeouts: Timeouts,
}

impl Pop3Connector {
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

    /// Opens a session; `nonce` is where a SCRAM client nonce comes from.
    pub(crate) fn open(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
        nonce: sasl::Nonce<'_>,
    ) -> Result<Pop3Session, RemoteError> {
        login
            .credential
            .require_encryption(server.security != Security::Plain)?;
        let identity = match login.credential {
            Credential::ClientCertificate(certificate) => Some(
                ClientIdentity::from_parts(certificate.certificates, certificate.private_key)
                    .map_err(from_connect)?,
            ),
            Credential::Password(_) | Credential::Bearer(_) | Credential::OAuth { .. } => None,
        };
        let tcp = self
            .network
            .connect(&server.host, server.port, self.timeouts)
            .map_err(from_connect)?;
        let link = Arc::new(Link::new(&tcp)?);
        let stream = match server.security {
            Security::Tls => self.secure(server, tcp, identity.as_ref())?,
            Security::StartTls | Security::Plain => Transport::plain(tcp),
        };
        let mut conn = Conn::new(stream, Arc::clone(&link));
        let timestamp = greeting(&mut conn)?;
        if server.security == Security::StartTls {
            conn.send("STLS")?;
            match conn.reply()? {
                Reply::Ok(_) => {}
                Reply::Err(text) => {
                    return Err(protocol(format!(
                        "the server does not offer STLS, so no credentials were sent: {text}"
                    )));
                }
                Reply::Continue(_) => {
                    return Err(
                        conn.violation("the server asked for more where it should have answered")
                    );
                }
            }
            let config = self
                .network
                .tls(&server.host, server.port, identity.as_ref())
                .map_err(from_connect)?;
            conn.start_tls(&config, &server.host)?;
        }
        match self.sign_in(&mut conn, server, login, timestamp.as_deref(), nonce) {
            Ok(features) => Ok(Pop3Session::new(conn, link, features)),
            Err(error) => {
                // Politeness: the server may hold the maildrop locked until
                // it notices the connection is gone. Nothing waits for the
                // answer.
                drop(conn.send("QUIT"));
                Err(error)
            }
        }
    }

    fn secure(
        &self,
        server: &Endpoint,
        tcp: std::net::TcpStream,
        identity: Option<&ClientIdentity>,
    ) -> Result<Transport, RemoteError> {
        let config = self
            .network
            .tls(&server.host, server.port, identity)
            .map_err(from_connect)?;
        Transport::tls(&config, &server.host, tcp).map_err(from_connect)
    }

    fn sign_in(
        &self,
        conn: &mut Conn,
        server: &Endpoint,
        login: &Login<'_>,
        timestamp: Option<&str>,
        nonce: sasl::Nonce<'_>,
    ) -> Result<fluxmail_engine::PopFeatures, RemoteError> {
        let capabilities = login::capabilities(conn)?.unwrap_or_else(Capabilities::legacy);
        login::enable_utf8(conn, &capabilities)?;
        // `CAPA` has been answered, so the TLS handshake has run and a
        // channel binding exists.
        let protection = conn.protection();
        let method = capa::choose(&capabilities, login.credential, timestamp, protection)?;
        if let Err(refusal) = login::authenticate(conn, method, login, server, timestamp, nonce) {
            let fallback = capa::fallback(&capabilities, method, protection).filter(|_| {
                // Only what the server itself answered: not a refusal that
                // may be about timing, nor an exchange left in the middle.
                refusal.kind == RemoteErrorKind::Rejected
                    && refusal.retry_after.is_none()
                    && !conn.desynced()
            });
            let Some(fallback) = fallback else {
                return Err(refusal);
            };
            login::authenticate(conn, fallback, login, server, timestamp, nonce).map_err(
                |error| {
                    // A server that hangs up instead of hearing another try
                    // has still refused the login.
                    if error.kind == RemoteErrorKind::Unreachable && error.retry_after.is_none() {
                        refusal
                    } else {
                        error
                    }
                },
            )?;
        }
        login::features(conn)
    }
}

impl PopConnector for Pop3Connector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError> {
        Ok(Box::new(self.open(server, login, sasl::Nonce::Random)?))
    }
}

/// Reads the greeting and returns the `APOP` timestamp it carries, if any
/// (RFC 1939: `<process-id.clock@hostname>`).
fn greeting(conn: &mut Conn) -> Result<Option<String>, RemoteError> {
    match conn.reply()? {
        Reply::Ok(text) => Ok(text
            .split_ascii_whitespace()
            .find(|word| {
                word.len() > 2 && word.starts_with('<') && word.ends_with('>') && word.contains('@')
            })
            .map(str::to_owned)),
        Reply::Err(text) => Err(conn.refusal(&text, false)),
        Reply::Continue(_) => Err(conn.violation("the server's greeting is not a status line")),
    }
}
