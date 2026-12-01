use serde::{Deserialize, Serialize};

/// How a connection to a mail server is protected. Plain text is not
/// offered: passwords never cross the network unencrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// TLS from the first byte (IMAP 993, SMTP 465).
    Tls,
    /// A plain connection upgraded with STARTTLS before anything else is
    /// sent (IMAP 143, SMTP 587). A server that does not offer it is refused.
    StartTls,
}

/// One server an account talks to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Endpoint {
    /// A host name or IP address, without scheme or port.
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// Where an account's mail lives and the name it logs in with. The password
/// is not part of it: the engine keeps passwords in its secret store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServerSettings {
    /// The IMAP server mail is read from.
    pub incoming: Endpoint,
    /// The SMTP server mail is sent through.
    pub outgoing: Endpoint,
    /// The login name on both servers; often the address itself.
    pub username: String,
}
