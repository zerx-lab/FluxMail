//! What the engine needs from the host's network layer: the settings every
//! connection shares (proxy, trusted authorities, pins), and a look at the
//! certificates a server presents. The host passes a [`Network`]; tests pass
//! a fake one.

use fluxmail_proto::{CertificateInfo, CertificatePin, Endpoint, NewProxy, ServerProtocol};

use crate::RemoteError;

/// What connections opened from now on use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkConfig {
    /// Where every connection goes through; `None` connects directly.
    pub proxy: Option<NewProxy>,
    /// Certificate authorities trusted besides the web's and the system's,
    /// each DER.
    pub authorities: Vec<Vec<u8>>,
    pub pins: Vec<CertificatePin>,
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
}
