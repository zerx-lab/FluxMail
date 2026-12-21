//! Label-scoped listings and account-wide Gmail history checkpoints.

use std::collections::{BTreeMap, HashSet, VecDeque};

use fluxmail_engine::{BackfillPage, Delta, RemoteError, RemoteErrorKind, RemoteItem, parse};
use fluxmail_proto::{MessageId, SearchCriteria};
use serde::{Deserialize, Serialize};

use crate::{
    folders::ALL,
    http::{Http, protocol, segment},
    message,
    sync_cache::SyncCache,
    write::{KEYWORD_LABELS, UNREAD},
};

const PAGE_MAX: u32 = 500;
const FIRST_PAGE: u32 = 25;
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
pub(crate) struct HistoryPage {
    #[serde(default)]
    history: Vec<History>,
    pub(crate) history_id: String,
    #[serde(default, deserialize_with = "page_token")]
    pub(crate) next_page_token: Option<String>,
}

impl HistoryPage {
    pub(crate) fn affected(self) -> BTreeMap<String, bool> {
        let mut affected = BTreeMap::new();
        for record in self.history {
            record.record(&mut affected);
        }
        affected
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagePage {
    #[serde(default)]
    messages: Vec<MessageRef>,
    #[serde(default, deserialize_with = "page_token")]
    next_page_token: Option<String>,
}

// An empty nextPageToken, like an omitted one, marks the end (AIP-158).
fn page_token<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(input)?.filter(|token| !token.is_empty()))
}

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    history_id: String,
    history_page: Option<String>,
    older: Option<ListCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry: Option<RetryPage>,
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

#[derive(Deserialize, Serialize)]
struct RetryPage {
    watermark: String,
    history: bool,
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
    cache: &mut SyncCache,
    folder: &str,
    state: Option<&str>,
    limit: u32,
) -> Result<Delta, RemoteError> {
    let Some(state) = state else {
        return snapshot(http, cache, folder, limit, false);
    };
    let Some(mut checkpoint) = Checkpoint::decode(state)? else {
        return snapshot(http, cache, folder, limit, true);
    };
    if let Some(retry) = checkpoint.retry.take() {
        return apply_page(http, cache, folder, checkpoint, retry, Vec::new(), false);
    }
    // The label filter can omit messages that left the label. Follow the
    // account's unfiltered history, then resolve current membership.
    let Some(page) = cache.history(
        http,
        &checkpoint.history_id,
        checkpoint.history_page.as_deref(),
        limit.clamp(1, PAGE_MAX),
    )?
    else {
        return snapshot(http, cache, folder, limit, true);
    };
    if page.next_page_token.is_some() && page.next_page_token == checkpoint.history_page {
        return Err(protocol("Gmail history repeated its page token"));
    }
    // The response's current history ID is safe to use only after the last
    // page. RetryPage retains any IDs we could not resolve on the way there.
    checkpoint.history_page.clone_from(&page.next_page_token);
    if checkpoint.history_page.is_none() {
        checkpoint.history_id.clone_from(&page.history_id);
    }
    let mut removed = Vec::new();
    let mut pending = VecDeque::new();
    for (id, deleted) in &page.affected {
        if *deleted {
            removed.push(id.clone());
        } else {
            pending.push_back(MessageRef { id: id.clone() });
        }
    }
    let retry = RetryPage {
        watermark: page.history_id.clone(),
        history: true,
        pending,
    };
    apply_page(http, cache, folder, checkpoint, retry, removed, false)
}

fn apply_page(
    http: &Http,
    cache: &mut SyncCache,
    folder: &str,
    mut checkpoint: Checkpoint,
    mut retry: RetryPage,
    mut removed: Vec<String>,
    reset: bool,
) -> Result<Delta, RemoteError> {
    let mut upserted = Vec::new();
    let total = retry.pending.len();
    let history = retry.history;
    while !retry.pending.is_empty() {
        let error = load(
            http,
            cache,
            Some(&retry.watermark),
            &mut retry.pending,
            http.batch_limit(),
            |id, item| {
                if let Some(item) = item.filter(|item| belongs_to(item, folder)) {
                    upserted.push(item);
                } else if history {
                    removed.push(id.to_owned());
                }
                Ok(())
            },
        );
        if let Some(error) = error {
            if retry.pending.len() == total && removed.is_empty() {
                return Err(error);
            }
            cache.defer_sync_error(error);
            break;
        }
    }
    removed.sort_unstable();
    checkpoint.retry = (!retry.pending.is_empty()).then_some(retry);
    Ok(Delta {
        upserted,
        removed,
        more: checkpoint.history_page.is_some() || checkpoint.retry.is_some(),
        state: checkpoint.encode()?,
        reset,
    })
}

fn belongs_to(item: &RemoteItem, folder: &str) -> bool {
    item.folders.iter().any(|label| label == folder)
}

fn snapshot(
    http: &Http,
    cache: &mut SyncCache,
    folder: &str,
    limit: u32,
    reset: bool,
) -> Result<Delta, RemoteError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Profile {
        history_id: String,
    }
    // Capture a watermark before listing. A message that arrives during the
    // list or metadata reads must still be visible to the next history read.
    let profile: Profile = http.get("/profile?fields=historyId")?;
    cache.observe_watermark(&profile.history_id);
    let page_size = limit.clamp(1, FIRST_PAGE);
    let listing = Listing::new(Some(folder)).page_size(page_size);
    let mut cursor = listing.start(http, page_size)?;
    let wanted = usize::try_from(page_size).unwrap_or(usize::MAX);
    let pending = if cursor.pending.len() <= wanted {
        std::mem::take(&mut cursor.pending)
    } else {
        cursor.pending.drain(..wanted).collect()
    };
    let retry = RetryPage {
        watermark: profile.history_id.clone(),
        history: false,
        pending,
    };
    let checkpoint = Checkpoint {
        history_id: profile.history_id,
        history_page: None,
        older: cursor.remaining(),
        retry: None,
    };
    apply_page(http, cache, folder, checkpoint, retry, Vec::new(), reset)
}

pub(crate) fn older(
    http: &Http,
    cache: &mut SyncCache,
    folder: &str,
    state: &str,
    count: u32,
) -> Result<BackfillPage, RemoteError> {
    let mut checkpoint =
        Checkpoint::decode(state)?.ok_or_else(|| protocol("Gmail backfill needs a checkpoint"))?;
    let items = if let Some(cursor) = checkpoint.older.take() {
        let result =
            Listing::new(Some(folder)).collect(http, cache, count, Some(cursor), |_| Ok(true))?;
        checkpoint.older = result.cursor;
        if let Some(error) = result.error {
            cache.defer_sync_error(error);
        }
        result.items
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
    cache: &mut SyncCache,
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
    let listing = listing.query(&query);
    let result = listing.collect(http, cache, limit, None, |item| {
        // Recheck criteria whose values can change between list and get.
        if !criteria
            .unread
            .is_none_or(|unread| item.flags.seen != unread)
            || !criteria
                .flagged
                .is_none_or(|flagged| item.flags.flagged == flagged)
            || item
                .has_attachments
                .zip(criteria.has_attachments)
                .is_some_and(|(actual, wanted)| actual != wanted)
            || !criteria.since.is_none_or(|since| item.date >= since)
            || !criteria.before.is_none_or(|before| item.date < before)
            || !keyword.is_none_or(|keyword| item.keywords.iter().any(|label| label == keyword))
        {
            return Ok(false);
        }
        let needs_attachments =
            criteria.has_attachments.is_some() && item.has_attachments.is_none();
        if body.is_none() && !needs_attachments {
            return Ok(true);
        }
        // Gmail's unqualified terms also search headers and attachments. Use
        // the source for body-only queries and to classify actual MIME files.
        let Some(raw) = message::fetch_raw(http, &item.id)? else {
            return Ok(false);
        };
        let decoded = parse::body(MessageId::new(0), &raw);
        if item.has_attachments.is_none() {
            let has_files = parse::has_files(&decoded.attachments);
            item.has_attachments = Some(has_files);
            if criteria
                .has_attachments
                .is_some_and(|wanted| wanted != has_files)
            {
                return Ok(false);
            }
        }
        Ok(body.as_ref().is_none_or(|needle| {
            decoded
                .text
                .is_some_and(|text| text.to_lowercase().contains(needle.as_str()))
        }))
    })?;
    match result.error {
        Some(error) => Err(error),
        None => Ok(result.items),
    }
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

/// Resolve one batch in order, leaving unresolved IDs at the front.
fn load(
    http: &Http,
    cache: &mut SyncCache,
    watermark: Option<&str>,
    pending: &mut VecDeque<MessageRef>,
    limit: usize,
    mut apply: impl FnMut(&str, Option<RemoteItem>) -> Result<(), RemoteError>,
) -> Option<RemoteError> {
    let count = pending.len().min(limit);
    let results = {
        let ids: Vec<_> = pending
            .iter()
            .take(count)
            .map(|entry| entry.id.as_str())
            .collect();
        match cache.messages(http, watermark, &ids) {
            Ok(results) => results,
            Err(error) => return Some(error),
        }
    };
    let mut failures = VecDeque::new();
    let mut failure: Option<RemoteError> = None;
    let priority = |error: &RemoteError| {
        (
            error.retry_after,
            error.kind == RemoteErrorKind::RateLimited,
        )
    };
    for (entry, result) in pending.drain(..count).zip(results) {
        if let Err(error) = result.and_then(|item| apply(&entry.id, item)) {
            failures.push_back(entry);
            if failure
                .as_ref()
                .is_none_or(|current| priority(&error) > priority(current))
            {
                failure = Some(error);
            }
        }
    }
    if !failures.is_empty() {
        failures.append(pending);
        *pending = failures;
    }
    failure
}

struct Listed {
    items: Vec<RemoteItem>,
    cursor: Option<ListCursor>,
    error: Option<RemoteError>,
}

impl ListCursor {
    fn remaining(self) -> Option<Self> {
        (self.next_page_token.is_some() || !self.pending.is_empty()).then_some(self)
    }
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

    fn page_size(mut self, count: u32) -> Self {
        self.path.push_str(&format!("&maxResults={count}"));
        self
    }

    fn start(&self, http: &Http, page_size: u32) -> Result<ListCursor, RemoteError> {
        let page: MessagePage = http.get(&self.path)?;
        Ok(ListCursor {
            page_size,
            next_page_token: page.next_page_token,
            pending: page.messages.into(),
        })
    }

    fn following(
        &self,
        http: &Http,
        token: &str,
        visited: &mut HashSet<String>,
    ) -> Result<MessagePage, RemoteError> {
        let path = format!("{}&pageToken={}", self.path, segment(token));
        let page: MessagePage = http.get(&path)?;
        if let Some(next) = &page.next_page_token {
            visited.insert(token.to_owned());
            if visited.contains(next) {
                return Err(protocol("Gmail message listing repeated a page token"));
            }
        }
        Ok(page)
    }

    /// Every id the listing names, page after page; no message is fetched.
    fn ids(self, http: &Http) -> Result<Vec<String>, RemoteError> {
        let listing = self.page_size(PAGE_MAX);
        let mut page: MessagePage = http.get(&listing.path)?;
        let mut visited = HashSet::new();
        let mut ids = Vec::new();
        loop {
            ids.extend(page.messages.into_iter().map(|entry| entry.id));
            let Some(token) = page.next_page_token else {
                return Ok(ids);
            };
            page = listing.following(http, &token, &mut visited)?;
        }
    }

    fn collect(
        self,
        http: &Http,
        cache: &mut SyncCache,
        limit: u32,
        cursor: Option<ListCursor>,
        keep: impl Fn(&mut RemoteItem) -> Result<bool, RemoteError>,
    ) -> Result<Listed, RemoteError> {
        let mut items = Vec::new();
        if limit == 0 {
            return Ok(Listed {
                items,
                cursor,
                error: None,
            });
        }
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let page_size = cursor
            .as_ref()
            .map_or(limit.min(PAGE_MAX), |cursor| cursor.page_size);
        let listing = self.page_size(page_size);
        let mut cursor = match cursor {
            Some(cursor) => cursor,
            None => listing.start(http, page_size)?,
        };
        let mut seen = HashSet::new();
        let mut visited = HashSet::new();
        let mut error = None;
        while items.len() < wanted {
            if cursor.pending.is_empty() {
                let Some(token) = cursor.next_page_token.as_deref() else {
                    break;
                };
                match listing.following(http, token, &mut visited) {
                    Ok(page) => {
                        cursor.pending = page.messages.into();
                        cursor.next_page_token = page.next_page_token;
                    }
                    Err(failure) => {
                        error = Some(failure);
                        break;
                    }
                }
                continue;
            }
            error = load(
                http,
                cache,
                None,
                &mut cursor.pending,
                (wanted - items.len()).min(http.batch_limit()),
                |id, item| {
                    if let Some(mut item) = item
                        && listing
                            .folder
                            .is_none_or(|folder| belongs_to(&item, folder))
                        && !seen.contains(id)
                        && keep(&mut item)?
                    {
                        seen.insert(id.to_owned());
                        items.push(item);
                    }
                    Ok(())
                },
            );
            if error.is_some() {
                break;
            }
        }
        match error {
            Some(failure) if items.is_empty() => Err(failure),
            error => Ok(Listed {
                items,
                cursor: cursor.remaining(),
                error,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::tests::{batch_wire, json_wire, serve_wire};
    use std::collections::HashMap;

    fn serve(steps: Vec<(&str, &str, u16, Value)>) -> (Http, std::thread::JoinHandle<()>) {
        let mut steps = steps
            .into_iter()
            .map(|(method, path, status, reply)| {
                let path = path.strip_suffix("?format=metadata").map_or_else(
                    || path.to_owned(),
                    |base| format!("{base}{}", message::METADATA_QUERY),
                );
                (method, path, status, reply)
            })
            .peekable();
        let mut wire = Vec::new();
        while let Some((method, path, status, reply)) = steps.next() {
            let summary = |method: &str, path: &str| {
                method == "GET" && path.ends_with(message::METADATA_QUERY)
            };
            if summary(method, &path)
                && steps
                    .peek()
                    .is_some_and(|(method, path, _, _)| summary(method, path))
            {
                let mut parts = vec![(path, status, reply)];
                while let Some((_, path, status, reply)) =
                    steps.next_if(|(method, path, _, _)| summary(method, path))
                {
                    parts.push((path, status, reply));
                }
                let parts: Vec<_> = parts
                    .iter_mut()
                    .map(|(path, status, reply)| (path.as_str(), *status, std::mem::take(reply)))
                    .collect();
                wire.push(batch_wire("GET", &parts));
            } else {
                wire.push(json_wire(method, &path, status, reply));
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
            retry: None,
        }
        .encode()
        .unwrap()
    }

    fn summary_path(id: &str) -> String {
        format!("/messages/{id}{}", message::METADATA_QUERY)
    }

    #[test]
    fn first_page_keeps_successes_and_retries_only_unresolved_ids() {
        let retry = summary_path("retry");
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"10"}),
            ),
            json_wire(
                "GET",
                "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=25",
                200,
                json!({
                    "messages":[{"id":"good"},{"id":"gone"},{"id":"retry"}],
                    "nextPageToken":"older"
                }),
            ),
            batch_wire(
                "GET",
                &[
                    (&summary_path("good"), 200, metadata("good", &["INBOX"])),
                    (&summary_path("gone"), 404, json!({})),
                    (&retry, 503, json!({})),
                ],
            ),
            json_wire("GET", &retry, 200, metadata("retry", &["INBOX"])),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", None, 100).unwrap();
        assert_eq!(first.upserted.len(), 1);
        assert_eq!(first.upserted.first().unwrap().id, "good");
        assert!(first.more);
        assert!(checkpoint_has_older(&first.state));
        assert!(cache.take_sync_error().unwrap().message.contains("503"));
        // The persisted checkpoint works even after the session is gone.
        let resumed = changes(
            &http,
            &mut SyncCache::default(),
            "INBOX",
            Some(&first.state),
            100,
        )
        .unwrap();
        assert_eq!(resumed.upserted.first().unwrap().id, "retry");
        assert!(!resumed.more);
        assert!(checkpoint_has_older(&resumed.state));
        server.join().unwrap();
    }

    #[test]
    fn history_keeps_successful_changes_and_retries_before_the_next_page() {
        let b = summary_path("b");
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                json!({
                    "historyId":"20", "nextPageToken":"tail", "history":[{
                        "messages":[{"id":"a"},{"id":"b"}],
                        "messagesDeleted":[{"message":{"id":"gone"}}]
                    }]
                }),
            ),
            batch_wire(
                "GET",
                &[
                    (&summary_path("a"), 200, metadata("a", &["INBOX"])),
                    (&b, 200, json!({"id":"b","internalDate":"invalid"})),
                ],
            ),
            json_wire("GET", &b, 200, metadata("b", &["INBOX"])),
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2&pageToken=tail",
                200,
                json!({"historyId":"21"}),
            ),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", Some(&state_for("10")), 2).unwrap();
        assert_eq!(first.upserted.first().unwrap().id, "a");
        assert_eq!(first.removed, ["gone"]);
        assert!(
            cache
                .take_sync_error()
                .unwrap()
                .message
                .contains("invalid internal date")
        );
        let resumed = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap();
        assert_eq!(resumed.upserted.first().unwrap().id, "b");
        assert!(resumed.removed.is_empty());
        assert!(resumed.more);
        let final_page = changes(&http, &mut cache, "INBOX", Some(&resumed.state), 2).unwrap();
        assert!(!final_page.more);
        assert_eq!(
            Checkpoint::decode(&final_page.state)
                .unwrap()
                .unwrap()
                .history_id,
            "21"
        );
        server.join().unwrap();
    }

    #[test]
    fn backfill_keeps_partial_results_and_retries_before_advancing_the_cursor() {
        let a = summary_path("a");
        let state = Checkpoint {
            history_id: "10".to_owned(),
            history_page: None,
            older: Some(ListCursor {
                page_size: 2,
                next_page_token: Some("tail".to_owned()),
                pending: VecDeque::new(),
            }),
            retry: None,
        }
        .encode()
        .unwrap();
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=2&pageToken=tail",
                200,
                json!({"messages":[{"id":"a"},{"id":"b"}]}),
            ),
            batch_wire(
                "GET",
                &[
                    (&a, 503, json!({})),
                    (&summary_path("b"), 200, metadata("b", &["INBOX"])),
                ],
            ),
            json_wire("GET", &a, 200, metadata("a", &["INBOX"])),
        ]);
        let mut cache = SyncCache::default();
        let first = older(&http, &mut cache, "INBOX", &state, 2).unwrap();
        assert_eq!(first.items.first().unwrap().id, "b");
        assert!(cache.take_sync_error().unwrap().message.contains("503"));
        let cursor = first.state.unwrap();
        assert!(checkpoint_has_older(&cursor));
        let resumed = older(&http, &mut cache, "INBOX", &cursor, 2).unwrap();
        assert_eq!(resumed.items.first().unwrap().id, "a");
        assert!(!checkpoint_has_older(&resumed.state.unwrap()));
        server.join().unwrap();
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
                "/messages?includeSpamTrash=false&maxResults=25",
                200,
                json!({
                    "messages":[{"id":"archived"},{"id":"race"}], "nextPageToken":"tail"
                }),
            ),
            (
                "GET",
                "/messages/archived?format=metadata",
                200,
                metadata("archived", &[]),
            ),
            (
                "GET",
                "/messages/race?format=metadata",
                200,
                metadata("race", &["TRASH"]),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&maxResults=25&pageToken=tail",
                200,
                json!({
                    "messages":[{"id":"older"}]
                }),
            ),
            (
                "GET",
                "/messages/older?format=metadata",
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
                "/messages/older?format=metadata",
                200,
                metadata("older", &[]),
            ),
        ]);
        let mut cache = SyncCache::default();
        let initial = changes(&http, &mut cache, ALL, None, 200).unwrap();
        assert!(checkpoint_has_older(&initial.state));
        assert!(!initial.more);
        assert_eq!(
            initial
                .upserted
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["archived"]
        );
        assert_eq!(initial.upserted.first().unwrap().has_attachments, None);
        let older = older(&http, &mut cache, ALL, &initial.state, 1).unwrap();
        assert_eq!(older.items.first().unwrap().id, "older");
        let state = older.state.unwrap();
        assert!(!checkpoint_has_older(&state));
        let delta = changes(&http, &mut cache, ALL, Some(&state), 2).unwrap();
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
                "/messages/archived?format=metadata",
                200,
                metadata("archived", &[]),
            ),
            (
                "GET",
                "/messages/trashed?format=metadata",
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
                "/messages/new?format=metadata",
                200,
                metadata("new", &["Label_42", "UNREAD"]),
            ),
            ("GET", "/messages/vanished?format=metadata", 404, json!({})),
        ]);
        let mut cache = SyncCache::default();
        cache.set_user_labels(HashMap::from([(
            "Label_42".to_owned(),
            "Projects".to_owned(),
        )]));
        let page = changes(&http, &mut cache, "Label_42", Some(&state_for("10")), 5).unwrap();
        assert!(page.more);
        assert_eq!(page.removed, ["archived", "gone", "trashed"]);
        let last = changes(&http, &mut cache, "Label_42", Some(&page.state), 5).unwrap();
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
        let delta = changes(
            &http,
            &mut SyncCache::default(),
            "TRASH",
            Some(&state_for("10")),
            1,
        )
        .unwrap();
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
                "/messages/z?format=metadata",
                200,
                metadata("z", &["INBOX"]),
            ),
            (
                "GET",
                "/messages/a?format=metadata",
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
                "/messages/d?format=metadata",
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
                "/messages/b?format=metadata",
                200,
                metadata("b", &["INBOX"]),
            ),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", None, 2).unwrap();
        let second = older(&http, &mut cache, "INBOX", &first.state, 1).unwrap();
        assert_eq!(second.items.first().unwrap().id, "d");
        let state = second.state.unwrap();
        assert!(checkpoint_has_older(&state));
        let history = changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap();
        let third = older(&http, &mut cache, "INBOX", &history.state, 1).unwrap();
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
                "/messages/new?format=metadata",
                200,
                metadata("new", &["INBOX"]),
            ),
            ("GET", &next, 200, json!({"messages":[{"id":"older"}]})),
            (
                "GET",
                "/messages/older?format=metadata",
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
            retry: None,
        }
        .encode()
        .unwrap();
        let mut cache = SyncCache::default();
        let delta = changes(&http, &mut cache, "INBOX", Some(&previous), 1).unwrap();
        assert!(delta.reset);
        assert_eq!(delta.upserted.first().unwrap().id, "new");
        let page = older(&http, &mut cache, "INBOX", &delta.state, 1).unwrap();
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
                "/messages/new?format=metadata",
                200,
                metadata("new", &["INBOX"]),
            ),
        ]);
        let delta = changes(
            &http,
            &mut SyncCache::default(),
            "INBOX",
            Some("10:history-token"),
            1,
        )
        .unwrap();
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
                "/messages/read?format=metadata",
                200,
                metadata("read", &["Label_42", "IMPORTANT"]),
            ),
            ("GET", &next, 200, json!({"messages":[{"id":"unread"}]})),
            (
                "GET",
                "/messages/unread?format=metadata",
                200,
                metadata("unread", &["Label_42", "IMPORTANT", "UNREAD"]),
            ),
        ]);
        let mut cache = SyncCache::default();
        cache.set_user_labels(HashMap::from([(
            "Label_42".to_owned(),
            "Projects".to_owned(),
        )]));
        let items = search(
            &http,
            &mut cache,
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
    fn attachment_search_checks_mime_and_keeps_the_classified_result() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=1";
        let next = format!("{path}&pageToken=2");
        let inline = concat!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=x\r\n\r\n",
            "--x\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:logo\">\r\n",
            "--x\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\n",
            "Content-Disposition: inline; filename=logo.png\r\n\r\nimage\r\n--x--\r\n",
        );
        let file = concat!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n",
            "--x\r\nContent-Type: text/plain\r\n\r\nreport\r\n",
            "--x\r\nContent-Type: application/pdf\r\n",
            "Content-Disposition: attachment; filename=report.pdf\r\n\r\npdf\r\n--x--\r\n",
        );
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                path,
                200,
                json!({"messages":[{"id":"inline"}],"nextPageToken":"2"}),
            ),
            json_wire(
                "GET",
                &summary_path("inline"),
                200,
                metadata("inline", &["INBOX"]),
            ),
            json_wire(
                "GET",
                "/messages/inline?format=raw",
                200,
                json!({"raw":URL_SAFE_NO_PAD.encode(inline)}),
            ),
            json_wire("GET", &next, 200, json!({"messages":[{"id":"file"}]})),
            json_wire(
                "GET",
                &summary_path("file"),
                200,
                metadata("file", &["INBOX"]),
            ),
            json_wire(
                "GET",
                "/messages/file?format=raw",
                200,
                json!({"raw":URL_SAFE_NO_PAD.encode(file)}),
            ),
        ]);
        let items = search(
            &http,
            &mut SyncCache::default(),
            Some("INBOX"),
            &SearchCriteria {
                has_attachments: Some(true),
                ..SearchCriteria::default()
            },
            1,
        )
        .unwrap();
        let found = items.first().unwrap();
        assert_eq!(found.id, "file");
        assert_eq!(found.has_attachments, Some(true));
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
    fn empty_page_tokens_end_both_listing_and_history() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"10"}),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=2",
                200,
                json!({"nextPageToken":""}),
            ),
            (
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                json!({"historyId":"11","nextPageToken":""}),
            ),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", None, 2).unwrap();
        assert!(!checkpoint_has_older(&first.state));
        let last = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap();
        assert!(!last.more);
        assert_eq!(last.state, state_for("11"));
        server.join().unwrap();
    }

    #[test]
    fn a_cyclic_listing_does_not_commit_or_refetch_the_repeated_page() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=2";
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                &format!("{path}&pageToken=a"),
                200,
                json!({"messages":[{"id":"one"}],"nextPageToken":"b"}),
            ),
            json_wire(
                "GET",
                &summary_path("one"),
                200,
                metadata("one", &["INBOX"]),
            ),
            json_wire(
                "GET",
                &format!("{path}&pageToken=b"),
                200,
                json!({"nextPageToken":"a"}),
            ),
            json_wire(
                "GET",
                &format!("{path}&pageToken=b"),
                200,
                json!({"messages":[{"id":"two"}]}),
            ),
            json_wire(
                "GET",
                &summary_path("two"),
                200,
                metadata("two", &["INBOX"]),
            ),
        ]);
        let mut cache = SyncCache::default();
        let state = Checkpoint {
            history_id: "10".to_owned(),
            history_page: None,
            older: Some(ListCursor {
                page_size: 2,
                next_page_token: Some("a".to_owned()),
                pending: VecDeque::new(),
            }),
            retry: None,
        };
        let first = older(&http, &mut cache, "INBOX", &state.encode().unwrap(), 2).unwrap();
        assert_eq!(first.items.first().unwrap().id, "one");
        assert_eq!(
            cache.take_sync_error().unwrap().kind,
            RemoteErrorKind::Protocol
        );
        let last = older(&http, &mut cache, "INBOX", &first.state.unwrap(), 2).unwrap();
        assert_eq!(last.items.first().unwrap().id, "two");
        assert!(!checkpoint_has_older(&last.state.unwrap()));
        server.join().unwrap();
    }

    #[test]
    fn repeated_history_token_fails_before_fetching_metadata() {
        let path = "/history?startHistoryId=10&maxResults=2";
        let (http, server) = serve(vec![
            (
                "GET",
                path,
                200,
                json!({"historyId":"20","nextPageToken":"tail"}),
            ),
            (
                "GET",
                &format!("{path}&pageToken=tail"),
                200,
                json!({"historyId":"21","nextPageToken":"tail","history":[{"messages":[{"id":"m"}]}]}),
            ),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", Some(&state_for("10")), 2).unwrap();
        let error = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap();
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
