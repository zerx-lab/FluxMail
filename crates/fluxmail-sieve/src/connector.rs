use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{Credential, Login, RemoteError, SieveConnector, SieveSession, sasl};
use fluxmail_net::{ClientIdentity, Network, Timeouts, Transport};
use fluxmail_proto::{Endpoint, Security};

use crate::capabilities::Capabilities;
use crate::error::{from_connect, protocol};
use crate::login::authenticate;
use crate::session::{ManageSieveSession, read_response};
use crate::transport::Link;
use crate::wire::{Channel, Command, Verdict};

/// Opens ManageSieve sessions: over TLS from the first byte, upgraded with
/// STARTTLS, or, when the person configured it by hand, unencrypted. The
/// proxy, the trusted certificate authorities and the pins are those of the
/// [`Network`] it is given.
///
/// Timeouts: 10 seconds to resolve the server's name, 15 seconds to connect
/// to each of its addresses, 30 seconds for any single read or write. Change
/// the last two with [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct ManageSieveConnector {
    network: Network,
    timeouts: Timeouts,
    /// Where a SCRAM client nonce comes from.
    nonce: sasl::Nonce<'static>,
}

impl ManageSieveConnector {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            timeouts: Timeouts::default(),
            nonce: sasl::Nonce::Random,
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = self.timeouts.with(connect, io);
        self
    }

    /// The same connector with a fixed SCRAM nonce, for the exchanges of an
    /// RFC's examples.
    #[cfg(test)]
    pub(crate) fn with_nonce(mut self, nonce: &'static str) -> Self {
        self.nonce = sasl::Nonce::Fixed(nonce);
        self
    }

    /// The greeting's capabilities, on a connection that is encrypted
    /// already or becomes so: `STARTTLS` (RFC 5804 section 2.2), after
    /// which the server announces its capabilities again and the first
    /// list is forgotten.
    fn open(
        &self,
        server: &Endpoint,
        identity: Option<&ClientIdentity>,
        tcp: TcpStream,
        link: Arc<Link>,
    ) -> Result<(Channel, Capabilities), RemoteError> {
        let tls = || {
            self.network
                .tls(&server.host, server.port, identity)
                .map_err(from_connect)
        };
        match server.security {
            Security::Tls => {
                let stream = Transport::tls(&tls()?, &server.host, tcp).map_err(from_connect)?;
                let mut channel = Channel::new(stream, link);
                let capabilities = read_capabilities(&mut channel)?;
                Ok((channel, capabilities))
            }
            Security::StartTls => {
                let mut channel = Channel::new(Transport::plain(tcp), link);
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
                channel.start_tls(&tls()?, &server.host)?;
                let capabilities = read_capabilities(&mut channel)?;
                Ok((channel, capabilities))
            }
            // Only a person's own configuration gets here: nothing encrypts
            // the connection, whatever the server offers.
            Security::Plain => {
                let mut channel = Channel::new(Transport::plain(tcp), link);
                let capabilities = read_capabilities(&mut channel)?;
                Ok((channel, capabilities))
            }
        }
    }
}

impl SieveConnector for ManageSieveConnector {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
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
        let (channel, capabilities) = self.open(server, identity.as_ref(), tcp, link)?;
        let mut session = ManageSieveSession::new(channel, capabilities);
        authenticate(&mut session, server, login, self.nonce)?;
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
