//! Label-scoped listings and account-wide Gmail history checkpoints.

use std::collections::{BTreeMap, HashSet, VecDeque};

use fluxmail_engine::{BackfillPage, Delta, RemoteError, RemoteItem, parse};
use fluxmail_proto::{MessageId, SearchCriteria};
use serde::{Deserialize, Serialize};

use crate::{
    folders::ALL,
    http::{Http, protocol, segment},
    message,
    write::{KEYWORD_LABELS, UNREAD},
};

const PAGE_MAX: u32 = 500;
const CHECKPOINT: &str = "gmail:1:";

#[derive(Deserialize, Serialize)]
struct MessageRef {
    id: String,
}

#[derive(Deserialize)]
struct ChangedMessage {
    message: MessageRef,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    #[serde(default)]
    messages: Vec<MessageRef>,
    #[serde(default)]
    messages_added: Vec<ChangedMessage>,
    #[serde(default)]
    messages_deleted: Vec<ChangedMessage>,
    #[serde(default)]
    labels_added: Vec<ChangedMessage>,
    #[serde(default)]
    labels_removed: Vec<ChangedMessage>,
}

impl History {
    fn record(self, affected: &mut BTreeMap<String, bool>) {
        for entry in self.messages_deleted {
            affected.insert(entry.message.id, true);
        }
        let changed = self
            .messages_added
            .into_iter()
            .chain(self.labels_added)
            .chain(self.labels_removed)
            .map(|entry| entry.message)
            .chain(self.messages);
        for entry in changed {
            affected.entry(entry.id).or_insert(false);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryPage {
    #[serde(default)]
    history: Vec<History>,
    history_id: String,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagePage {
    #[serde(default)]
    messages: Vec<MessageRef>,
    next_page_token: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    history_id: String,
    history_page: Option<String>,
    older: Option<ListCursor>,
}

impl Checkpoint {
    fn decode(state: &str) -> Result<Option<Self>, RemoteError> {
        state
            .strip_prefix(CHECKPOINT)
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| protocol(format!("invalid Gmail checkpoint: {error}")))
    }

    fn encode(&self) -> Result<String, RemoteError> {
        let encoded = serde_json::to_string(self)
            .map_err(|error| protocol(format!("cannot encode Gmail checkpoint: {error}")))?;
        Ok(format!("{CHECKPOINT}{encoded}"))
    }
}

#[derive(Deserialize, Serialize)]
struct ListCursor {
    page_size: u32,
    next_page_token: Option<String>,
    // A backfill request can stop partway through a Gmail page. Stash the
    // remaining IDs so a later request won't replay that page or its prefix.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pending: VecDeque<MessageRef>,
}

pub(crate) fn checkpoint_has_older(state: &str) -> bool {
    #[derive(Deserialize)]
    struct Availability {
        older: Option<serde::de::IgnoredAny>,
    }

    state
        .strip_prefix(CHECKPOINT)
        .and_then(|encoded| serde_json::from_str::<Availability>(encoded).ok())
        .is_some_and(|checkpoint| checkpoint.older.is_some())
}

pub(crate) fn changes(
    http: &Http,
    folder: &str,
    state: Option<&str>,
    limit: u32,
) -> Result<Delta, RemoteError> {
    let Some(state) = state else {
        return snapshot(http, folder, limit, false);
    };
    let Some(mut checkpoint) = Checkpoint::decode(state)? else {
        return snapshot(http, folder, limit, true);
    };
    let mut path = format!(
        "/history?startHistoryId={}&maxResults={}",
        segment(&checkpoint.history_id),
        limit.clamp(1, PAGE_MAX),
    );
    if let Some(token) = &checkpoint.history_page {
        path.push_str("&pageToken=");
        path.push_str(&segment(token));
    }
    // Gmail's label filter can omit a message after it leaves the label.
    // Read unfiltered history and resolve surviving IDs to current membership.
    let Some(page) = http.get_optional::<HistoryPage>(&path)? else {
        return snapshot(http, folder, limit, true);
    };
    let more = page.next_page_token.is_some();
    // Keep the starting history ID while paginating. The response's current
    // history ID is safe to checkpoint only on the last page.
    checkpoint.history_page = page.next_page_token;
    if !more {
        checkpoint.history_id = page.history_id;
    }
    let mut affected = BTreeMap::new();
    for record in page.history {
        record.record(&mut affected);
    }
    let mut upserted = Vec::new();
    let mut removed = Vec::new();
    let ids: Vec<_> = affected
        .iter()
        .filter_map(|(id, deleted)| (!deleted).then_some(id.as_str()))
        .collect();
    let mut messages = VecDeque::new();
    for chunk in ids.chunks(crate::batch::LIMIT) {
        messages.extend(message::get_many(http, chunk)?);
    }
    for (id, deleted) in affected {
        if !deleted
            && let Some(Some(item)) = messages.pop_front()
            && item.belongs_to(folder)
        {
            upserted.push(item.into_item()?);
        } else {
            removed.push(id);
        }
    }
    Ok(Delta {
        upserted,
        removed,
        state: checkpoint.encode()?,
        more,
        reset: false,
    })
}

fn snapshot(http: &Http, folder: &str, limit: u32, reset: bool) -> Result<Delta, RemoteError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Profile {
        history_id: String,
    }
    // Capture a watermark before listing. A message that arrives during the
    // list or metadata reads must still be visible to the next history read.
    let profile: Profile = http.get("/profile?fields=historyId")?;
    let (upserted, older) = Listing::new(Some(folder)).collect(http, limit, None, |_| Ok(true))?;
    let checkpoint = Checkpoint {
        history_id: profile.history_id,
        history_page: None,
        older,
    };
    Ok(Delta {
        upserted,
        removed: Vec::new(),
        state: checkpoint.encode()?,
        more: false,
        reset,
    })
}

pub(crate) fn older(
    http: &Http,
    folder: &str,
    state: &str,
    count: u32,
) -> Result<BackfillPage, RemoteError> {
    let mut checkpoint =
        Checkpoint::decode(state)?.ok_or_else(|| protocol("Gmail backfill needs a checkpoint"))?;
    let items = if let Some(cursor) = checkpoint.older.take() {
        let (items, next) =
            Listing::new(Some(folder)).collect(http, count, Some(cursor), |_| Ok(true))?;
        checkpoint.older = next;
        items
    } else {
        Vec::new()
    };
    Ok(BackfillPage {
        items,
        state: Some(checkpoint.encode()?),
    })
}

pub(crate) fn search(
    http: &Http,
    folder: Option<&str>,
    criteria: &SearchCriteria,
    limit: u32,
) -> Result<Vec<RemoteItem>, RemoteError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut listing = Listing::new(folder);
    let keyword = match &criteria.keyword {
        Some(wanted) => {
            let Some(label) = KEYWORD_LABELS
                .iter()
                .copied()
                .find(|label| label.eq_ignore_ascii_case(wanted))
            else {
                return Ok(Vec::new());
            };
            listing = listing.label(label);
            Some(label)
        }
        None => None,
    };
    let body = needle(criteria.body.as_deref());
    let query = search_query(criteria);
    let (items, _) = listing.query(&query).collect(http, limit, None, |item| {
        // Recheck criteria whose values can change between list and get.
        // Dates and files use the values FluxMail presents in the summary.
        if !criteria
            .unread
            .is_none_or(|unread| item.flags.seen != unread)
            || !criteria
                .flagged
                .is_none_or(|flagged| item.flags.flagged == flagged)
            || !criteria
                .has_attachments
                .is_none_or(|has| item.has_attachments == has)
            || !criteria.since.is_none_or(|since| item.date >= since)
            || !criteria.before.is_none_or(|before| item.date < before)
            || !keyword.is_none_or(|keyword| item.keywords.iter().any(|label| label == keyword))
        {
            return Ok(false);
        }
        let Some(needle) = &body else {
            return Ok(true);
        };
        // Gmail's unqualified terms also search headers and attachments.
        // Check the decoded body for a criterion explicitly scoped to it.
        let Some(raw) = message::fetch_raw(http, &item.id)? else {
            return Ok(false);
        };
        Ok(parse::body(MessageId::new(0), &raw)
            .text
            .is_some_and(|text| text.to_lowercase().contains(needle.as_str())))
    })?;
    Ok(items)
}

/// The ids of the unread messages of label `folder` that arrived before
/// `before` (Unix seconds), listed without fetching any of them.
pub(crate) fn unread_ids(
    http: &Http,
    folder: &str,
    before: i64,
) -> Result<Vec<String>, RemoteError> {
    Listing::new(Some(folder))
        .label(UNREAD)
        .query(&format!("before:{before}"))
        .ids(http)
}

fn needle(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty()).then(|| value.to_lowercase())
}

fn search_query(criteria: &SearchCriteria) -> String {
    let mut terms = Vec::new();
    for (operator, term) in [
        ("", criteria.text.as_deref()),
        ("from:", criteria.from.as_deref()),
        ("subject:", criteria.subject.as_deref()),
        ("", criteria.body.as_deref()),
    ] {
        if let Some(phrase) = term.and_then(phrase) {
            terms.push(format!("{operator}{phrase}"));
        }
    }
    if let Some(phrase) = criteria.to.as_deref().and_then(phrase) {
        terms.push(format!("{{to:{phrase} cc:{phrase} bcc:{phrase}}}"));
    }
    if let Some(wanted) = criteria.unread {
        terms.push(if wanted { "is:unread" } else { "is:read" }.to_owned());
    }
    if let Some(wanted) = criteria.flagged {
        terms.push(if wanted { "is:starred" } else { "-is:starred" }.to_owned());
    }
    if let Some(since) = criteria.since.filter(|since| *since > 1) {
        // Widen the inclusive lower bound to cover its entire second.
        terms.push(format!("after:{}", since - 1));
    }
    if let Some(before) = criteria.before.filter(|before| *before > 0) {
        terms.push(format!("before:{before}"));
    }
    terms.join(" ")
}

fn phrase(value: &str) -> Option<String> {
    // Leave Gmail operators outside quotes. User input may include quotes or
    // backslashes, so remove those delimiters before constructing the phrase.
    let cleaned = value.replace(['"', '\\'], " ");
    let words: Vec<_> = cleaned.split_whitespace().collect();
    (!words.is_empty()).then(|| format!("\"{}\"", words.join(" ")))
}

struct Listing<'a> {
    folder: Option<&'a str>,
    path: String,
}

impl<'a> Listing<'a> {
    fn new(folder: Option<&'a str>) -> Self {
        let mut listing = Self {
            folder,
            path: String::from("/messages?includeSpamTrash="),
        };
        // All Mail has no label ID. Spam and Trash hide messages from the
        // normal label views, even when Gmail retains their original labels.
        listing
            .path
            .push_str(if message::includes_spam_trash(folder) {
                "true"
            } else {
                "false"
            });
        if let Some(label) = folder.filter(|label| *label != ALL) {
            listing = listing.label(label);
        }
        listing
    }

    fn label(mut self, id: &str) -> Self {
        self.path.push_str("&labelIds=");
        self.path.push_str(&segment(id));
        self
    }

    fn query(mut self, query: &str) -> Self {
        if !query.is_empty() {
            self.path.push_str("&q=");
            self.path.push_str(&segment(query));
        }
        self
    }

    /// Every id the listing names, page after page; no message is fetched.
    fn ids(mut self, http: &Http) -> Result<Vec<String>, RemoteError> {
        self.path.push_str(&format!("&maxResults={PAGE_MAX}"));
        let mut ids = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let path = match &token {
                Some(token) => format!("{}&pageToken={}", self.path, segment(token)),
                None => self.path.clone(),
            };
            let page: MessagePage = http.get(&path)?;
            ids.extend(page.messages.into_iter().map(|entry| entry.id));
            match page.next_page_token {
                Some(next) => token = Some(next),
                None => return Ok(ids),
            }
        }
    }

    fn collect(
        mut self,
        http: &Http,
        limit: u32,
        cursor: Option<ListCursor>,
        keep: impl Fn(&RemoteItem) -> Result<bool, RemoteError>,
    ) -> Result<(Vec<RemoteItem>, Option<ListCursor>), RemoteError> {
        let mut items = Vec::new();
        if limit == 0 {
            return Ok((items, cursor));
        }
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let page_size = cursor
            .as_ref()
            .map_or(limit.min(PAGE_MAX), |cursor| cursor.page_size);
        self.path.push_str(&format!("&maxResults={page_size}"));
        let mut seen = HashSet::new();
        let mut cursor = if let Some(cursor) = cursor {
            cursor
        } else {
            let page: MessagePage = http.get(&self.path)?;
            ListCursor {
                page_size,
                next_page_token: page.next_page_token,
                pending: page.messages.into(),
            }
        };
        while items.len() < wanted {
            if cursor.pending.is_empty() {
                let Some(token) = cursor.next_page_token.take() else {
                    break;
                };
                let page: MessagePage =
                    http.get(&format!("{}&pageToken={}", self.path, segment(&token)))?;
                cursor.pending = page.messages.into();
                cursor.next_page_token = page.next_page_token;
                continue;
            }
            let count = (wanted - items.len())
                .min(crate::batch::LIMIT)
                .min(cursor.pending.len());
            let mut ids = Vec::with_capacity(count);
            for entry in cursor.pending.drain(..count) {
                if seen.insert(entry.id.clone()) {
                    ids.push(entry.id);
                }
            }
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            for message in message::get_many(http, &ids)?.into_iter().flatten() {
                if self.folder.is_none_or(|folder| message.belongs_to(folder)) {
                    let item = message.into_item()?;
                    if keep(&item)? {
                        items.push(item);
                    }
                }
            }
        }
        let more = cursor.next_page_token.is_some() || !cursor.pending.is_empty();
        Ok((items, more.then_some(cursor)))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::tests::{batch_wire, json_wire, serve_wire};

    fn serve(steps: Vec<(&str, &str, u16, Value)>) -> (Http, std::thread::JoinHandle<()>) {
        let mut steps = steps.into_iter().peekable();
        let mut wire = Vec::new();
        while let Some((method, path, status, reply)) = steps.next() {
            let full = |method: &str, path: &str| method == "GET" && path.ends_with("?format=full");
            if full(method, path)
                && steps
                    .peek()
                    .is_some_and(|(method, path, _, _)| full(method, path))
            {
                let mut parts = vec![(path, status, reply)];
                while let Some((_, path, status, reply)) =
                    steps.next_if(|(method, path, _, _)| full(method, path))
                {
                    parts.push((path, status, reply));
                }
                wire.push(batch_wire("GET", &parts));
            } else {
                wire.push(json_wire(method, path, status, reply));
            }
        }
        serve_wire(wire)
    }

    fn metadata(id: &str, labels: &[&str]) -> Value {
        json!({"id":id, "labelIds":labels, "internalDate":"1700000000000"})
    }

    fn state_for(history_id: &str) -> String {
        Checkpoint {
            history_id: history_id.to_owned(),
            history_page: None,
            older: None,
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn all_mail_seeds_from_a_pre_list_watermark_and_keeps_archived_mail() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"10"}),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&maxResults=2",
                200,
                json!({
                    "messages":[{"id":"archived"},{"id":"race"}], "nextPageToken":"tail"
                }),
            ),
            (
                "GET",
                "/messages/archived?format=full",
                200,
                metadata("archived", &[]),
            ),
            (
                "GET",
                "/messages/race?format=full",
                200,
                metadata("race", &["TRASH"]),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&maxResults=2&pageToken=tail",
                200,
                json!({
                    "messages":[{"id":"older"}]
                }),
            ),
            (
                "GET",
                "/messages/older?format=full",
                200,
                metadata("older", &["INBOX"]),
            ),
            (
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                json!({
                    "historyId":"13", "history":[{"labelsRemoved":[{
                        "message":{"id":"older"}, "labelIds":["INBOX"]
                    }]}]
                }),
            ),
            (
                "GET",
                "/messages/older?format=full",
                200,
                metadata("older", &[]),
            ),
        ]);
        let initial = changes(&http, ALL, None, 2).unwrap();
        assert!(!checkpoint_has_older(&initial.state));
        assert_eq!(
            initial
                .upserted
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["archived", "older"]
        );
        let delta = changes(&http, ALL, Some(&initial.state), 2).unwrap();
        assert!(!delta.more);
        assert!(delta.removed.is_empty());
        let item = delta.upserted.first().unwrap();
        assert_eq!(item.id, "older");
        assert_eq!(item.folders, [ALL]);
        server.join().unwrap();
    }

    #[test]
    fn paginated_history_covers_current_membership_and_permanent_deletes() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=10&maxResults=5",
                200,
                json!({
                    "historyId":"90", "nextPageToken":"next/+", "history":[{
                        "messages":[{"id":"archived"}],
                        "labelsRemoved":[{"message":{"id":"archived"},"labelIds":["Label_42"]}],
                        "messagesDeleted":[{"message":{"id":"gone"}}],
                        "labelsAdded":[{"message":{"id":"trashed"},"labelIds":["TRASH"]}]
                    }]
                }),
            ),
            (
                "GET",
                "/messages/archived?format=full",
                200,
                metadata("archived", &[]),
            ),
            (
                "GET",
                "/messages/trashed?format=full",
                200,
                metadata("trashed", &["Label_42", "TRASH"]),
            ),
            (
                "GET",
                "/history?startHistoryId=10&maxResults=5&pageToken=next%2F%2B",
                200,
                json!({
                    "historyId":"100", "history":[{
                        "labelsAdded":[{"message":{"id":"new"},"labelIds":["Label_42"]}],
                        "messagesAdded":[{"message":{"id":"vanished"}}]
                    }]
                }),
            ),
            (
                "GET",
                "/messages/new?format=full",
                200,
                metadata("new", &["Label_42", "UNREAD"]),
            ),
            ("GET", "/messages/vanished?format=full", 404, json!({})),
        ]);
        let page = changes(&http, "Label_42", Some(&state_for("10")), 5).unwrap();
        assert!(page.more);
        assert_eq!(page.removed, ["archived", "gone", "trashed"]);
        let last = changes(&http, "Label_42", Some(&page.state), 5).unwrap();
        assert!(!last.more);
        assert_eq!(
            Checkpoint::decode(&last.state).unwrap().unwrap().history_id,
            "100"
        );
        assert_eq!(last.removed, ["vanished"]);
        let new = last.upserted.first().unwrap();
        assert_eq!(new.id, "new");
        assert!(!new.flags.seen);
        assert_eq!(new.folders, ["Label_42", ALL]);
        server.join().unwrap();
    }

    #[test]
    fn expired_history_rebuilds_even_when_the_folder_is_empty() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=10&maxResults=1",
                404,
                json!({}),
            ),
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"20"}),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=true&labelIds=TRASH&maxResults=1",
                200,
                json!({}),
            ),
        ]);
        let delta = changes(&http, "TRASH", Some(&state_for("10")), 1).unwrap();
        assert!(delta.reset);
        assert!(delta.upserted.is_empty());
        assert!(!checkpoint_has_older(&delta.state));
        server.join().unwrap();
    }

    #[test]
    fn backfill_resumes_same_second_and_persists_a_partly_consumed_page() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=2";
        let next = format!("{path}&pageToken=page%2F2");
        let (http, server) = serve(vec![
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"10"}),
            ),
            (
                "GET",
                path,
                200,
                json!({
                    "messages":[{"id":"z"},{"id":"a"}],"nextPageToken":"page/2"
                }),
            ),
            (
                "GET",
                "/messages/z?format=full",
                200,
                metadata("z", &["INBOX"]),
            ),
            (
                "GET",
                "/messages/a?format=full",
                200,
                metadata("a", &["INBOX"]),
            ),
            (
                "GET",
                &next,
                200,
                json!({"messages":[{"id":"d"},{"id":"b"}]}),
            ),
            (
                "GET",
                "/messages/d?format=full",
                200,
                metadata("d", &["INBOX"]),
            ),
            (
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                json!({"historyId":"11"}),
            ),
            (
                "GET",
                "/messages/b?format=full",
                200,
                metadata("b", &["INBOX"]),
            ),
        ]);
        let first = changes(&http, "INBOX", None, 2).unwrap();
        let second = older(&http, "INBOX", &first.state, 1).unwrap();
        assert_eq!(second.items.first().unwrap().id, "d");
        let state = second.state.unwrap();
        assert!(checkpoint_has_older(&state));
        let history = changes(&http, "INBOX", Some(&state), 2).unwrap();
        let third = older(&http, "INBOX", &history.state, 1).unwrap();
        assert_eq!(third.items.first().unwrap().id, "b");
        assert!(!checkpoint_has_older(&third.state.unwrap()));
        server.join().unwrap();
    }

    #[test]
    fn expired_history_replaces_the_existing_backfill_cursor() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=1";
        let next = format!("{path}&pageToken=after-reset");
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=10&maxResults=1",
                404,
                json!({}),
            ),
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"20"}),
            ),
            (
                "GET",
                path,
                200,
                json!({
                    "messages":[{"id":"new"}],"nextPageToken":"after-reset"
                }),
            ),
            (
                "GET",
                "/messages/new?format=full",
                200,
                metadata("new", &["INBOX"]),
            ),
            ("GET", &next, 200, json!({"messages":[{"id":"older"}]})),
            (
                "GET",
                "/messages/older?format=full",
                200,
                metadata("older", &["INBOX"]),
            ),
        ]);
        let previous = Checkpoint {
            history_id: "10".to_owned(),
            history_page: None,
            older: Some(ListCursor {
                page_size: 1,
                next_page_token: Some("stale".to_owned()),
                pending: VecDeque::new(),
            }),
        }
        .encode()
        .unwrap();
        let delta = changes(&http, "INBOX", Some(&previous), 1).unwrap();
        assert!(delta.reset);
        assert_eq!(delta.upserted.first().unwrap().id, "new");
        let page = older(&http, "INBOX", &delta.state, 1).unwrap();
        assert_eq!(page.items.first().unwrap().id, "older");
        assert!(!checkpoint_has_older(&page.state.unwrap()));
        server.join().unwrap();
    }

    #[test]
    fn pre_cursor_history_state_bootstraps_the_list() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=1";
        let (http, server) = serve(vec![
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"20"}),
            ),
            (
                "GET",
                path,
                200,
                json!({
                    "messages":[{"id":"new"}],"nextPageToken":"older"
                }),
            ),
            (
                "GET",
                "/messages/new?format=full",
                200,
                metadata("new", &["INBOX"]),
            ),
        ]);
        let delta = changes(&http, "INBOX", Some("10:history-token"), 1).unwrap();
        assert!(delta.reset);
        assert_eq!(delta.upserted.first().unwrap().id, "new");
        assert!(checkpoint_has_older(&delta.state));
        server.join().unwrap();
    }

    #[test]
    fn search_paginates_after_a_result_stops_matching_the_filters() {
        let path = "/messages?includeSpamTrash=false&labelIds=Label_42&labelIds=IMPORTANT&q=subject%3A%22quarterly%22%20is%3Aunread&maxResults=1";
        let next = format!("{path}&pageToken=2");
        let (http, server) = serve(vec![
            (
                "GET",
                path,
                200,
                json!({"messages":[{"id":"read"}],"nextPageToken":"2"}),
            ),
            (
                "GET",
                "/messages/read?format=full",
                200,
                metadata("read", &["Label_42", "IMPORTANT"]),
            ),
            ("GET", &next, 200, json!({"messages":[{"id":"unread"}]})),
            (
                "GET",
                "/messages/unread?format=full",
                200,
                metadata("unread", &["Label_42", "IMPORTANT", "UNREAD"]),
            ),
        ]);
        let items = search(
            &http,
            Some("Label_42"),
            &SearchCriteria {
                subject: Some("quarterly".to_owned()),
                unread: Some(true),
                keyword: Some("important".to_owned()),
                ..SearchCriteria::default()
            },
            1,
        )
        .unwrap();
        assert_eq!(items.first().unwrap().id, "unread");
        server.join().unwrap();
    }

    #[test]
    fn unread_ids_pages_through_the_label_without_fetching_messages() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&labelIds=UNREAD&q=before%3A1700000000&maxResults=500";
        let next = format!("{path}&pageToken=2");
        let (http, server) = serve(vec![
            (
                "GET",
                path,
                200,
                json!({"messages":[{"id":"a"},{"id":"b"}],"nextPageToken":"2"}),
            ),
            ("GET", &next, 200, json!({"messages":[{"id":"c"}]})),
        ]);
        let ids = unread_ids(&http, "INBOX", 1_700_000_000).unwrap();
        server.join().unwrap();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn unread_ids_of_all_mail_names_no_folder_label() {
        let path = "/messages?includeSpamTrash=false&labelIds=UNREAD&q=before%3A5&maxResults=500";
        let (http, server) = serve(vec![("GET", path, 200, json!({}))]);
        let ids = unread_ids(&http, ALL, 5).unwrap();
        server.join().unwrap();
        assert!(ids.is_empty());
    }
}
