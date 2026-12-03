use serde::{Deserialize, Serialize};
use std::fmt;

/// How a proxy is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// SOCKS version 5 (RFC 1928); the proxy resolves host names.
    Socks5,
    /// An HTTP proxy asked to open a tunnel with `CONNECT`.
    HttpConnect,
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
}

/// One exact leaf certificate trusted for one server, however it was
/// issued: how a server with a self-signed certificate is accepted. The
/// connection's handshake signature is still checked against its key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertificatePin {
    /// Lowercase, without a trailing dot.
    pub host: String,
    pub port: u16,
    /// Uppercase hex SHA-256 of the certificate's DER encoding.
    pub sha256: String,
}

/// How the engine's connections are routed and whom they trust. Trust is
/// the Mozilla root set, the operating system's store where the platform has
/// one, the authorities listed here and the pinned certificates; there is no
/// way to switch verification off.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetworkSettings {
    pub proxy: Option<Proxy>,
    /// Certificate authorities the person added, in the order added.
    pub authorities: Vec<CertificateInfo>,
    pub pins: Vec<CertificatePin>,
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
