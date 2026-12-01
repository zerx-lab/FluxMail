use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{Login, PopConnector, PopSession, RemoteError};
use fluxmail_proto::{Endpoint, Security};

use crate::capa::{self, Capabilities};
use crate::error::{from_io, protocol};
use crate::login;
use crate::session::Pop3Session;
use crate::tls;
use crate::transport::{self, Link, Timeouts};
use crate::wire::{Conn, Reply};

/// Opens POP3 sessions over TLS, with certificates verified against the
/// Mozilla root set and the server's host name. `Security::Tls` connects
/// with TLS from the first byte (port 995); `Security::StartTls` upgrades a
/// plain connection with `STLS` (RFC 2595, port 110) before any credential
/// is sent.
///
/// Timeouts: 15 seconds to connect to each address of the server, 30
/// seconds for any single read or write. Change them with
/// [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct Pop3Connector {
    timeouts: Timeouts,
    tls: tls::Config,
}

impl Pop3Connector {
    pub fn new() -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: tls::web_config(),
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
            tls: tls::config(roots),
        }
    }

    fn open(&self, server: &Endpoint, login: &Login<'_>) -> Result<Pop3Session, RemoteError> {
        let tcp = transport::connect(&server.host, server.port, self.timeouts)?;
        let link = Arc::new(Link::new(&tcp)?);
        let (mut conn, timestamp) = match server.security {
            Security::Tls => {
                let stream = tls::connect(&self.tls, &server.host, tcp)?;
                let mut conn = Conn::new(Box::new(stream), Arc::clone(&link));
                let timestamp = greeting(&mut conn)?;
                (conn, timestamp)
            }
            Security::StartTls => {
                // The plain dialogue runs over a second handle on the
                // socket; the TLS stream takes over the first.
                let plain = tcp.try_clone().map_err(|error| from_io(&error))?;
                let mut conn = Conn::new(Box::new(plain), Arc::clone(&link));
                let timestamp = greeting(&mut conn)?;
                conn.send("STLS")?;
                match conn.reply()? {
                    Reply::Ok(_) => {}
                    Reply::Err(text) => {
                        return Err(protocol(format!(
                            "the server does not offer STLS, so no credentials were sent: {text}"
                        )));
                    }
                    Reply::Continue(_) => {
                        return Err(conn
                            .violation("the server asked for more where it should have answered"));
                    }
                }
                // Bytes that arrived with the answer were sent before
                // encryption began; they must not be mistaken for part of
                // the TLS stream.
                if conn.has_buffered() {
                    return Err(protocol("the server sent data ahead of the TLS handshake"));
                }
                drop(conn);
                let stream = tls::connect(&self.tls, &server.host, tcp)?;
                (Conn::new(Box::new(stream), Arc::clone(&link)), timestamp)
            }
        };
        match self.sign_in(&mut conn, server, login, timestamp.as_deref()) {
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

    fn sign_in(
        &self,
        conn: &mut Conn,
        server: &Endpoint,
        login: &Login<'_>,
        timestamp: Option<&str>,
    ) -> Result<fluxmail_engine::PopFeatures, RemoteError> {
        let capabilities = login::capabilities(conn)?.unwrap_or_else(Capabilities::legacy);
        let method = capa::choose(&capabilities, login.credential, timestamp)?;
        login::authenticate(conn, method, login, server, timestamp)?;
        login::features(conn)
    }
}

impl Default for Pop3Connector {
    fn default() -> Self {
        Self::new()
    }
}

impl PopConnector for Pop3Connector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError> {
        Ok(Box::new(self.open(server, login)?))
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
        Reply::Err(text) => Err(crate::error::from_err(&text, false)),
        Reply::Continue(_) => Err(conn.violation("the server's greeting is not a status line")),
    }
}
