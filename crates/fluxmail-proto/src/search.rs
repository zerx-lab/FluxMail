use serde::{Deserialize, Serialize};

use crate::{AccountId, Failure, MailboxId, MessageSummary, ThreadId};

/// Where a search looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SearchScope {
    /// Every account.
    All,
    Account(AccountId),
    Mailbox(MailboxId),
}

/// What a search matches. Every given criterion must hold; text criteria
/// match case-insensitively anywhere in their field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SearchCriteria {
    /// Anywhere: correspondents, subject or body.
    pub text: Option<String>,
    pub from: Option<String>,
    /// Any recipient: `To`, `Cc` or `Bcc`.
    pub to: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    /// Dated on or after, seconds since the Unix epoch.
    pub since: Option<i64>,
    /// Dated before, seconds since the Unix epoch.
    pub before: Option<i64>,
    pub unread: Option<bool>,
    pub flagged: Option<bool>,
    pub has_attachments: Option<bool>,
    pub keyword: Option<String>,
}

/// A search request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Search {
    pub scope: SearchScope,
    pub criteria: SearchCriteria,
    /// Ask the servers too, finding messages never downloaded here. Their
    /// summaries are stored, so they arrive as
    /// [`Event::MessagesUpserted`](crate::Event::MessagesUpserted) as well.
    pub remote: bool,
    /// At most this many results, newest first.
    pub limit: u32,
}

/// What asking the servers of a [`Search`] came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RemoteSearch {
    /// The search did not ask the servers ([`Search::remote`] is `false`).
    NotRequested,
    /// Every server asked answered; the messages include what they found.
    Complete,
    /// A server could not answer (offline, slow, refusing): the messages
    /// hold what is stored here and what the other servers found. The
    /// failure is the first one; the search can be repeated once it clears.
    Failed(Failure),
}

/// The answer to [`Query::Search`](crate::Query::Search).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// The matches, newest first, at most [`Search::limit`].
    pub messages: Vec<MessageSummary>,
    pub remote: RemoteSearch,
}

/// A conversation as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: ThreadId,
    /// Its newest message within the listed scope.
    pub latest: MessageSummary,
    /// Its messages within the listed scope.
    pub count: u32,
    pub unread: u32,
    pub flagged: bool,
}
