//! HTTP clients whose connections run through [`Network`]: the proxy, the
//! bounded name resolution and Happy Eyeballs dialing, the trusted
//! authorities and pins, and an optional client certificate.
//!
//! ureq resolves, dials and encrypts by itself unless it is handed another
//! connector; [`agent`] hands it one, so an HTTP client honors exactly the
//! settings the mail protocols do.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Weak};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use ureq::config::Config;
use ureq::http::Uri;
use ureq::http::uri::Scheme;
use ureq::typestate::AgentScope;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, ShutdownHandle, Transport,
    TransportAdapter,
};
use ureq::{Agent, Error, Timeout};

use crate::{Allow, ClientIdentity, ConnectError, Network, Timeouts, UntrustedCertificate, scope};

/// An agent configured by `config` whose connections go through `network`,
/// offering `identity` to servers that ask for a client certificate.
///
/// Settings of `network` apply to each new connection, so a change reaches
/// the agent without rebuilding it (a connection already pooled keeps what
/// it was opened with). A pooled connection serves only the
/// [scope](Network::enter) it was opened in, so an agent shared by several
/// accounts cannot take one account's route for another. The proxy of
/// `config`, including the one ureq reads from the environment, is replaced
/// by the network's.
pub fn agent(
    network: &Network,
    identity: Option<&ClientIdentity>,
    config: ureq::config::ConfigBuilder<AgentScope>,
) -> Agent {
    build(network, identity, Arc::new(|_| true), None, config)
}

/// Like [`agent`], for URLs chosen by someone else (no client certificate):
/// a connection is only made to addresses that pass `allow`, and a request
/// to a host with one that does not fails with an I/O error of kind
/// [`PermissionDenied`](io::ErrorKind::PermissionDenied). See
/// [`Network::connect_where`] for what a proxy changes.
pub fn restricted_agent(
    network: &Network,
    allow: Arc<Allow>,
    config: ureq::config::ConfigBuilder<AgentScope>,
) -> Agent {
    build(network, None, allow, None, config)
}

/// Chooses the addresses of a direct connection before it is dialed.
pub type DirectResolver =
    dyn Fn(&str, u16, Duration) -> Result<Vec<SocketAddr>, ConnectError> + Send + Sync + 'static;

/// Like [`restricted_agent`], with the addresses of a direct connection
/// chosen by `resolve` instead of the system resolver. Through a proxy the
/// proxy resolves the name and `resolve` is not called. The request's host,
/// TLS server name and Host header stay those of the URL.
pub fn restricted_agent_with_resolver(
    network: &Network,
    allow: Arc<Allow>,
    resolve: Arc<DirectResolver>,
    config: ureq::config::ConfigBuilder<AgentScope>,
) -> Agent {
    build(network, None, allow, Some(resolve), config)
}

fn build(
    network: &Network,
    identity: Option<&ClientIdentity>,
    allow: Arc<Allow>,
    resolve: Option<Arc<DirectResolver>>,
    config: ureq::config::ConfigBuilder<AgentScope>,
) -> Agent {
    let config: Config = config.proxy(None).build();
    Agent::with_parts(
        config,
        NetConnector {
            network: network.clone(),
            identity: identity.cloned(),
            allow,
            resolve,
        },
        NoResolver,
    )
}

/// The certificate refusal behind a failed request, if that is why it failed.
pub fn untrusted_certificate(error: &Error) -> Option<&UntrustedCertificate> {
    match error {
        Error::Io(error) => crate::untrusted(error),
        Error::Rustls(error) => crate::untrusted_in(error),
        _ => None,
    }
}

/// The network-layer refusal behind a failed connection, if that is why a
/// request failed.
pub fn connect_error(error: &Error) -> Option<&ConnectError> {
    let Error::Io(error) = error else {
        return None;
    };
    error.get_ref()?.downcast_ref::<ConnectError>()
}

/// Names are resolved when dialing, by [`Network`], so ureq has nothing to
/// look up (and a proxy does it remotely).
#[derive(Debug)]
struct NoResolver;

impl Resolver for NoResolver {
    fn resolve(
        &self,
        _uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        Ok(self.empty())
    }
}

struct NetConnector {
    network: Network,
    identity: Option<ClientIdentity>,
    allow: Arc<Allow>,
    resolve: Option<Arc<DirectResolver>>,
}

impl fmt::Debug for NetConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetConnector").finish_non_exhaustive()
    }
}

impl Connector<()> for NetConnector {
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let uri = details.uri;
        let tls = match uri.scheme() {
            Some(scheme) if *scheme == Scheme::HTTPS => true,
            Some(scheme) if *scheme == Scheme::HTTP => false,
            _ => return Err(Error::BadUri(format!("{uri} is not an http or https URL"))),
        };
        let host = uri
            .host()
            .ok_or_else(|| Error::BadUri(format!("{uri} has no host")))?;
        // `Uri::host` keeps the brackets of an IPv6 literal.
        let host = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(host);
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });

        let budget = details.timeout.not_zero().map(|wait| *wait);
        let defaults = Timeouts::default();
        let timeouts = Timeouts {
            resolve: budget.unwrap_or(defaults.resolve),
            connect: budget.unwrap_or(defaults.connect),
            io: defaults.io,
        };
        let scope = scope::current();
        let stream = match &self.resolve {
            Some(resolve) => {
                self.network
                    .connect_where_with(host, port, timeouts, &*self.allow, &**resolve)
            }
            None => self
                .network
                .connect_where(host, port, timeouts, &*self.allow),
        }
        .map_err(dial_failure)?;
        let stream = Arc::new(stream);
        let handle: Weak<dyn ShutdownHandle> = Arc::downgrade(&stream) as _;
        (details.register_shutdown)(handle)?;

        let buffers = || {
            LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            )
        };
        let plain = Plain {
            stream,
            buffers: buffers(),
            scope,
        };
        if !tls {
            return Ok(Some(Box::new(plain)));
        }
        let plain: Box<dyn Transport> = Box::new(plain);

        let config = self
            .network
            .tls(host, port, self.identity.as_ref())
            .map_err(dial_failure)?;
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| Error::BadUri(format!("{host:?} is not a valid server name")))?;
        let mut conn = ClientConnection::new(Arc::clone(&config.0), name)?;
        let mut sock = TransportAdapter::new(plain, details.current_time.clone());
        sock.set_timeout(details.timeout);
        // Handshake now, so a refused certificate fails the connection
        // rather than the first request on it.
        conn.complete_io(&mut sock)?;
        Ok(Some(Box::new(Secure {
            buffers: buffers(),
            stream: StreamOwned { conn, sock },
        })))
    }
}

fn dial_failure(error: ConnectError) -> Error {
    match error {
        ConnectError::Dial { source, .. } if source.kind() == io::ErrorKind::TimedOut => {
            Error::Timeout(Timeout::Connect)
        }
        ConnectError::ResolveTimeout { .. } => Error::Timeout(Timeout::Resolve),
        forbidden @ ConnectError::Forbidden { .. } => {
            Error::Io(io::Error::new(io::ErrorKind::PermissionDenied, forbidden))
        }
        other => Error::Io(io::Error::other(other)),
    }
}

/// A TCP connection with ureq's buffers.
struct Plain {
    stream: Arc<TcpStream>,
    buffers: LazyBuffers,
    /// The scope the connection was routed in.
    scope: Option<Arc<str>>,
}

impl Plain {
    /// The wait a read or write may take, or the timeout error when none is left.
    fn wait(timeout: NextTimeout) -> Result<Option<std::time::Duration>, Error> {
        if timeout.after.is_zero() {
            return Err(Error::Timeout(timeout.reason));
        }
        Ok(timeout.not_zero().map(|wait| *wait))
    }
}

fn timed_out(error: io::Error, timeout: NextTimeout) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout(timeout.reason),
        _ => Error::Io(error),
    }
}

impl Transport for Plain {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let timeout = timeout.for_write();
        self.stream.set_write_timeout(Self::wait(timeout)?)?;
        let output = self
            .buffers
            .output()
            .get(..amount)
            .ok_or(Error::Io(io::ErrorKind::InvalidInput.into()))?;
        (&*self.stream)
            .write_all(output)
            .map_err(|error| timed_out(error, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let timeout = timeout.for_read();
        self.stream.set_read_timeout(Self::wait(timeout)?)?;
        let input = self.buffers.input_append_buf();
        let amount = loop {
            match (&*self.stream).read(input) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(timed_out(error, timeout)),
                Ok(amount) => break amount,
            }
        };
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        // ureq's pool knows nothing of scopes and asks this before it hands a
        // connection out: one routed for another scope is as good as closed.
        if scope::current() != self.scope {
            return false;
        }
        // An idle connection has nothing to read: a read that would block
        // means it is open, bytes or an error mean it is not.
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut byte = [0u8; 1];
        let open = matches!(
            (&*self.stream).read(&mut byte),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        );
        open && self.stream.set_nonblocking(false).is_ok()
    }
}

impl fmt::Debug for Plain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plain")
            .field("peer", &self.stream.peer_addr().ok())
            .finish()
    }
}

/// A TLS session over a [`Plain`] connection.
struct Secure {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl Transport for Secure {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = self
            .buffers
            .output()
            .get(..amount)
            .ok_or(Error::Io(io::ErrorKind::InvalidInput.into()))?;
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

impl fmt::Debug for Secure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secure").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
