//! LDAP directories searched for correspondents and their S/MIME
//! certificates (RFC 4510 to 4523).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{KeyId, Security};

id!(
    /// An LDAP directory the person added.
    DirectoryId
);

/// An LDAP directory as it is kept. The bind password is not part of it: the
/// secret store keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Directory {
    pub id: DirectoryId,
    /// What the person calls it.
    pub name: String,
    /// A host name or IP address, without scheme or port.
    pub host: String,
    /// Usually 636 with [`Security::Tls`] (LDAPS) and 389 otherwise.
    pub port: u16,
    pub security: Security,
    /// The entry searches start from, such as `dc=example,dc=com`.
    pub base_dn: String,
    /// The entry the engine binds as; `None` searches anonymously unless
    /// [`client_certificate`](Self::client_certificate) is set.
    pub bind_dn: Option<String>,
    /// The issued S/MIME certificate of the key store the engine
    /// authenticates with: presented in the TLS handshake and named by the
    /// SASL `EXTERNAL` bind. Needs [`Security::Tls`] or
    /// [`Security::StartTls`]; excludes a bind DN.
    #[serde(default)]
    pub client_certificate: Option<KeyId>,
    /// How searches are made. A directory kept before these settings
    /// existed has the defaults.
    #[serde(default)]
    pub search: DirectorySearch,
}

/// How a directory is searched. The defaults suit a directory that follows
/// RFC 4519: a search for an address is `(mail=<address>)`, one for text is
/// `(|(cn=*<text>*)(displayName=*<text>*)(mail=*<text>*))`, and the search
/// asks for `cn`, `displayName`, `mail`, `userCertificate` and
/// `userSMIMECertificate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DirectorySearch {
    /// Entries a search returns at most; `None` is 20 for a search for one
    /// address and 50 for a search for text.
    #[serde(default)]
    pub result_limit: Option<u32>,
    /// The filter of a search, in the string form of RFC 4515 with `%s`
    /// where the text or address goes (each `%s` is replaced by the value
    /// with `*`, `(`, `)`, `\` and NUL escaped, so a value never changes the
    /// filter's shape). `None` is the default filter. A search for an
    /// address uses it too, and the engine keeps only the entries that hold
    /// that address.
    #[serde(default)]
    pub filter: Option<String>,
    /// Attributes to ask for besides the defaults. A value of one that is an
    /// e-mail address (optionally prefixed `smtp:`) counts as one of the
    /// entry's addresses; a binary value that is a DER `SEQUENCE` counts as
    /// a certificate.
    #[serde(default)]
    pub attributes: Vec<String>,
}

/// The name and password a directory binds with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryLogin {
    pub dn: String,
    pub password: String,
}

// A password must not show up in logs.
impl fmt::Debug for DirectoryLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectoryLogin")
            .field("dn", &self.dn)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// A directory as it is added: the settings plus the login the engine keeps
/// in its secret store. A login needs [`Security::Tls`] or
/// [`Security::StartTls`]: the password is never sent unencrypted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDirectory {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub base_dn: String,
    pub login: Option<DirectoryLogin>,
    /// The key store's certificate to authenticate with instead of a login.
    #[serde(default)]
    pub client_certificate: Option<KeyId>,
    #[serde(default)]
    pub search: DirectorySearch,
}

/// One person a directory search found.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DirectoryEntry {
    /// The directory that holds the entry.
    pub directory: DirectoryId,
    /// The person's name (`cn`, or `displayName`); may be empty.
    pub name: String,
    /// One of the person's addresses (`mail`), lowercase; a person with
    /// several is several entries.
    pub address: String,
}

/// An S/MIME certificate the directories hold for an address and the engine
/// may import ([`Query::DiscoverCertificates`](crate::Query::DiscoverCertificates),
/// [`Command::ImportDiscoveredCertificate`](crate::Command::ImportDiscoveredCertificate)).
/// Only certificates for that address, valid now and not known to be revoked
/// are told of.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiscoveredCertificate {
    /// SHA-256 of the DER encoding; uppercase hex.
    pub fingerprint: String,
    /// The subject's common name, or the whole subject without one.
    pub subject: String,
    /// The addresses it is for, lowercase.
    pub addresses: Vec<String>,
    /// Seconds since the Unix epoch.
    pub not_before: i64,
    pub not_after: Option<i64>,
    /// Whether a directory reached over TLS returned it. Without that,
    /// anyone on the way to the directory could have put it in the answer.
    pub encrypted: bool,
}
