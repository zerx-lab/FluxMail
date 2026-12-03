//! What the engine needs from an LDAP client: searching a directory for
//! people and the S/MIME certificates it holds for them. The host passes a
//! [`DirectoryConnector`]; tests pass a fake one.

use std::fmt;

use fluxmail_proto::Directory;

use crate::{ClientCertificate, RemoteError};

/// What a directory is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryQuery<'a> {
    /// The entries whose address is exactly this one (lowercase), as the
    /// search for a recipient's certificate asks. The connector may return
    /// a few more than one person has.
    Address(&'a str),
    /// The entries whose name or address contains this text, as the search
    /// for an address asks. The connector limits how many it returns.
    Text(&'a str),
}

/// One entry a directory returned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryRecord {
    /// `displayName`, else `cn`; may be empty.
    pub name: String,
    /// The entry's `mail` values.
    pub addresses: Vec<String>,
    /// The certificates the entry holds, as the directory stores them: the
    /// DER of an X.509 certificate (`userCertificate;binary`) or a PKCS #7
    /// holding certificates (`userSMIMECertificate`), which
    /// [`Crypto::import`](crate::Crypto::import) reads both.
    pub certificates: Vec<Vec<u8>>,
}

/// What a directory is bound with.
#[derive(Clone, Copy)]
pub enum DirectoryAuth<'a> {
    /// The anonymous bind: the directory has neither a bind DN nor a client
    /// certificate.
    Anonymous,
    /// The bind password the secret store keeps, for the directory's
    /// `bind_dn` (a simple bind).
    Password(&'a str),
    /// The key store's certificate and key of the directory's
    /// `client_certificate`: presented in the TLS handshake and named by a
    /// SASL `EXTERNAL` bind.
    Certificate(ClientCertificate<'a>),
}

// Neither secret prints: logs and panics must not leak it.
impl fmt::Debug for DirectoryAuth<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Anonymous => "Anonymous",
            Self::Password(_) => "Password(<redacted>)",
            Self::Certificate(_) => "Certificate(<redacted>)",
        })
    }
}

/// Searches LDAP directories (RFC 4511 with the schema of RFC 4519 and RFC
/// 4523). A call connects, binds as `directory` says, searches below its
/// base and disconnects; it blocks on the network. The directory's
/// [`search`](Directory::search) settings say how many entries, with which
/// filter and attributes; a referral to the directory's own host is followed
/// with the same credentials, one to another host only when `auth` is
/// [`DirectoryAuth::Anonymous`].
pub trait DirectoryConnector: Send + Sync {
    /// Runs `query` against `directory`, bound as `auth` says. The connector
    /// refuses to send a password or offer a certificate over an
    /// unencrypted connection.
    fn search(
        &self,
        directory: &Directory,
        auth: DirectoryAuth<'_>,
        query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError>;
}
