//! Server-side features beyond mail: filters and quotas.

use serde::{Deserialize, Serialize};

/// A Sieve script (RFC 5228) on the account's ManageSieve server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SieveScript {
    pub name: String,
    /// The one script the server runs; at most one is active.
    pub active: bool,
    pub content: String,
}

/// What the server lets an account use, and how much it does.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Quota {
    /// The quota root (IMAP, RFC 9208) or quota id (JMAP, RFC 9425); empty
    /// for an account-wide quota without one.
    pub root: String,
    pub resource: QuotaResource,
    pub used: u64,
    /// The hard limit; `None` when the server sets none (a JMAP quota may
    /// have no `hardLimit`): only `used` is known.
    #[serde(default)]
    pub limit: Option<u64>,
}

/// A quota root of an IMAP server with every limit it holds, as whoever
/// changes them needs to see it: the limits of a root are replaced together.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QuotaRoot {
    /// The root's name; empty for the account-wide one.
    pub root: String,
    /// The resources of the root that are limited; empty when none is.
    pub quotas: Vec<Quota>,
    /// The limits on resources [`QuotaResource`] has no name for.
    /// [`Command::SetQuota`](crate::Command::SetQuota) keeps them.
    pub others: Vec<OtherQuota>,
}

/// A limit on a resource FluxMail does not know.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OtherQuota {
    /// The server's name for the resource, in capitals.
    pub resource: String,
    /// How much is used, in the server's own unit.
    pub used: u64,
    /// The limit, in the server's own unit.
    pub limit: u64,
}

/// A limit to set on one resource of a quota root
/// ([`Command::SetQuota`](crate::Command::SetQuota)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QuotaLimit {
    pub resource: QuotaResource,
    /// The hard limit, in the unit [`Quota`] reports the resource in: bytes
    /// for storage and annotation storage, a count for the others.
    pub limit: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaResource {
    /// Bytes stored.
    Storage,
    /// Messages stored.
    Messages,
    /// Mailboxes counted under the root (IMAP `MAILBOX`, RFC 9208).
    Mailboxes,
    /// Bytes of annotations stored (IMAP `ANNOTATION-STORAGE`, RFC 9208).
    AnnotationStorage,
}
