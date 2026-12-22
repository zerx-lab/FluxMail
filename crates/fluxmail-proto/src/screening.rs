//! Which senders reach the inbox: the person's decisions about senders, the
//! screening of strangers, and mail grouped by who sent it.

use serde::{Deserialize, Serialize};

use crate::{CorrespondenceCursor, MailboxRole, MessageId, MessageScope, MessageSummary};

/// `address` as senders are compared: without surrounding blanks, ASCII
/// letters in lower case.
pub fn sender_key(address: &str) -> String {
    address
        .trim_matches([' ', '\t', '\r', '\n'])
        .to_ascii_lowercase()
}

/// Whether a message is kept out of the inbox because of its sender.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screening {
    /// It is not: the message lists where it lies.
    #[default]
    Clear,
    /// The sender is a stranger nobody has decided about: the message waits
    /// in [`MailView::Screened`](crate::MailView::Screened).
    Held,
    /// The sender is blocked and the account has no junk folder that takes
    /// the message: it is left out of the inbox and its categories.
    Blocked,
}

/// What the person decided about a sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderDecision {
    /// Its mail reaches the inbox.
    Accept,
    /// Its mail goes to the junk folder.
    Block,
}

/// The screening of strangers and the decisions about senders. Addresses
/// are in lower case, sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderPolicies {
    /// Whether the mail of senders never seen before is held.
    #[serde(default)]
    pub screening: bool,
    #[serde(default)]
    pub accepted: Vec<String>,
    /// In force whether or not strangers are screened.
    #[serde(default)]
    pub blocked: Vec<String>,
}

/// A stranger whose mail waits for a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenedSender {
    /// In lower case.
    pub address: String,
    /// The name its newest waiting message gives; empty without one.
    pub name: String,
    /// How many of its messages wait.
    pub count: u32,
    /// The newest of them.
    pub latest: MessageSummary,
}

/// What [`Query::SenderGroups`](crate::Query::SenderGroups) groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderGrouping {
    /// The sender's address.
    Sender,
    /// What follows the last `@` of the sender's address; an address
    /// without one is a group of its own.
    Domain,
}

impl SenderGrouping {
    /// The [key](SenderGroup::key) of the group a message from `address` is
    /// in.
    pub fn key(self, address: &str) -> String {
        let sender = sender_key(address);
        match (self, sender.rsplit_once('@')) {
            (Self::Domain, Some((_, domain))) if !domain.is_empty() => domain.to_owned(),
            _ => sender,
        }
    }
}

/// Where a page of sender groups ends: the date and id of the newest
/// message of its last group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SenderGroupCursor {
    pub date: i64,
    pub message: MessageId,
}

/// The messages of a scope that one sender, or one domain, sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderGroup {
    /// The address or domain in lower case; empty for messages that name no
    /// sender.
    pub key: String,
    /// The name the newest message gives its sender, else the key. A domain
    /// is always shown by its key.
    pub name: String,
    pub total: u32,
    pub unread: u32,
    /// The highest id among its messages: what is stored after they were
    /// counted has a higher one.
    pub highest: MessageId,
    /// The group's newest message.
    pub latest: MessageSummary,
}

impl SenderGroup {
    /// The cursor that continues after this group.
    pub fn cursor(&self) -> SenderGroupCursor {
        SenderGroupCursor {
            date: self.latest.date,
            message: self.latest.id,
        }
    }
}

/// Which of the messages a scope lists [`Query::ScopePage`](crate::Query::ScopePage)
/// asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopePick {
    #[default]
    All,
    /// The pinned ones.
    Pinned,
    /// Those of one [`SenderGroup`].
    Group {
        by: SenderGrouping,
        /// The group's [key](SenderGroup::key).
        key: String,
    },
}

/// A page of the messages `scope` lists, for
/// [`Query::ScopePage`](crate::Query::ScopePage).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePageRequest {
    pub scope: MessageScope,
    #[serde(default)]
    pub pick: ScopePick,
    /// Where the previous page ended.
    #[serde(default)]
    pub after: Option<CorrespondenceCursor>,
    pub limit: u32,
    /// Whether to count every message picked, on all pages.
    #[serde(default)]
    pub counted: bool,
}

/// Newest first, by date and then id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePage {
    pub messages: Vec<MessageSummary>,
    /// Where to continue, when more follow. It stays valid when the message
    /// it was taken from is removed.
    pub next: Option<CorrespondenceCursor>,
    /// When asked for.
    #[serde(default)]
    pub counts: Option<ScopeCounts>,
}

/// How many messages a [`ScopePick`] picks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeCounts {
    pub total: u32,
    pub unread: u32,
    /// The highest id among them, if any: what is stored after they were
    /// counted has a higher one.
    #[serde(default)]
    pub highest: Option<MessageId>,
}

/// The stored messages of some senders in the folders of one role, for
/// [`Query::SenderCopies`](crate::Query::SenderCopies).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderCopies {
    /// Addresses, compared as [`sender_key`] writes them.
    pub senders: Vec<String>,
    pub role: MailboxRole,
    #[serde(default)]
    pub after: Option<CorrespondenceCursor>,
    pub limit: u32,
}

#[cfg(test)]
mod tests {
    use super::{SenderGrouping, sender_key};

    #[test]
    fn a_domain_group_is_what_follows_the_last_at_sign() {
        for (address, sender, domain) in [
            ("Ada@Example.com", "ada@example.com", "example.com"),
            ("\"a@b\"@c.example", "\"a@b\"@c.example", "c.example"),
            ("local", "local", "local"),
            ("x@", "x@", "x@"),
            ("", "", ""),
        ] {
            assert_eq!(SenderGrouping::Sender.key(address), sender);
            assert_eq!(SenderGrouping::Domain.key(address), domain);
        }
    }

    #[test]
    fn senders_compare_without_case_and_blanks() {
        assert_eq!(sender_key(" Ada@Example.COM\r\n"), "ada@example.com");
        assert_eq!(sender_key(" \t"), "");
    }
}
