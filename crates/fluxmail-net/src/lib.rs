//! Blocking TCP and TLS transport for FluxMail's mail protocols.
//!
//! [`Network`] holds what every connection shares (proxies and the hosts
//! that skip them, trusted authorities, pins, revocation checking) and
//! opens the connections; [`Transport`] is one
//! connection, plain or encrypted; [`http::agent`] builds HTTP clients on
//! the same settings.

mod bypass;
mod cert;
mod dial;
mod dns;
pub mod http;
mod inspect;
mod network;
mod ocsp;
mod proxy;
mod relay;
mod revocation;
mod scope;
mod status;
mod system;
mod tls;

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ProtocolVersion, Stream};
use thiserror::Error;

pub use bypass::{Bypass, BypassError};
pub use cert::{
    CertificateDetails, CertificateError, check_anchor, describe, from_pem, hex, parse_sha256,
    sha256, spki_sha256, split_der,
};
pub use dial::Allow;
pub use dns::resolve as resolve_system;
pub use inspect::Upgrade;
pub use network::{Network, NetworkConfig, Pin, ProxyChoice, RevocationPolicy};
pub use proxy::{Proxy, ProxyCredentials, ProxyKind};
pub use scope::Scope;
pub use status::{Status, crl_status, crl_urls, ocsp_request, ocsp_status, ocsp_urls};
pub use system::{ProxyTraffic, SystemProxy, SystemProxyProblem, SystemProxySource};
pub use tls::{
    ClientIdentity, TlsConfig, UntrustedCertificate, incompatible, untrusted, untrusted_in,
};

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
    /// The resolver did not answer in time.
    #[error("resolving {host} took longer than {timeout:?}")]
    ResolveTimeout {
        /// Host passed to the resolver.
        host: String,
        /// How long the lookup was given.
        timeout: Duration,
    },
    /// The resolver returned no addresses.
    #[error("{host} has no address")]
    NoAddress {
        /// Host passed to the resolver.
        host: String,
    },
    /// The addresses of a direct destination could not be checked again after
    /// a local proxy address was seen.
    #[error("cannot verify the addresses of {host}")]
    Recheck {
        /// Host whose addresses could not be verified.
        host: String,
    },
    /// The host is not a destination the caller allows connecting to.
    #[error("{host} is not an allowed destination")]
    Forbidden {
        /// Host the caller wanted to reach.
        host: String,
    },
    /// The server did not switch to TLS, or showed no certificate.
    #[error("{host} did not switch to TLS: {reason}")]
    NoTls {
        /// Host the caller wanted to reach.
        host: String,
        /// What the server did instead.
        reason: String,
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
    /// The proxy could not be reached or refused the tunnel.
    #[error("proxy {proxy}: {reason}")]
    Proxy {
        /// The proxy's `host:port`.
        proxy: String,
        reason: String,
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
    /// The client certificate or its key is unusable.
    #[error("the client certificate is unusable: {0}")]
    Identity(String),
}

/// How long a connection waits on the network.
#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// For resolving the host name.
    pub resolve: Duration,
    /// For each address a host resolves to.
    pub connect: Duration,
    /// For each single read or write. A long transfer can continue as long
    /// as bytes keep moving.
    pub io: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            resolve: Duration::from_secs(10),
            connect: Duration::from_secs(15),
            io: Duration::from_secs(30),
        }
    }
}

impl Timeouts {
    /// These timeouts with `connect` and `io` replaced.
    #[must_use]
    pub fn with(self, connect: Duration, io: Duration) -> Self {
        Self {
            connect,
            io,
            ..self
        }
    }
}

/// What a SASL `-PLUS` mechanism binds the authentication to: the TLS
/// connection it runs inside (RFC 5056).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelBinding {
    /// `tls-exporter` (RFC 9266) or `tls-server-end-point` (RFC 5929).
    pub kind: &'static str,
    pub data: Vec<u8>,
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
            tls: Some(Box::new(session(config, host)?)),
        })
    }

    /// Upgrades an unencrypted connection in place. The caller must read
    /// the peer's agreement and reject any buffered plaintext first.
    pub fn start_tls(&mut self, config: &TlsConfig, host: &str) -> Result<(), ConnectError> {
        if self.tls.is_some() {
            return Err(ConnectError::AlreadyEncrypted);
        }
        self.tls = Some(Box::new(session(config, host)?));
        Ok(())
    }

    /// Whether the connection is encrypted (a TLS session was started, even
    /// if its handshake has not run yet).
    pub fn is_encrypted(&self) -> bool {
        self.tls.is_some()
    }

    /// Runs the TLS handshake now instead of with the first read or write.
    pub fn handshake(&mut self) -> io::Result<()> {
        if let Some(tls) = &mut self.tls {
            while tls.is_handshaking() {
                tls.complete_io(&mut self.socket)?;
            }
        }
        Ok(())
    }

    /// The certificates the server presented, its own first; `None` before
    /// the handshake or without TLS.
    pub fn peer_certificates(&self) -> Option<Vec<Vec<u8>>> {
        let chain = self.tls.as_ref()?.peer_certificates()?;
        Some(chain.iter().map(|der| der.as_ref().to_vec()).collect())
    }

    /// What a `-PLUS` SASL mechanism binds to, once the handshake is done:
    /// `tls-exporter` on TLS 1.3, else `tls-server-end-point`. `None`
    /// without TLS, before the handshake, or when the server certificate's
    /// signature algorithm has no hash to bind with.
    pub fn channel_binding(&self) -> Option<ChannelBinding> {
        let tls = self.tls.as_ref()?;
        if tls.is_handshaking() {
            return None;
        }
        if tls.protocol_version() == Some(ProtocolVersion::TLSv1_3) {
            let data = tls
                .export_keying_material([0u8; 32], b"EXPORTER-Channel-Binding", Some(&[]))
                .ok()?
                .to_vec();
            return Some(ChannelBinding {
                kind: "tls-exporter",
                data,
            });
        }
        let leaf = tls.peer_certificates()?.first()?;
        Some(ChannelBinding {
            kind: "tls-server-end-point",
            data: cert::end_point_digest(leaf.as_ref())?,
        })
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

fn session(config: &TlsConfig, host: &str) -> Result<ClientConnection, ConnectError> {
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| ConnectError::ServerName(host.to_owned()))?;
    ClientConnection::new(std::sync::Arc::clone(&config.0), name).map_err(ConnectError::TlsSetup)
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

#[cfg(test)]
mod tests;
