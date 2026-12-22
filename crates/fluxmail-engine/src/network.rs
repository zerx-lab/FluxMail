//! What the engine needs from the host's network layer: the settings every
//! connection shares (proxy, trusted authorities, pins), and a look at the
//! certificates a server presents. The host passes a [`Network`]; tests pass
//! a fake one.

use std::any::Any;

use fluxmail_proto::{
    AccountId, CertificateInfo, CertificatePin, Endpoint, NewProxy, NewProxyRoute, ProxyMode,
    RevocationPolicy, ServerProtocol, SystemProxy,
};

use crate::RemoteError;

/// What connections opened from now on use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkConfig {
    /// Where connections go through when `mode` is [`ProxyMode::Manual`];
    /// `None` connects directly.
    pub proxy: Option<NewProxy>,
    pub mode: ProxyMode,
    /// Destinations that skip every proxy (already checked with
    /// [`Network::check_bypass`]).
    pub bypass: Vec<String>,
    /// The accounts whose connections are routed their own way.
    pub accounts: Vec<(AccountId, NewProxyRoute)>,
    /// Certificate authorities trusted besides the web's and the system's,
    /// each DER.
    pub authorities: Vec<Vec<u8>>,
    pub pins: Vec<CertificatePin>,
    pub revocation: RevocationPolicy,
}

/// A certificate authority a person added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    /// The DER encoding, which the engine keeps and hands back in
    /// [`NetworkConfig::authorities`].
    pub der: Vec<u8>,
    pub info: CertificateInfo,
}

/// The network settings and server inspection the engine uses.
pub trait Network: Send + Sync {
    /// Makes connections opened from now on follow `config`. A connection
    /// already open keeps what it was opened with.
    fn apply(&self, config: &NetworkConfig);

    /// Reads the certificates in `pem` as trust anchors. The error is what
    /// is wrong with the text or with the first certificate that cannot
    /// anchor trust.
    fn read_authorities(&self, pem: &str) -> Result<Vec<Authority>, String>;

    /// Connects to `endpoint` (upgrading to TLS the way `protocol` does) and
    /// returns the certificates the server presents, its own first, without
    /// trusting them.
    fn server_certificates(
        &self,
        protocol: ServerProtocol,
        endpoint: &Endpoint,
    ) -> Result<Vec<CertificateInfo>, RemoteError>;

    /// Whether every rule is a destination the host can skip a proxy for
    /// (a host name, a `.domain`, an address or a network); the error says
    /// which rule is not.
    fn check_bypass(&self, rules: &[String]) -> Result<(), String>;

    /// Reads the proxy [`ProxyMode::System`] follows from the system, and
    /// makes connections opened from now on follow what it found. May wait
    /// for the operating system.
    fn system_proxy(&self) -> SystemProxy;

    /// Makes the connections the calling thread opens belong to `account`
    /// until the returned guard is dropped, so that its own proxy applies.
    /// The guard belongs to the thread.
    fn enter(&self, account: AccountId) -> Box<dyn Any>;
}
