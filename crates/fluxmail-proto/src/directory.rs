//! LDAP directories searched for correspondents and their S/MIME
//! certificates (RFC 4510 to 4523).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Security;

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
    /// The entry the engine binds as; `None` searches anonymously.
    pub bind_dn: Option<String>,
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
