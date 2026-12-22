//! What every connection of the process shares: the proxy and which hosts
//! skip it, the certificate authorities and pins the person added, the
//! operating system's trust store, revocation checking, and the TLS
//! configurations built from them. The engine updates one [`Network`]; each
//! connector reads it when it connects, so a change applies to the next
//! connection.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::{Arc, LazyLock, PoisonError, RwLock, Weak};

use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConnection, RootCertStore, StreamOwned};

use crate::bypass::Bypass;
use crate::proxy::{self, Proxy, ProxyKind};
use crate::revocation::{CrlStore, HttpFetch, Revocation};
use crate::scope::{self, Scope};
use crate::system::{System, SystemProxy};
use crate::tls::{ClientIdentity, Inspector, PinSet, TlsConfig, Verifier};
use crate::{Allow, ConnectError, Timeouts, dial, dns, relay, tls};

/// One exact leaf certificate, or one public key, trusted for one
/// `host:port`. A server can have several at once, so a certificate can be
/// replaced without a gap: add the new one, then drop the old.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub host: String,
    pub port: u16,
    /// SHA-256 of the certificate's DER encoding, or (in
    /// [`NetworkConfig::key_pins`]) of its `SubjectPublicKeyInfo`.
    pub sha256: [u8; 32],
}

/// How connections reach the network.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProxyChoice {
    /// Straight to the server.
    #[default]
    Direct,
    /// Through this proxy.
    Proxy(Proxy),
    /// Through the proxy the environment names (`ALL_PROXY`, `HTTPS_PROXY`,
    /// `HTTP_PROXY`, minus the hosts of `NO_PROXY`), else the one of the
    /// operating system's settings, minus its exceptions. Without one the
    /// connection is direct, as it is to this machine; a variable that
    /// names an unusable proxy fails the connection. A change reaches the
    /// connections opened a few seconds later. See
    /// [`Network::system_proxy`] for what was found.
    System,
}

/// Whether the certificates of servers are looked up for revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RevocationPolicy {
    /// No checks.
    Off,
    /// A stapled OCSP response and the certificate revocation lists the
    /// chain names (fetched over HTTP, kept until they expire) are checked.
    /// A revoked certificate is refused; a list that cannot be fetched or
    /// read is logged and the connection goes on.
    #[default]
    SoftFail,
}

/// Everything [`Network::configure`] replaces.
#[derive(Debug, Clone, Default)]
pub struct NetworkConfig {
    /// How connections go out unless a scope below says otherwise.
    pub proxy: ProxyChoice,
    /// Destinations that skip every proxy.
    pub bypass: Vec<Bypass>,
    /// Per-scope overrides of `proxy`, keyed by the name a thread entered
    /// with [`Network::enter`] (one per account in the engine). A scope
    /// without an entry follows `proxy`.
    pub scoped: Vec<(String, ProxyChoice)>,
    /// Certificate authorities trusted besides the web's and the system's,
    /// each DER.
    pub authorities: Vec<Vec<u8>>,
    /// Leaf certificates trusted for a `host:port`.
    pub pins: Vec<Pin>,
    /// Leaf public keys (SPKI hashes) trusted for a `host:port`.
    pub key_pins: Vec<Pin>,
    pub revocation: RevocationPolicy,
}

/// How many TLS configurations are kept for reuse.
const MAX_TLS_CONFIGS: usize = 256;

/// Which TLS configuration: one per server endpoint and client identity,
/// because the pins the verifier knows belong to a `host:port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TlsKey {
    endpoint: (String, u16),
    identity: Option<[u8; 32]>,
    revocation: bool,
}

/// The roots and the verifier built from them.
struct Trust {
    roots: Arc<RootCertStore>,
    verifier: Arc<WebPkiServerVerifier>,
}

struct State {
    proxy: ProxyChoice,
    bypass: Vec<Bypass>,
    scoped: HashMap<String, ProxyChoice>,
    authorities: Vec<CertificateDer<'static>>,
    pins: HashMap<(String, u16), PinSet>,
    revocation: RevocationPolicy,
    /// Built on first use and after each change of the authorities.
    trust: Option<Arc<Trust>>,
    /// Built on first use of an endpoint and after each configuration.
    tls: HashMap<TlsKey, TlsConfig>,
    /// Counts configurations, so that a TLS configuration built from the
    /// settings of before one is not kept.
    generation: u64,
}

/// The shared network settings. Clones share state.
///
/// Trust is the Mozilla root set (`webpki-roots`), the operating system's
/// store where the platform has one (`rustls-native-certs`: the keychain on
/// macOS, the certificate store on Windows, the system bundle on Linux;
/// iOS and Android contribute nothing there and rely on the Mozilla set), the
/// authorities added with [`configure`](Self::configure) and the leaf
/// certificates or keys pinned for a `host:port`. There is no way to skip
/// verification.
#[derive(Clone)]
pub struct Network {
    state: Arc<RwLock<State>>,
    provider: Arc<CryptoProvider>,
    system: Arc<System>,
    crls: Arc<CrlStore>,
    /// Off for the connections that fetch revocation lists.
    checks_revocation: bool,
}

/// A [`Network`] that does not keep its settings alive.
#[derive(Clone)]
pub(crate) struct WeakNetwork {
    state: Weak<RwLock<State>>,
    provider: Arc<CryptoProvider>,
    system: Arc<System>,
    crls: Arc<CrlStore>,
}

impl std::fmt::Debug for WeakNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakNetwork").finish_non_exhaustive()
    }
}

impl WeakNetwork {
    pub(crate) fn upgrade(&self) -> Option<Network> {
        Some(Network {
            state: self.state.upgrade()?,
            provider: Arc::clone(&self.provider),
            system: Arc::clone(&self.system),
            crls: Arc::clone(&self.crls),
            checks_revocation: true,
        })
    }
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
    static NATIVE: LazyLock<Vec<CertificateDer<'static>>> = LazyLock::new(|| {
        let loaded = rustls_native_certs::load_native_certs();
        for error in &loaded.errors {
            log::warn!("cannot read a system certificate: {error}");
        }
        loaded.certs
    });
    &NATIVE
}

impl Network {
    /// Direct connections, trusting the web's and the system's roots and
    /// checking revocation.
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(State {
                proxy: ProxyChoice::Direct,
                bypass: Vec::new(),
                scoped: HashMap::new(),
                authorities: Vec::new(),
                pins: HashMap::new(),
                revocation: RevocationPolicy::SoftFail,
                trust: None,
                tls: HashMap::new(),
                generation: 0,
            })),
            // Name the provider even if another dependency enables a second one.
            provider: Arc::new(rustls::crypto::ring::default_provider()),
            system: Arc::new(System::new()),
            crls: Arc::new(CrlStore::default()),
            checks_revocation: true,
        }
    }

    /// Follows `system` instead of the one this process runs in.
    #[cfg(test)]
    pub(crate) fn with_system(mut self, system: System) -> Self {
        self.system = Arc::new(system);
        self
    }

    pub(crate) fn weak(&self) -> WeakNetwork {
        WeakNetwork {
            state: Arc::downgrade(&self.state),
            provider: Arc::clone(&self.provider),
            system: Arc::clone(&self.system),
            crls: Arc::clone(&self.crls),
        }
    }

    /// This network for connections that must not check revocation: the
    /// ones that download revocation lists.
    pub(crate) fn without_revocation(&self) -> Self {
        Self {
            checks_revocation: false,
            ..self.clone()
        }
    }

    /// Makes the connections this thread opens belong to scope `key` until
    /// the guard drops, so that [`NetworkConfig::scoped`] applies to them.
    pub fn enter(&self, key: &str) -> Scope {
        Scope::enter(key)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces the proxies, the added authorities and the pins;
    /// connections opened from now on use them.
    pub fn configure(&self, config: NetworkConfig) {
        let mut state = self.write();
        state.proxy = config.proxy;
        state.bypass = config.bypass;
        state.scoped = config.scoped.into_iter().collect();
        state.authorities = config
            .authorities
            .into_iter()
            .map(CertificateDer::from)
            .collect();
        let mut pins: HashMap<(String, u16), PinSet> = HashMap::new();
        for pin in config.pins {
            let set = pins.entry(pin_key(&pin.host, pin.port)).or_default();
            if !set.certificates.contains(&pin.sha256) {
                set.certificates.push(pin.sha256);
            }
        }
        for pin in config.key_pins {
            let set = pins.entry(pin_key(&pin.host, pin.port)).or_default();
            if !set.keys.contains(&pin.sha256) {
                set.keys.push(pin.sha256);
            }
        }
        state.pins = pins;
        state.revocation = config.revocation;
        state.trust = None;
        state.tls.clear();
        state.generation += 1;
    }

    /// The proxy choice connections follow outside any scope.
    pub fn proxy(&self) -> ProxyChoice {
        self.read().proxy.clone()
    }

    /// What [`ProxyChoice::System`] follows, read now: it may wait a moment
    /// for the operating system. Connections opened from now on use it.
    pub fn system_proxy(&self) -> SystemProxy {
        self.system.describe()
    }

    /// The proxy a connection to `host` goes through right now, if any:
    /// the current scope's choice, else the global one, unless a bypass rule
    /// (or, for [`ProxyChoice::System`], one of the system's exceptions)
    /// names the host.
    pub fn route(&self, host: &str) -> Result<Option<Proxy>, ConnectError> {
        {
            let state = self.read();
            if state.bypass.iter().any(|rule| rule.matches(host)) {
                return Ok(None);
            }
            let scope = scope::current();
            let choice = scope
                .as_deref()
                .and_then(|key| state.scoped.get(key))
                .unwrap_or(&state.proxy);
            match choice {
                ProxyChoice::Direct => return Ok(None),
                ProxyChoice::Proxy(proxy) => return Ok(Some(proxy.clone())),
                ProxyChoice::System => {}
            }
        }
        // The settings stay free while the operating system answers.
        self.system
            .route(host)
            .map_err(|reason| ConnectError::Proxy {
                proxy: "the environment".to_owned(),
                reason,
            })
    }

    /// Opens a connection to `host:port`, through the proxy when one
    /// applies (which then resolves the name). Sets the socket's timeouts
    /// and disables Nagle's algorithm for small commands.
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
        self.connect_where_with(host, port, timeouts, allow, &dns::resolve)
    }

    /// Like [`connect_where`](Self::connect_where), with the addresses of a
    /// direct connection chosen by `resolve`. Through a proxy, the proxy
    /// resolves the name and `resolve` is not called.
    pub(crate) fn connect_where_with(
        &self,
        host: &str,
        port: u16,
        timeouts: Timeouts,
        allow: &Allow,
        resolve: &crate::http::DirectResolver,
    ) -> Result<TcpStream, ConnectError> {
        let Some(proxy) = self.route(host)? else {
            let addresses = resolve(host, port, timeouts.resolve)?;
            return dial::connect_addresses(host, port, addresses, timeouts, allow);
        };
        self.connect_through_proxy(proxy, host, port, timeouts, allow)
    }

    fn connect_through_proxy(
        &self,
        proxy: Proxy,
        host: &str,
        port: u16,
        timeouts: Timeouts,
        allow: &Allow,
    ) -> Result<TcpStream, ConnectError> {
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
                    proxy: proxy.label(),
                    reason: error.to_string(),
                }
            })?;
        if proxy.kind == ProxyKind::Https {
            return self.tunnel_over_tls(tcp, &proxy, host, port, timeouts);
        }
        proxy::tunnel(&mut tcp, &proxy, host, port)?;
        Ok(tcp)
    }

    /// Opens the tunnel through an HTTPS proxy: TLS to the proxy (verified
    /// like any server, including its pins), `CONNECT` inside it, and a
    /// loopback socket standing in for the tunnel.
    fn tunnel_over_tls(
        &self,
        tcp: TcpStream,
        proxy: &Proxy,
        host: &str,
        port: u16,
        timeouts: Timeouts,
    ) -> Result<TcpStream, ConnectError> {
        let config = self
            .tls(&proxy.host, proxy.port, None)
            .map_err(|error| proxy.failed(error.to_string()))?;
        let name = ServerName::try_from(proxy.host.clone())
            .map_err(|_| proxy.failed(format!("{:?} is not a valid server name", proxy.host)))?;
        let connection = ClientConnection::new(Arc::clone(&config.0), name)
            .map_err(|error| proxy.failed(format!("TLS setup failed: {error}")))?;
        let mut stream = StreamOwned::new(connection, tcp);
        proxy::tunnel(&mut stream, proxy, host, port)?;
        relay::spawn(stream, timeouts.io)
            .map_err(|error| proxy.failed(format!("cannot relay the tunnel: {error}")))
    }

    /// The TLS configuration for a connection to `host:port`, offering
    /// `identity` to a server that asks for a client certificate.
    ///
    /// The configuration is built once per endpoint and identity and handed
    /// out again until [`configure`](Self::configure) changes the settings;
    /// the connections made from it share a session store, so they can
    /// resume each other's TLS sessions.
    pub fn tls(
        &self,
        host: &str,
        port: u16,
        identity: Option<&ClientIdentity>,
    ) -> Result<TlsConfig, ConnectError> {
        let key = TlsKey {
            endpoint: pin_key(host, port),
            identity: identity.map(ClientIdentity::id),
            revocation: self.checks_revocation,
        };
        if let Some(config) = self.read().tls.get(&key) {
            return Ok(config.clone());
        }
        let trust = self.trust()?;
        let (pins, generation, revocation) = {
            let state = self.read();
            (
                state.pins.get(&key.endpoint).cloned().unwrap_or_default(),
                state.generation,
                state.revocation,
            )
        };
        let revocation =
            (self.checks_revocation && revocation == RevocationPolicy::SoftFail).then(|| {
                Revocation::new(
                    Arc::clone(&trust.roots),
                    Arc::clone(&self.provider),
                    Arc::clone(&self.crls),
                    Arc::new(HttpFetch::new(self.weak())),
                )
            });
        let config = tls::config(
            &self.provider,
            Arc::new(Verifier {
                inner: Arc::clone(&trust.verifier),
                pins,
                revocation,
            }),
            identity,
        )?;
        let mut state = self.write();
        if state.generation != generation {
            // Settings changed while this was built; it belongs to the old ones.
            return Ok(config);
        }
        if state.tls.len() >= MAX_TLS_CONFIGS {
            state.tls.clear();
        }
        Ok(state.tls.entry(key).or_insert(config).clone())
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

    fn trust(&self) -> Result<Arc<Trust>, ConnectError> {
        if let Some(trust) = &self.read().trust {
            return Ok(Arc::clone(trust));
        }
        let mut state = self.write();
        if let Some(trust) = &state.trust {
            return Ok(Arc::clone(trust));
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
        let roots = Arc::new(roots);
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::clone(&roots),
            Arc::clone(&self.provider),
        )
        .build()
        .map_err(|error| ConnectError::TlsConfig(rustls::Error::General(error.to_string())))?;
        let trust = Arc::new(Trust { roots, verifier });
        state.trust = Some(Arc::clone(&trust));
        Ok(trust)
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
