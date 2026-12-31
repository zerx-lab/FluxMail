//! Private review notes on the sent request. Nothing here is a signature,
//! a delivery receipt, or a decision sent to another person.
use crate::{AccountId, MailboxId, MessageId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Pending,
    Approved,
    Revise,
    Rejected,
}

/// No local database IDs, subject or body in a portable evidence link.
/// Resolve within the original account, branch and reviewer's address.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewKey {
    #[debug(skip)]
    pub rfc_id: String,
    pub date: i64,
    #[debug(skip)]
    pub digest: [u8; 32],
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewPerson {
    #[debug(skip)]
    pub address: String,
    pub decision: ReviewDecision,
    pub evidence: Option<ReviewKey>,
    pub recorded_at: Option<i64>,
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewVersion {
    #[debug(skip)]
    pub name: String,
    pub started_at: i64,
    pub people: Vec<ReviewPerson>,
}

impl ReviewVersion {
    pub const MAX_VERSIONS: usize = 20;
    pub const MAX_PEOPLE: usize = 50;
    pub const MAX_NAME: usize = 100;
}

/// Ephemeral selection, rechecked together with the original sent mail.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMail {
    pub message: MessageId,
    pub mailbox: MailboxId,
    #[debug(skip)]
    pub sender: String,
    #[debug(skip)]
    pub subject: String,
    pub key: ReviewKey,
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRegister {
    pub account: AccountId,
    pub message: MessageId,
    pub complete: bool,
    pub versions: Vec<ReviewVersion>,
    #[debug(skip)]
    pub eligible: Vec<String>,
    pub sources: Vec<ReviewMail>,
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewEdit {
    /// The next version starts with no decisions or supporting mail.
    Start {
        #[debug(skip)]
        name: String,
        #[debug(skip)]
        people: Vec<String>,
    },
    /// Only the current version can be edited. Older versions are read-only.
    Record {
        #[debug(skip)]
        address: String,
        decision: ReviewDecision,
        source: MessageId,
    },
}
