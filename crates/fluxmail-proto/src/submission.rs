//! What an account's way of sending mail accepts, so a client can grey out
//! the options it would refuse.

use serde::{Deserialize, Serialize};

/// How far ahead a server holds a message for later release
/// (`FUTURERELEASE`, RFC 4865).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HoldLimit {
    /// The longest wait it holds a message for, in seconds.
    pub max_interval: u32,
    /// The latest release time it accepts, in Unix seconds.
    pub max_until: i64,
}

/// What sending through an account accepts. For SMTP submission it is what
/// the server announced the last time the engine connected to it (the engine
/// connects once to ask when it has not yet); for the other protocols it is
/// what the protocol can carry at all.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubmissionCapabilities {
    /// The largest message, in bytes; `None` when no limit is known.
    pub max_size: Option<u64>,
    /// Delivery status notifications can be asked for (`DSN`, RFC 3461).
    pub dsn: bool,
    /// A message can be required to travel over TLS all the way
    /// (`REQUIRETLS`, RFC 8689).
    pub require_tls: bool,
    /// The server holds a message for later release; `None` when it does
    /// not.
    pub future_release: Option<HoldLimit>,
    /// A message can be given a priority the server's queue honors
    /// (`MT-PRIORITY`, RFC 6710).
    pub priority: bool,
    /// Messages may hold 8-bit text (`8BITMIME`) and addresses non-ASCII
    /// characters (`SMTPUTF8`).
    pub utf8: bool,
    /// The most recipients the server takes in one transaction (`LIMITS`,
    /// RFC 9422); the engine splits a larger message over several
    /// transactions. `None` when it states no limit.
    pub max_recipients: Option<u32>,
    /// The server delivers a message within a time asked or says it could
    /// not (`DELIVERBY`, RFC 2852): the shortest deadline in seconds it
    /// accepts for [`DeliverByMode::Return`](crate::DeliverByMode::Return),
    /// `Some(0)` for no minimum. `None` when it does not offer the
    /// extension.
    #[serde(default)]
    pub deliver_by: Option<u32>,
    /// The server's refusals lead with an enhanced status code
    /// (`ENHANCEDSTATUSCODES`, RFC 2034), which a [`Failure`](crate::Failure)
    /// then carries in its `status`.
    #[serde(default)]
    pub enhanced_status_codes: bool,
    /// When the engine last connected to the server, in Unix seconds; `None`
    /// for a protocol that has no submission server to ask.
    pub observed_at: Option<i64>,
}
