//! What the engine needs from an LDAP client: searching a directory for
//! people and the S/MIME certificates it holds for them. The host passes a
//! [`DirectoryConnector`]; tests pass a fake one.

use fluxmail_proto::Directory;

use crate::RemoteError;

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

/// Searches LDAP directories (RFC 4511 with the schema of RFC 4519 and RFC
/// 4523). A call connects, binds as `directory` says, searches below its
/// base and disconnects; it blocks on the network.
pub trait DirectoryConnector: Send + Sync {
    /// Runs `query` against `directory`. `password` is the bind password the
    /// secret store keeps, for a directory with a `bind_dn`; the connector
    /// refuses to send it over an unencrypted connection.
    fn search(
        &self,
        directory: &Directory,
        password: Option<&str>,
        query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError>;
}
