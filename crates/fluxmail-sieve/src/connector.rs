use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{Login, RemoteError, SieveConnector, SieveSession};
use fluxmail_proto::{Endpoint, Security};

use crate::capabilities::Capabilities;
use crate::error::protocol;
use crate::login::authenticate;
use crate::session::{ManageSieveSession, read_response};
use crate::tls;
use crate::transport::{self, Link, Stream, Timeouts};
use crate::wire::{Channel, Command, Verdict};

/// Opens ManageSieve sessions over TLS, with certificates verified against
/// the Mozilla root set and the server's host name.
///
/// Timeouts: 15 seconds to connect to each address of the server, 30
/// seconds for any single read or write. Change them with
/// [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct ManageSieveConnector {
    timeouts: Timeouts,
    tls: tls::Config,
}

impl ManageSieveConnector {
    pub fn new() -> Self {
        Self {
            timeouts: Timeouts::default(),
            tls: tls::web_config(),
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write.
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

    fn secure(&self, host: &str, tcp: TcpStream) -> Result<Stream, RemoteError> {
        Ok(Stream::Tls(Box::new(tls::connect(&self.tls, host, tcp)?)))
    }

    /// The greeting's capabilities, on a connection that is encrypted
    /// already or becomes so: `STARTTLS` (RFC 5804 section 2.2), after
    /// which the server announces its capabilities again and the first
    /// list is forgotten.
    fn open(
        &self,
        server: &Endpoint,
        tcp: TcpStream,
        link: Arc<Link>,
    ) -> Result<(Channel, Capabilities), RemoteError> {
        match server.security {
            Security::Tls => {
                let mut channel = Channel::new(self.secure(&server.host, tcp)?, link);
                let capabilities = read_capabilities(&mut channel)?;
                Ok((channel, capabilities))
            }
            Security::StartTls => {
                let mut channel = Channel::new(Stream::Plain(tcp), link);
                let capabilities = read_capabilities(&mut channel)?;
                if !capabilities.starttls {
                    return Err(protocol(
                        "the server does not offer STARTTLS; not signing in without encryption",
                    ));
                }
                channel.send(&Command::new("STARTTLS").into_bytes())?;
                let response = read_response(&mut channel)?;
                if response.status.verdict != Verdict::Ok {
                    return Err(protocol(format!(
                        "the server refused STARTTLS: {}",
                        response.status.describe()
                    )));
                }
                let mut channel = channel.upgrade(|tcp| self.secure(&server.host, tcp))?;
                let capabilities = read_capabilities(&mut channel)?;
                Ok((channel, capabilities))
            }
        }
    }
}

impl Default for ManageSieveConnector {
    fn default() -> Self {
        Self::new()
    }
}

impl SieveConnector for ManageSieveConnector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
        let tcp = transport::connect(&server.host, server.port, self.timeouts)?;
        let link = Arc::new(Link::new(&tcp)?);
        let (channel, capabilities) = self.open(server, tcp, link)?;
        let mut session = ManageSieveSession::new(channel, capabilities);
        authenticate(&mut session, server, login)?;
        Ok(Box::new(session))
    }
}

/// Reads a capability response: the greeting, or what follows `STARTTLS`.
fn read_capabilities(channel: &mut Channel) -> Result<Capabilities, RemoteError> {
    let response = read_response(channel)?;
    if response.status.verdict == Verdict::Ok {
        Ok(Capabilities::parse(&response.lines))
    } else {
        Err(protocol(format!(
            "the server refused the connection: {}",
            response.status.describe()
        )))
    }
}
