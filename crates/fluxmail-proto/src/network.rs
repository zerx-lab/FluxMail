use serde::{Deserialize, Serialize};
use std::fmt;

use crate::AccountId;

/// How a proxy is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// SOCKS version 5 (RFC 1928); the proxy resolves host names.
    Socks5,
    /// An HTTP proxy asked to open a tunnel with `CONNECT`.
    HttpConnect,
    /// SOCKS version 4, or 4a for a host name, which the proxy then
    /// resolves. The login name is the user id; there is no password.
    Socks4,
    /// An HTTP proxy reached over TLS (its certificate is verified like any
    /// server's, pins included) and then asked to open a tunnel with
    /// `CONNECT`.
    Https,
}

/// The proxy every connection the engine opens goes through: mail servers,
/// OAuth, JMAP, Gmail and Graph, autoconfiguration and DNS over HTTPS. The
/// loopback redirect that receives an OAuth grant never does. The password
/// is kept in the secret store and is never part of the settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    /// The login name, when the proxy asks for one (RFC 1929, HTTP Basic).
    pub username: Option<String>,
}

/// A proxy login.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyLogin {
    pub username: String,
    pub password: String,
}

// A password must not show up in logs.
impl fmt::Debug for ProxyLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyLogin")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// A proxy as it is set: the settings plus the login the engine keeps in
/// its secret store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewProxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub login: Option<ProxyLogin>,
}

/// What a certificate says of itself, for a person to judge it by.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertificateInfo {
    /// SHA-256 of the DER encoding; uppercase hex. What is pinned and what
    /// [`Command::PinCertificate`](crate::Command::PinCertificate) takes.
    pub sha256: String,
    pub subject: String,
    pub issuer: String,
    /// Seconds since the Unix epoch.
    pub not_before: i64,
    pub not_after: i64,
    /// The DNS names and addresses it is valid for (subject alternative
    /// names), lowercase.
    pub names: Vec<String>,
    /// SHA-256 of its `SubjectPublicKeyInfo`, uppercase hex: what
    /// [`Command::PinPublicKey`](crate::Command::PinPublicKey) takes. Told
    /// of the certificates a server presents
    /// ([`Query::ServerCertificate`](crate::Query::ServerCertificate));
    /// `None` where it was not read.
    #[serde(default)]
    pub public_key_sha256: Option<String>,
}

/// One exact leaf certificate, or one public key, trusted for one server,
/// however it was issued: how a server with a self-signed certificate is
/// accepted. A server may have several, so that a certificate can be
/// replaced without a gap. The connection's handshake signature is still
/// checked against its key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertificatePin {
    /// Lowercase, without a trailing dot.
    pub host: String,
    pub port: u16,
    /// What the digest is of.
    #[serde(default)]
    pub kind: PinKind,
    /// Uppercase hex SHA-256 of what `kind` names.
    pub sha256: String,
}

/// What a pin's digest is taken over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    /// The DER encoding of the certificate: that one certificate.
    #[default]
    Certificate,
    /// The DER encoding of the certificate's `SubjectPublicKeyInfo`: any
    /// certificate of that key, so the certificate can be renewed without a
    /// new pin.
    PublicKey,
}

/// Where the global proxy comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// The proxy set with [`Command::SetProxy`](crate::Command::SetProxy),
    /// or none: connections go straight out.
    #[default]
    Manual,
    /// The proxy the environment names (`ALL_PROXY`, `HTTPS_PROXY`,
    /// `HTTP_PROXY`, minus the hosts of `NO_PROXY`), else the one of the
    /// operating system's settings, minus its exceptions. Automatic
    /// configuration scripts (PAC) are not run.
    /// [`Query::SystemProxy`](crate::Query::SystemProxy) tells what that is.
    System,
}

/// Whether a server's certificate is looked up for revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationPolicy {
    /// No lookups.
    Off,
    /// The OCSP response a server staples and the certificate revocation
    /// lists its chain names (HTTP, kept until they expire) are checked. A
    /// revoked certificate is refused; a lookup that fails is logged and the
    /// connection goes on.
    #[default]
    SoftFail,
}

/// How one account's connections are routed, in place of the global way.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyRoute {
    /// Straight to the servers, whatever the global proxy.
    Direct,
    /// The system's proxy, as [`ProxyMode::System`].
    System,
    /// This proxy.
    Proxy(Proxy),
}

/// A [`ProxyRoute`] as it is set: a proxy comes with its login.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewProxyRoute {
    #[default]
    Direct,
    System,
    Proxy(NewProxy),
}

/// An account whose connections do not follow the global proxy.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccountProxy {
    pub account: AccountId,
    pub route: ProxyRoute,
}

/// How the engine's connections are routed and whom they trust. Trust is
/// the Mozilla root set, the operating system's store where the platform has
/// one, the authorities listed here and the pinned certificates and keys;
/// there is no way to switch verification off.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetworkSettings {
    /// The manual proxy, used when `mode` is [`ProxyMode::Manual`].
    pub proxy: Option<Proxy>,
    #[serde(default)]
    pub mode: ProxyMode,
    /// Destinations that skip every proxy: a host name (`mail.example.com`),
    /// a domain and its subdomains (`.example.com`) or a network
    /// (`10.0.0.0/8`, `fd00::/8`).
    #[serde(default)]
    pub bypass: Vec<String>,
    /// Accounts that route their connections their own way; the others
    /// follow `proxy` and `mode`.
    #[serde(default)]
    pub accounts: Vec<AccountProxy>,
    /// Certificate authorities the person added, in the order added.
    pub authorities: Vec<CertificateInfo>,
    /// Pins in the order added; a server may have several.
    pub pins: Vec<CertificatePin>,
    #[serde(default)]
    pub revocation: RevocationPolicy,
}

/// The traffic a system names a proxy for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyTraffic {
    All,
    Socks,
    Https,
    Http,
}

/// One proxy a system names. Whether it takes a login is not told.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SystemProxyEntry {
    pub traffic: ProxyTraffic,
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
}

/// Where the system's proxy was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemProxySource {
    /// The environment variables, which come before the settings.
    Environment,
    /// The operating system's settings.
    Settings,
    /// Nowhere: connections are direct.
    #[default]
    None,
}

/// Why the system's proxy cannot be told or used.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemProxyProblem {
    /// The operating system's settings cannot be read on this platform.
    /// Connections are direct.
    Unsupported,
    /// Reading the settings failed. Connections are direct meanwhile.
    Unreadable,
    /// This environment variable names no usable proxy. Connections fail.
    UnusableVariable(String),
}

/// What [`ProxyMode::System`] follows, on the machine the engine runs on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SystemProxy {
    pub source: SystemProxySource,
    /// The proxies named; every connection uses the first.
    pub proxies: Vec<SystemProxyEntry>,
    /// The destinations that skip them, as the system writes them. This
    /// machine itself always does.
    pub exceptions: Vec<String>,
    /// The system has an automatic configuration script (PAC), which the
    /// engine does not run: connections use `proxies`, or are direct.
    pub script_ignored: bool,
    /// The system looks for such a script on the network by itself, which
    /// the engine does not do.
    pub detection_ignored: bool,
    pub problem: Option<SystemProxyProblem>,
}

/// Which protocol speaks on an endpoint. The endpoint alone does not say:
/// the protocol decides how a connection is upgraded to TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerProtocol {
    Imap,
    Pop3,
    Smtp,
    ManageSieve,
    /// A TLS server of HTTPS (JMAP, Graph, Gmail); the endpoint's security
    /// is ignored, as the connection is TLS from the first byte.
    Https,
}
