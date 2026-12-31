use serde::{Deserialize, Serialize};

use crate::{AccountId, MessageId};

/// A reminder to follow up on a sent message that nobody answers
/// ([`Command::SetReplyReminder`](crate::Command::SetReplyReminder)).
///
/// The reminder lives on this device. While it waits, the message's
/// [`follow_up`](crate::MessageSummary::follow_up) carries its due time. When
/// the time comes and no other sender has written in the message's
/// conversation since, the message is flagged and
/// [`Event::FollowUpNeeded`](crate::Event::FollowUpNeeded) says so; a reply
/// before or after that ends the reminder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyReminder {
    pub message: MessageId,
    pub account: AccountId,
    /// When to check for an answer, seconds since the Unix epoch.
    pub due: i64,
    /// The time came and nobody had answered: the message is flagged for
    /// follow-up.
    pub fired: bool,
}

/// Local evidence for a single visible addressee. A possible automated
/// response, missing headers or another branch still needs a person to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyEvidence {
    Waiting,
    Check(MessageId),
    Answered(MessageId),
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyRecipient {
    #[debug(skip)]
    pub address: String,
    pub evidence: ReplyEvidence,
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyAudience {
    pub message: MessageId,
    pub account: AccountId,
    pub reminder: Option<ReplyReminder>,
    /// Empty means the ordinary "anyone replies" mode.
    #[debug(skip)]
    pub required: Vec<String>,
    pub recipients: Vec<ReplyRecipient>,
}

impl ReplyAudience {
    pub const LIMIT: usize = 100;
}
