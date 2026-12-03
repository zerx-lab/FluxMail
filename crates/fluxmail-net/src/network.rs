//! What every connection of the process shares: the proxy, the certificate
//! authorities and pins the person added, and the operating system's trust
//! store. The engine updates one [`Network`]; each connector reads it when it
//! connects, so a change applies to the next connection.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use rustls::RootCertStore;
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;

use crate::proxy::{self, Proxy};
use crate::tls::{ClientIdentity, Inspector, TlsConfig, Verifier};
use crate::{Allow, ConnectError, Timeouts, dial, dns, tls};

/// One exact leaf certificate trusted for one `host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub host: String,
    pub port: u16,
    /// SHA-256 of the certificate's DER encoding.
    pub sha256: [u8; 32],
}

/// Everything [`Network::configure`] replaces.
#[derive(Debug, Clone, Default)]
pub struct NetworkConfig {
    /// Where every connection goes through; `None` connects directly.
    pub proxy: Option<Proxy>,
    /// Certificate authorities trusted besides the web's and the system's,
    /// each DER.
    pub authorities: Vec<Vec<u8>>,
    pub pins: Vec<Pin>,
}

struct State {
    proxy: Option<Proxy>,
    authorities: Vec<CertificateDer<'static>>,
    pins: HashMap<(String, u16), [u8; 32]>,
    /// Built on first use and after each change of the authorities.
    verifier: Option<Arc<WebPkiServerVerifier>>,
}

/// The shared network settings. Clones share state.
///
/// Trust is the Mozilla root set (`webpki-roots`), the operating system's
/// store where the platform has one (`rustls-native-certs`: the keychain on
/// macOS, the certificate store on Windows, the system bundle on Linux;
/// iOS and Android contribute nothing there and rely on the Mozilla set), the
/// authorities added with [`configure`](Self::configure) and the exact leaf
/// certificates pinned for a `host:port`. There is no way to skip
/// verification.
#[derive(Clone)]
pub struct Network {
    state: Arc<RwLock<State>>,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network").finish_non_exhaustive()
    }
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

/// The system's roots, read once: loading them can take a while.
fn native_roots() -> &'static [CertificateDer<'static>] {
    static NATIVE: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    NATIVE.get_or_init(|| {
        let loaded = rustls_native_certs::load_native_certs();
        for error in &loaded.errors {
            log::warn!("cannot read a system certificate: {error}");
        }
        loaded.certs
    })
}

impl Network {
    /// Direct connections, trusting the web's and the system's roots.
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(State {
                proxy: None,
                authorities: Vec::new(),
                pins: HashMap::new(),
                verifier: None,
            })),
            // Name the provider even if another dependency enables a second one.
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }

    /// Replaces the proxy, the added authorities and the pins; connections
    /// opened from now on use them.
    pub fn configure(&self, config: NetworkConfig) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        state.proxy = config.proxy;
        state.authorities = config
            .authorities
            .into_iter()
            .map(CertificateDer::from)
            .collect();
        state.pins = config
            .pins
            .into_iter()
            .map(|pin| (pin_key(&pin.host, pin.port), pin.sha256))
            .collect();
        state.verifier = None;
    }

    /// The proxy connections go through.
    pub fn proxy(&self) -> Option<Proxy> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .proxy
            .clone()
    }

    /// Opens a connection to `host:port`, through the proxy when one is set
    /// (which then resolves the name). Sets the socket's timeouts and
    /// disables Nagle's algorithm for small commands.
    pub fn connect(
        &self,
        host: &str,
        port: u16,
        timeouts: Timeouts,
    ) -> Result<TcpStream, ConnectError> {
        self.connect_where(host, port, timeouts, &|_| true)
    }

    /// Like [`connect`](Self::connect), for a destination chosen by someone
    /// else: only addresses that pass `allow` are dialed, and a host with
    /// one that does not fails with [`ConnectError::Forbidden`].
    ///
    /// Through a proxy the proxy resolves the name, so only a host written
    /// as an address can be checked; whoever sets a proxy accepts what it
    /// reaches.
    pub fn connect_where(
        &self,
        host: &str,
        port: u16,
        timeouts: Timeouts,
        allow: &Allow,
    ) -> Result<TcpStream, ConnectError> {
        let Some(proxy) = self.proxy() else {
            return dial::connect(host, port, timeouts, allow);
        };
        if let Some(ip) = dns::literal(host)
            && !allow(ip)
        {
            return Err(ConnectError::Forbidden {
                host: host.to_owned(),
            });
        }
        let mut tcp =
            dial::connect(&proxy.host, proxy.port, timeouts, &|_| true).map_err(|error| {
                ConnectError::Proxy {
                    proxy: format!("{}:{}", proxy.host, proxy.port),
                    reason: error.to_string(),
                }
            })?;
        proxy::tunnel(&mut tcp, &proxy, host, port)?;
        Ok(tcp)
    }

    /// The TLS configuration for a connection to `host:port`, offering
    /// `identity` to a server that asks for a client certificate.
    pub fn tls(
        &self,
        host: &str,
        port: u16,
        identity: Option<&ClientIdentity>,
    ) -> Result<TlsConfig, ConnectError> {
        let inner = self.verifier()?;
        let pin = self
            .state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .pins
            .get(&pin_key(host, port))
            .copied();
        tls::config(&self.provider, Arc::new(Verifier { inner, pin }), identity)
    }

    /// A TLS configuration that completes the handshake with whatever
    /// certificate the server presents, so [`Transport::peer_certificates`]
    /// can show it. Connections made with it must not carry data.
    ///
    /// [`Transport::peer_certificates`]: crate::Transport::peer_certificates
    pub fn inspector(&self) -> Result<TlsConfig, ConnectError> {
        tls::config(
            &self.provider,
            Arc::new(Inspector(self.provider.signature_verification_algorithms)),
            None,
        )
    }

    fn verifier(&self) -> Result<Arc<WebPkiServerVerifier>, ConnectError> {
        if let Some(verifier) = &self
            .state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .verifier
        {
            return Ok(Arc::clone(verifier));
        }
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(verifier) = &state.verifier {
            return Ok(Arc::clone(verifier));
        }
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let (_, ignored) = roots.add_parsable_certificates(native_roots().iter().cloned());
        if ignored > 0 {
            log::debug!("{ignored} system certificates are not usable as trust anchors");
        }
        for authority in &state.authorities {
            if let Err(error) = roots.add(authority.clone()) {
                log::warn!("a trusted certificate authority is unusable: {error}");
            }
        }
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::clone(&self.provider),
        )
        .build()
        .map_err(|error| ConnectError::TlsConfig(rustls::Error::General(error.to_string())))?;
        state.verifier = Some(Arc::clone(&verifier));
        Ok(verifier)
    }
}

/// Hosts are case-insensitive and may end in a dot.
fn pin_key(host: &str, port: u16) -> (String, u16) {
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    (host.trim_end_matches('.').to_ascii_lowercase(), port)
}
