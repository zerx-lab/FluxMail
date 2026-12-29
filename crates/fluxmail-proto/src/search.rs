use serde::{Deserialize, Serialize};

use crate::{AccountId, Failure, MailboxId, MailboxRole, MessageId, MessageSummary, ThreadId};

id!(
    /// A saved search, as the engine numbers it.
    SavedSearchId
);

/// Where a search looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SearchScope {
    /// Every account.
    All,
    Account(AccountId),
    Mailbox(MailboxId),
    /// The folders of this role of every account together (all inboxes).
    Role(MailboxRole),
}

/// What a search matches. Every given criterion must hold; text criteria
/// match case-insensitively anywhere in their field.
#[derive(derive_more::Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SearchCriteria {
    /// Anywhere: correspondents, subject or body.
    #[debug(skip)]
    pub text: Option<String>,
    #[debug(skip)]
    pub from: Option<String>,
    /// Any recipient: `To`, `Cc` or `Bcc`.
    #[debug(skip)]
    pub to: Option<String>,
    #[debug(skip)]
    pub subject: Option<String>,
    #[debug(skip)]
    pub body: Option<String>,
    /// Dated on or after, seconds since the Unix epoch.
    pub since: Option<i64>,
    /// Dated before, seconds since the Unix epoch.
    pub before: Option<i64>,
    pub unread: Option<bool>,
    pub flagged: Option<bool>,
    /// Matches a known attachment flag. An unknown flag matches neither value.
    pub has_attachments: Option<bool>,
    /// Whether the complete RFC 5322 original of this copy is stored
    /// locally. Neither a preview nor an indexed attachment is sufficient.
    /// Both values are evaluated on-device, even for a remote search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_original: Option<bool>,
    #[debug(skip)]
    pub keyword: Option<String>,
    /// Saved to its mailbox on or after, seconds since the Unix epoch: the
    /// time the server filed the message (IMAP `SAVEDATE`, RFC 8514), which
    /// differs from [`since`](Self::since) for a message moved or copied
    /// long after it was written. A message whose server tells no save date
    /// counts by the time it reached its mailbox, else by its date.
    #[serde(default)]
    pub saved_since: Option<i64>,
    /// Saved to its mailbox before, seconds since the Unix epoch; see
    /// [`saved_since`](Self::saved_since).
    #[serde(default)]
    pub saved_before: Option<i64>,
    /// Dated at least this many seconds ago. A server with WITHIN
    /// (RFC 5032) takes it as it is; otherwise it becomes a
    /// [`before`](Self::before) date (see
    /// [`resolve_relative`](Self::resolve_relative)).
    #[serde(default)]
    pub older_than: Option<u32>,
    /// Dated within this many seconds, or later; see
    /// [`older_than`](Self::older_than).
    #[serde(default)]
    pub younger_than: Option<u32>,
    /// Asks a server with `SEARCH=FUZZY` (RFC 6203) to match the text
    /// criteria approximately (stemming, typos, as the server does). Other
    /// servers and the local index match as they always do.
    #[serde(default)]
    pub fuzzy: bool,
    /// Some attachment of the message has a file name that contains this.
    /// Judged on the stored messages whose body was read here (the names
    /// are indexed with the body text), so a search with it asks no server.
    #[serde(default)]
    #[debug(skip)]
    pub attachment_name: Option<String>,
    /// Some attachment of the message has a media type (`type/subtype`)
    /// that contains this: `application/pdf`, or `image/` for every image.
    /// Judged like [`attachment_name`](Self::attachment_name).
    #[serde(default)]
    #[debug(skip)]
    pub attachment_type: Option<String>,
    /// Carries the tag, as [`MailView::Tag`](crate::MailView::Tag) counts
    /// it. Judged on the stored messages, so a search with it asks no
    /// server.
    #[serde(default)]
    pub tag: Option<crate::TagId>,
}

impl SearchCriteria {
    /// Whether these criteria can only be checked against mail on this
    /// device. A search with any one of them sends no criteria to a server.
    #[must_use]
    pub fn local_only(&self) -> bool {
        self.tag.is_some()
            || self.local_original.is_some()
            || [&self.attachment_name, &self.attachment_type]
                .into_iter()
                .any(|criterion| {
                    criterion
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                })
    }

    /// These criteria with [`older_than`](Self::older_than) and
    /// [`younger_than`](Self::younger_than) turned into the dates they mean
    /// at `now` (seconds since the Unix epoch): the narrower of the date
    /// given and the one computed stays.
    #[must_use]
    pub fn resolve_relative(&self, now: i64) -> Self {
        let mut resolved = self.clone();
        if let Some(older) = resolved.older_than.take() {
            let limit = now.saturating_sub(i64::from(older));
            resolved.before = Some(resolved.before.map_or(limit, |before| before.min(limit)));
        }
        if let Some(younger) = resolved.younger_than.take() {
            let limit = now.saturating_sub(i64::from(younger));
            resolved.since = Some(resolved.since.map_or(limit, |since| since.max(limit)));
        }
        resolved
    }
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
    /// Continues after the last match of an earlier page: the
    /// [`SearchResult::next`] of that page, with the same scope and
    /// criteria. Pages follow each other without repeating or skipping a
    /// message, even among messages of one date.
    #[serde(default)]
    pub cursor: Option<SearchCursor>,
}

/// Where a page of search results ends. Opaque: clients only hand back what
/// [`SearchResult::next`] gave them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SearchCursor(String);

impl SearchCursor {
    /// The cursor that continues right after `message` in the order of
    /// search results (newest first, the greater id first among equal
    /// dates).
    #[must_use]
    pub fn after(message: &MessageSummary) -> Self {
        Self(format!("{}.{}", message.date, message.id.get()))
    }

    /// The date and id of the message the cursor follows; `None` for text
    /// that is no cursor.
    #[must_use]
    pub fn position(&self) -> Option<(i64, MessageId)> {
        let (date, id) = self.0.split_once('.')?;
        Some((date.parse().ok()?, MessageId::new(id.parse().ok()?)))
    }
}

/// What asking the servers of a [`Search`] came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RemoteSearch {
    /// No server was asked. The request was local, the criteria are
    /// [`SearchCriteria::local_only`], or the scope has no searchable
    /// server folder.
    NotRequested,
    /// Every server asked answered; the messages include what they found.
    Complete,
    /// A server could not answer (offline, slow, refusing): the messages
    /// hold what is stored here and what the other servers found. The
    /// failure is the first one; the search can be repeated once it clears.
    Failed(Failure),
}

/// Where a search text hit a message: an excerpt of its subject or body.
///
/// The text is HTML-ready: every `&`, `<` and `>` of the original is escaped
/// as `&amp;`, `&lt;` and `&gt;`, and each run that matched is wrapped in
/// `<mark>` and `</mark>`. A client may render it as markup or strip the tags
/// and decode the three entities for plain text. The same form comes from a
/// JMAP server (`SearchSnippet/get`, RFC 8621 §5) and from the local index.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSnippet {
    pub message: MessageId,
    #[debug(skip)]
    pub text: String,
}

/// The answer to [`Query::Search`](crate::Query::Search).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// The matches, newest first, at most [`Search::limit`].
    pub messages: Vec<MessageSummary>,
    pub remote: RemoteSearch,
    /// Where the next page of the same search starts: put it in
    /// [`Search::cursor`]. `None` when there are no more matches.
    #[serde(default)]
    pub next: Option<SearchCursor>,
    /// An excerpt for each match that has one: only messages hit by a text
    /// criterion ([`SearchCriteria::text`], `body`, `subject`, `from`, `to`)
    /// that the index or the server could mark. A server's excerpt is
    /// preferred over the local one.
    #[serde(default)]
    pub snippets: Vec<SearchSnippet>,
}

/// Which stored address fields to match for a person's correspondence.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrespondenceDirection {
    /// A sender or any To/Cc recipient.
    #[default]
    All,
    /// The From address.
    From,
    /// Any To/Cc recipient.
    To,
}

/// Position immediately after a message, valid even if the message is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrespondenceCursor {
    pub date: i64,
    pub id: MessageId,
}

/// One page of local correspondence, newest first (descending date and id).
/// Each server message is listed once: of its copies in the mailboxes of
/// its account (Gmail labels, one EMAILID in several folders), the list
/// shows one outside All Mail when there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correspondence {
    /// Complete mailbox addresses, compared without regard to ASCII case.
    pub addresses: Vec<String>,
    #[serde(default)]
    pub direction: CorrespondenceDirection,
    /// Restrict results to the account of the open message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountId>,
    /// Skip messages already shown in the reader's conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_thread: Option<ThreadId>,
    #[serde(default)]
    pub after: Option<CorrespondenceCursor>,
    pub limit: u32,
}

/// How much local mail one person exchanged, for
/// [`Query::CorrespondenceStats`](crate::Query::CorrespondenceStats).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrespondenceStats {
    /// The messages a [`Correspondence`] request for the person's addresses
    /// in [`CorrespondenceDirection::All`], without scope, would list.
    pub messages: u32,
    /// The date of the newest of them, seconds since the Unix epoch, UTC.
    pub last: Option<i64>,
}

/// Matching messages and the cursor to use if more matches follow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrespondencePage {
    pub messages: Vec<MessageSummary>,
    pub next: Option<CorrespondenceCursor>,
}

/// A search kept under a name, which a client lists as a smart folder: the
/// engine stores it and runs it with [`Query::Search`](crate::Query::Search)
/// like any other. The cursor of a stored search is always empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub id: SavedSearchId,
    /// Unique regardless of case.
    pub name: String,
    pub search: Search,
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

/// A message of a conversation and where it sits in the tree of replies
/// ([`Query::Thread`](crate::Query::Thread)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadNode {
    pub message: MessageSummary,
    /// The stored message it answers (the nearest one, when what it names
    /// was never stored); `None` for the first message of a branch.
    pub parent: Option<MessageId>,
    /// How many stored messages lie between it and the top of its branch:
    /// 0 for a first message.
    pub depth: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_eligibility_uses_the_same_nonempty_attachment_filters_as_search() {
        let mut criteria = SearchCriteria {
            body: Some("invoice".into()),
            has_attachments: Some(true),
            attachment_name: Some("  ".into()),
            attachment_type: Some(String::new()),
            ..Default::default()
        };
        assert!(!criteria.local_only());
        criteria.attachment_type = Some(" application/pdf ".into());
        assert!(criteria.local_only());
        criteria.attachment_type = None;
        criteria.attachment_name = Some("receipt".into());
        assert!(criteria.local_only());
        criteria.attachment_name = None;
        criteria.local_original = Some(false);
        assert!(criteria.local_only());
    }

    #[test]
    fn relative_ages_become_the_dates_they_mean_and_keep_the_narrower_bound() {
        let criteria = SearchCriteria {
            older_than: Some(3_600),
            younger_than: Some(86_400),
            since: Some(1_000_000 - 7_200),
            before: Some(1_000_000 - 100),
            ..SearchCriteria::default()
        };
        let resolved = criteria.resolve_relative(1_000_000);
        assert_eq!(resolved.older_than, None);
        assert_eq!(resolved.younger_than, None);
        // `since` keeps the later of its own and `now - younger`, `before`
        // the earlier of its own and `now - older`.
        assert_eq!(resolved.since, Some(1_000_000 - 7_200));
        assert_eq!(resolved.before, Some(1_000_000 - 3_600));

        let only_ages = SearchCriteria {
            younger_than: Some(60),
            ..SearchCriteria::default()
        };
        assert_eq!(
            only_ages.resolve_relative(1_000_000),
            SearchCriteria {
                since: Some(1_000_000 - 60),
                ..SearchCriteria::default()
            }
        );
    }

    #[test]
    fn criteria_without_ages_resolve_to_themselves() {
        let criteria = SearchCriteria {
            text: Some("invoice".to_owned()),
            saved_since: Some(5),
            fuzzy: true,
            ..SearchCriteria::default()
        };
        assert_eq!(criteria.resolve_relative(1_000_000), criteria);
    }

    #[test]
    fn criteria_written_before_the_newer_fields_still_read() {
        let old = r#"{"text":"a","from":null,"to":null,"subject":null,"body":null,
            "since":null,"before":null,"unread":null,"flagged":null,
            "has_attachments":null,"keyword":null}"#;
        let criteria: SearchCriteria = serde_json::from_str(old).unwrap();
        assert_eq!(
            criteria,
            SearchCriteria {
                text: Some("a".to_owned()),
                ..SearchCriteria::default()
            }
        );
    }

    #[test]
    fn a_cursor_names_the_date_and_id_it_follows_and_nothing_else_parses() {
        let cursor: SearchCursor = serde_json::from_str("\"-17.42\"").unwrap();
        assert_eq!(cursor.position(), Some((-17, MessageId::new(42))));
        for bad in ["", "17", "a.b", "17.", ".5", "17.x"] {
            let junk: SearchCursor = serde_json::from_str(&format!("{bad:?}")).unwrap();
            assert_eq!(junk.position(), None, "{bad:?}");
        }
    }

    #[test]
    fn searches_written_before_cursors_and_attachment_criteria_still_read() {
        let old = r#"{"scope":{"type":"all"},"criteria":{"text":"a","from":null,"to":null,
            "subject":null,"body":null,"since":null,"before":null,"unread":null,
            "flagged":null,"has_attachments":null,"keyword":null},"remote":false,"limit":5}"#;
        let search: Search = serde_json::from_str(old).unwrap();
        assert_eq!(search.cursor, None);
        assert_eq!(search.criteria.attachment_name, None);
        assert_eq!(search.criteria.attachment_type, None);
        assert_eq!(search.criteria.local_original, None);
    }
}
