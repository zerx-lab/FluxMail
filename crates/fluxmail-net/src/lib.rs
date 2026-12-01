//! Blocking TCP and TLS transport for FluxMail's mail protocols.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, Stream};
use thiserror::Error;

/// Failure to open, configure or encrypt a connection.
#[derive(Debug, Error)]
pub enum ConnectError {
    /// Resolving the host failed.
    #[error("cannot resolve {host}: {source}")]
    Resolve {
        /// Host passed to the resolver.
        host: String,
        /// Resolver failure.
        source: io::Error,
    },
    /// The resolver returned no addresses.
    #[error("{host} has no address")]
    NoAddress {
        /// Host passed to the resolver.
        host: String,
    },
    /// No address accepted a connection.
    #[error("cannot connect to {host}:{port}: {source}")]
    Dial {
        /// Host the caller wanted to reach.
        host: String,
        /// Port the caller wanted to reach.
        port: u16,
        /// Failure of the last address tried.
        source: io::Error,
    },
    /// A connected socket could not be configured.
    #[error(transparent)]
    Socket(#[from] io::Error),
    /// The client could not build a TLS configuration.
    #[error("TLS is unavailable: {0}")]
    TlsConfig(#[source] rustls::Error),
    /// The host is invalid as a TLS server name.
    #[error("{0:?} is not a valid server name")]
    ServerName(String),
    /// Creating a TLS session failed before the handshake.
    #[error("TLS setup failed: {0}")]
    TlsSetup(#[source] rustls::Error),
    /// A TLS upgrade was requested on a TLS session.
    #[error("the connection is already encrypted")]
    AlreadyEncrypted,
}

/// How long a connection waits on the network.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// For each address a host resolves to.
    pub connect: Duration,
    /// For each single read or write. A long transfer can continue as long
    /// as bytes keep moving.
    pub io: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            io: Duration::from_secs(30),
        }
    }
}

/// Connects to the first address of `host` that answers. Sets read and write
/// timeouts and disables Nagle's algorithm for small commands. Name
/// resolution itself is not bounded by `timeouts`.
pub fn connect(host: &str, port: u16, timeouts: Timeouts) -> Result<TcpStream, ConnectError> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|source| ConnectError::Resolve {
            host: host.to_owned(),
            source,
        })?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeouts.connect) {
            Ok(tcp) => {
                tcp.set_read_timeout(Some(timeouts.io))?;
                tcp.set_write_timeout(Some(timeouts.io))?;
                tcp.set_nodelay(true)?;
                return Ok(tcp);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(match last_error {
        Some(source) => ConnectError::Dial {
            host: host.to_owned(),
            port,
            source,
        },
        None => ConnectError::NoAddress {
            host: host.to_owned(),
        },
    })
}

/// TLS 1.2 and 1.3 with `ring`, server verification and no client certificate.
/// Retains any configuration error for the first connection attempt.
#[derive(Debug)]
pub struct TlsConfig(Result<Arc<ClientConfig>, rustls::Error>);

impl Default for TlsConfig {
    /// Trusts the Mozilla root set shipped in `webpki-roots`.
    fn default() -> Self {
        Self::with_roots(RootCertStore::from_iter(
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
        ))
    }
}

impl TlsConfig {
    /// Trusts exactly `roots` when verifying the server certificate.
    pub fn with_roots(roots: RootCertStore) -> Self {
        // Name the provider even if another dependency enables a second one.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Self(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map(|builder| {
                    Arc::new(builder.with_root_certificates(roots).with_no_client_auth())
                }),
        )
    }

    fn session(&self, host: &str) -> Result<ClientConnection, ConnectError> {
        let config = self
            .0
            .as_ref()
            .map_err(|error| ConnectError::TlsConfig(error.clone()))?;
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| ConnectError::ServerName(host.to_owned()))?;
        ClientConnection::new(Arc::clone(config), name).map_err(ConnectError::TlsSetup)
    }
}

/// A blocking mail connection, plain or encrypted with TLS.
pub struct Transport {
    socket: TcpStream,
    tls: Option<Box<ClientConnection>>,
}

impl Transport {
    /// Wraps a plain socket, typically for an in-band TLS upgrade.
    pub fn plain(socket: TcpStream) -> Self {
        Self { socket, tls: None }
    }

    /// Starts a TLS session on `socket`. The handshake runs on the next read
    /// or write, using `host` for SNI and certificate verification.
    pub fn tls(config: &TlsConfig, host: &str, socket: TcpStream) -> Result<Self, ConnectError> {
        Ok(Self {
            socket,
            tls: Some(Box::new(config.session(host)?)),
        })
    }

    /// Upgrades an unencrypted connection in place. The caller must read
    /// the peer's agreement and reject any buffered plaintext first.
    pub fn start_tls(&mut self, config: &TlsConfig, host: &str) -> Result<(), ConnectError> {
        if self.tls.is_some() {
            return Err(ConnectError::AlreadyEncrypted);
        }
        self.tls = Some(Box::new(config.session(host)?));
        Ok(())
    }

    /// Returns the underlying socket for timeout and address queries.
    pub fn socket(&self) -> &TcpStream {
        &self.socket
    }

    /// Sends TLS `close_notify` if encrypted, then shuts down the socket.
    /// The connection is being discarded, so failures are ignored.
    pub fn close(&mut self) {
        if let Some(tls) = &mut self.tls {
            tls.send_close_notify();
            drop(Stream::new(tls.as_mut(), &mut self.socket).flush());
        }
        drop(self.socket.shutdown(Shutdown::Both));
    }
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(tls) => Stream::new(tls.as_mut(), &mut self.socket).read(buf),
            None => self.socket.read(buf),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(tls) => Stream::new(tls.as_mut(), &mut self.socket).write(buf),
            None => self.socket.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.tls {
            Some(tls) => Stream::new(tls.as_mut(), &mut self.socket).flush(),
            None => self.socket.flush(),
        }
    }
}

/// A second handle on the socket that can wake blocked I/O from another
/// thread. It remains valid when the transport upgrades to TLS.
pub struct Link {
    socket: TcpStream,
    interrupted: AtomicBool,
}

impl Link {
    /// Clones the socket handle without opening another connection.
    pub fn new(socket: &TcpStream) -> io::Result<Self> {
        Ok(Self {
            socket: socket.try_clone()?,
            interrupted: AtomicBool::new(false),
        })
    }

    /// Whether shutdown was requested by an interrupter.
    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
    }

    /// Shuts down the socket without marking it interrupted.
    pub fn close(&self) {
        drop(self.socket.shutdown(Shutdown::Both));
    }

    /// Marks the connection interrupted, then shuts down its socket.
    pub fn interrupt(&self) {
        // Publish the flag before waking the blocked I/O thread.
        self.interrupted.store(true, Ordering::Release);
        self.close();
    }
}
