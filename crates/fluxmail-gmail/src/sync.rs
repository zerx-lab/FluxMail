//! Label-scoped listings and account-wide Gmail history checkpoints.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use fluxmail_engine::{
    ArchivePage, BackfillPage, Delta, Lookup, RemoteError, RemoteErrorKind, RemoteItem, parse,
};
use fluxmail_proto::{MessageId, SearchCriteria};
use serde::{Deserialize, Serialize};

use crate::{
    failures::{Failing, MAX_ATTEMPTS},
    folders::ALL,
    http::{Http, protocol, segment},
    message,
    sync_cache::SyncCache,
    write::{KEYWORD_LABELS, UNREAD},
};

const PAGE_MAX: u32 = 500;
const FIRST_PAGE: u32 = 25;
const CHECKPOINT: &str = "gmail:1:";
/// How long, in seconds, a failure of Gmail as a whole may hold the sync back
/// before it goes on without the messages it could not read.
const OUTAGE: i64 = 2 * 60 * 60;

#[derive(Deserialize, Serialize)]
struct MessageRef {
    id: String,
    /// When a failure of Gmail as a whole first held it back, in Unix
    /// seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<i64>,
    /// The history says that it came to the folder, rather than changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    arrived: bool,
}

/// A message the sync went on without, with a copy of what the account knows
/// of its failures.
#[derive(Deserialize, Serialize)]
struct Missing {
    id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    arrived: bool,
    /// Checkpoints without it name only messages that were given up.
    #[serde(default = "given_up")]
    attempts: u32,
    due: i64,
}

const fn given_up() -> u32 {
    MAX_ATTEMPTS
}

/// What a read does about a message Gmail fails to give while it does answer
/// for others.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnFailure {
    /// Goes on without it, to ask again later.
    SetAside,
    /// Fails, but for the messages known to be failing.
    Report,
}

/// The messages a read could not get.
struct Unread {
    on_failure: OnFailure,
    /// Those it went on without.
    missing: Vec<Missing>,
}

impl Unread {
    fn new(on_failure: OnFailure, missing: Vec<Missing>) -> Self {
        Self {
            on_failure,
            missing,
        }
    }

    fn put(&mut self, entry: MessageRef, failing: Failing) {
        if self.on_failure == OnFailure::Report {
            return;
        }
        if let Some(known) = self.missing.iter_mut().find(|known| known.id == entry.id) {
            known.arrived |= entry.arrived;
        } else {
            self.missing.push(Missing {
                id: entry.id,
                arrived: entry.arrived,
                attempts: failing.attempts,
                due: failing.due,
            });
        }
    }
}

/// Makes the copies in `missing` say what the account knows by now.
fn refresh(cache: &SyncCache, missing: &mut [Missing]) {
    for entry in missing {
        if let Some(failing) = cache.failures().get(&entry.id) {
            entry.attempts = failing.attempts;
            entry.due = failing.due;
        }
    }
}

/// How many of `pending` a failure of Gmail as a whole held back. Only a
/// checkpoint can keep since when.
fn marks(pending: &VecDeque<MessageRef>) -> usize {
    pending.iter().filter(|entry| entry.since.is_some()).count()
}

/// Whether `error` may be about the message that was read, rather than about
/// the quota or the sign-in.
fn concerns_message(error: &RemoteError) -> bool {
    !throttled(error) && error.kind != RemoteErrorKind::Rejected
}

/// Whether the quota held a request back, which says nothing about the
/// message it was for.
fn throttled(error: &RemoteError) -> bool {
    matches!(
        error.kind,
        RemoteErrorKind::RateLimited | RemoteErrorKind::Paced
    )
}

#[derive(Deserialize)]
struct ChangedMessage {
    message: MessageRef,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabeledMessage {
    message: MessageRef,
    /// The labels it was given.
    #[serde(default)]
    label_ids: Vec<String>,
}

/// What a page of the history says of a message.
#[derive(Default)]
pub(crate) struct Affected {
    deleted: bool,
    /// New in the account.
    added: bool,
    /// The labels it was given.
    labels: Vec<String>,
}

impl Affected {
    fn came_to(&self, folder: &str) -> bool {
        self.added || self.labels.iter().any(|label| label == folder)
    }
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
    labels_added: Vec<LabeledMessage>,
    #[serde(default)]
    labels_removed: Vec<ChangedMessage>,
}

impl History {
    fn record(self, affected: &mut BTreeMap<String, Affected>) {
        for entry in self.messages_deleted {
            affected.entry(entry.message.id).or_default().deleted = true;
        }
        for entry in self.messages_added {
            affected.entry(entry.message.id).or_default().added = true;
        }
        for entry in self.labels_added {
            let given = &mut affected.entry(entry.message.id).or_default().labels;
            given.extend(entry.label_ids);
        }
        let changed = self
            .labels_removed
            .into_iter()
            .map(|entry| entry.message)
            .chain(self.messages);
        for entry in changed {
            affected.entry(entry.id).or_default();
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
    pub(crate) fn affected(self) -> BTreeMap<String, Affected> {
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing: Vec<Missing>,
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

    /// Has the account know of the failures this checkpoint of `folder` was
    /// saved with.
    fn recall(&self, cache: &SyncCache, folder: &str) {
        let missing = self.missing.iter().map(|entry| {
            let failing = Failing {
                attempts: entry.attempts,
                due: entry.due,
            };
            (entry.id.as_str(), failing)
        });
        cache.failures().recall(folder, missing);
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
    let checkpoint = state.map(Checkpoint::decode).transpose()?.flatten();
    let Some(mut checkpoint) = checkpoint else {
        cache.failures().recall(folder, []);
        return snapshot(http, cache, folder, limit, Vec::new(), state.is_some());
    };
    checkpoint.recall(cache, folder);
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
        return snapshot(http, cache, folder, limit, checkpoint.missing, true);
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
    for (id, what) in &page.affected {
        if what.deleted {
            removed.push(id.clone());
        } else {
            pending.push_back(MessageRef {
                id: id.clone(),
                since: None,
                arrived: what.came_to(folder),
            });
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
    // What is read now need not be asked for again later.
    for entry in &mut retry.pending {
        if let Some(at) = checkpoint
            .missing
            .iter()
            .position(|missing| missing.id == entry.id)
        {
            entry.arrived |= checkpoint.missing.remove(at).arrived;
        }
    }
    checkpoint
        .missing
        .retain(|missing| !removed.contains(&missing.id));
    for id in &removed {
        cache.failures().answered(id);
    }
    let mut upserted = Vec::new();
    let total = retry.pending.len();
    let tried = marks(&retry.pending);
    let history = retry.history;
    let mut arriving: HashSet<String> = retry
        .pending
        .iter()
        .filter(|entry| entry.arrived)
        .map(|entry| entry.id.clone())
        .collect();
    // The engine asks for what it stores of a message that a new listing
    // leaves out, so a listing need not wait for one either.
    let mut unread = Unread::new(OnFailure::SetAside, std::mem::take(&mut checkpoint.missing));
    let mut error = None;
    while error.is_none() && !retry.pending.is_empty() {
        error = load(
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
            &mut unread,
        );
    }
    checkpoint.missing = unread.missing;
    if let Some(error) = error {
        // The start of an outage counts as progress: the checkpoint has to
        // keep it for the messages to be given up one day.
        if retry.pending.len() == total && removed.is_empty() && marks(&retry.pending) == tried {
            return Err(error);
        }
        cache.defer_sync_error(error);
    }
    if retry.pending.is_empty() && checkpoint.history_page.is_none() {
        let answered = ask_again(http, cache, &checkpoint.history_id, &mut checkpoint.missing);
        for (entry, item) in answered {
            if let Some(item) = item.filter(|item| belongs_to(item, folder)) {
                if entry.arrived {
                    arriving.insert(entry.id);
                }
                upserted.push(item);
            } else {
                removed.push(entry.id);
            }
        }
    }
    removed.sort_unstable();
    refresh(cache, &mut checkpoint.missing);
    checkpoint.retry = (!retry.pending.is_empty()).then_some(retry);
    Ok(Delta {
        arrived: upserted
            .iter()
            .filter(|item| arriving.contains(&item.id))
            .map(|item| item.id.clone())
            .collect(),
        upserted,
        removed,
        more: checkpoint.history_page.is_some() || checkpoint.retry.is_some(),
        state: checkpoint.encode()?,
        reset,
        ..Delta::default()
    })
}

/// Asks again for those of `missing` that are due, or that Gmail gave to
/// another label, and takes out the ones it answered for, with the answer:
/// `None` when a message is gone. A failure holds nothing back, so it is not
/// reported.
fn ask_again(
    http: &Http,
    cache: &mut SyncCache,
    watermark: &str,
    missing: &mut Vec<Missing>,
) -> Vec<(Missing, Option<RemoteItem>)> {
    let now = cache.now();
    let (mut due, mut left): (Vec<_>, Vec<_>) = std::mem::take(missing)
        .into_iter()
        .partition(|entry| cache.passed_over(&entry.id, now).is_none());
    left.extend(due.split_off(due.len().min(http.batch_limit())));
    let ids: Vec<_> = due.iter().map(|entry| entry.id.as_str()).collect();
    let mut answered = Vec::new();
    match cache.messages(http, Some(watermark), &ids) {
        Ok(reads) => {
            for (entry, read) in due.into_iter().zip(reads) {
                match read {
                    Ok(item) => {
                        cache.failures().answered(&entry.id);
                        answered.push((entry, item));
                    }
                    Err(error) => {
                        if concerns_message(&error) {
                            cache.failed(&entry.id, now);
                        }
                        left.push(entry);
                    }
                }
            }
        }
        // They stay due.
        Err(_) => left.append(&mut due),
    }
    *missing = left;
    answered
}

fn belongs_to(item: &RemoteItem, folder: &str) -> bool {
    item.folders.iter().any(|label| label == folder)
}

fn snapshot(
    http: &Http,
    cache: &mut SyncCache,
    folder: &str,
    limit: u32,
    missing: Vec<Missing>,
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
        missing,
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
    checkpoint.recall(cache, folder);
    let items = if let Some(cursor) = checkpoint.older.take() {
        let missing = std::mem::take(&mut checkpoint.missing);
        let mut unread = Unread::new(OnFailure::SetAside, missing);
        let listing = Listing::new(Some(folder));
        let result =
            listing.collect(http, cache, count, Some(cursor), &mut unread, |_| Ok(true))?;
        checkpoint.older = result.cursor;
        checkpoint.missing = unread.missing;
        refresh(cache, &mut checkpoint.missing);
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
    waiting: &dyn Fn() -> bool,
) -> Result<Vec<RemoteItem>, RemoteError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut listing = Listing::new(folder);
    listing.waiting = waiting;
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
    let mut unread = Unread::new(OnFailure::Report, Vec::new());
    let result = listing.collect(http, cache, limit, None, &mut unread, |item| {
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
        if !waiting() {
            return Ok(false);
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
        // What was found before the quota ran out is still an answer.
        Some(error) if !throttled(&error) || result.items.is_empty() => Err(error),
        _ => Ok(result.items),
    }
}

/// Each of the messages `ids`, in their order, when `folder` holds it.
pub(crate) fn items(
    http: &Http,
    user_labels: &HashMap<String, String>,
    folder: &str,
    ids: &[&str],
) -> Result<Vec<Lookup>, RemoteError> {
    let mut found = Vec::with_capacity(ids.len());
    for ids in ids.chunks(http.batch_limit().max(1)) {
        let reads = message::get_many(http, ids, user_labels)?;
        found.extend(
            reads
                .into_iter()
                .map(|read| Ok(read?.filter(|item| belongs_to(item, folder)))),
        );
    }
    Ok(found)
}

/// The id of a message of label `folder` with this `Message-ID`.
pub(crate) fn find_message(
    http: &Http,
    folder: &str,
    message_id: &str,
) -> Result<Option<String>, RemoteError> {
    // A space would end the operator's value and start another term.
    if message_id.contains(char::is_whitespace) {
        return Ok(None);
    }
    let found = Listing::new(Some(folder))
        .query(&format!("rfc822msgid:{message_id}"))
        .ids(http)?;
    Ok(found.into_iter().next())
}

/// Whether the account has a message with this `Message-ID`, Spam and Trash
/// included.
pub(crate) fn has_message(http: &Http, message_id: &str) -> Result<bool, RemoteError> {
    let page: MessagePage = http.get(&format!(
        "/messages?includeSpamTrash=true&q={}&maxResults=1",
        segment(&format!("rfc822msgid:{message_id}"))
    ))?;
    Ok(!page.messages.is_empty())
}

/// A page of the ids of the messages of label `folder` that Gmail finds for
/// `criteria`, with the token of the next one.
pub(crate) fn list_ids(
    http: &Http,
    folder: &str,
    criteria: &SearchCriteria,
    page: Option<&str>,
) -> Result<(Vec<String>, Option<String>), RemoteError> {
    let listing = Listing::new(Some(folder))
        .query(&search_query(criteria))
        .page_size(PAGE_MAX);
    let page: MessagePage = match page {
        Some(token) => listing.following(http, token, &mut HashSet::new())?,
        None => http.get(&listing.path)?,
    };
    let ids = page.messages.into_iter().map(|entry| entry.id).collect();
    Ok((ids, page.next_page_token))
}

/// Those of `ids` that label `folder` still holds. A page of ids costs less
/// quota than the labels of one message.
pub(crate) fn still_in(
    http: &Http,
    folder: &str,
    ids: &[String],
) -> Result<HashSet<String>, RemoteError> {
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let listing = Listing::new(Some(folder)).page_size(PAGE_MAX);
    let mut seen = HashSet::new();
    let mut found = HashSet::with_capacity(wanted.len());
    let mut page: MessagePage = http.get(&listing.path)?;
    loop {
        found.extend(
            page.messages
                .into_iter()
                .map(|entry| entry.id)
                .filter(|id| wanted.contains(id.as_str())),
        );
        let Some(token) = page.next_page_token.filter(|_| found.len() < wanted.len()) else {
            return Ok(found);
        };
        page = listing.following(http, &token, &mut seen)?;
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

/// What Gmail takes for messages with files. Links to Drive files count, and
/// drafts are left out.
const WITH_FILES: &str = "has:attachment -in:draft";

/// How many messages of label `folder` Gmail says hold files. Its own
/// estimate can be far off, so the ids are counted, 500 to a page.
pub(crate) fn count_with_files(http: &Http, folder: &str) -> Result<u32, RemoteError> {
    let ids = Listing::new(Some(folder)).query(WITH_FILES).ids(http)?;
    Ok(u32::try_from(ids.len()).unwrap_or(u32::MAX))
}

pub(crate) fn archive_page(
    http: &Http,
    folder: &str,
    until: Option<i64>,
    skip: u32,
    count: u32,
) -> Result<ArchivePage, RemoteError> {
    let mut query = WITH_FILES.to_owned();
    if let Some(until) = until {
        // The operator leaves out its own second.
        query.push_str(&format!(" before:{}", until.saturating_add(1)));
    }
    let listing = Listing::new(Some(folder))
        .query(&query)
        .page_size(skip.saturating_add(count).min(PAGE_MAX));
    let page: MessagePage = http.get(&listing.path)?;
    let ids: Vec<String> = page
        .messages
        .into_iter()
        .skip(usize::try_from(skip).unwrap_or(usize::MAX))
        .map(|entry| entry.id)
        .collect();
    let mut messages = Vec::with_capacity(ids.len());
    for ids in ids.chunks(http.batch_limit().max(1)) {
        messages.extend(message::archived_files(http, ids)?);
    }
    Ok(ArchivePage {
        // Gmail's date is the time it received the message.
        oldest: ArchivePage::oldest_of(messages.iter().flatten().map(|found| found.date)),
        messages,
        more: page.next_page_token.is_some(),
    })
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
    // Gmail also counts links to Drive files, so the opposite term would
    // leave out messages that hold no file.
    if criteria.has_attachments == Some(true) {
        terms.push("has:attachment".to_owned());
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

/// Resolve one batch in order, leaving unresolved IDs at the front. An ID
/// that Gmail fails to give goes to `unread`, so that it cannot hold back
/// the rest; so does one known to be failing, without a request.
fn load(
    http: &Http,
    cache: &mut SyncCache,
    watermark: Option<&str>,
    pending: &mut VecDeque<MessageRef>,
    limit: usize,
    mut apply: impl FnMut(&str, Option<RemoteItem>) -> Result<(), RemoteError>,
    unread: &mut Unread,
) -> Option<RemoteError> {
    let now = cache.now();
    let mut batch = Vec::with_capacity(pending.len().min(limit));
    while batch.len() < limit
        && let Some(entry) = pending.pop_front()
    {
        match cache.passed_over(&entry.id, now) {
            Some(failing) => unread.put(entry, failing),
            None => batch.push(entry),
        }
    }
    let ids: Vec<_> = batch.iter().map(|entry| entry.id.as_str()).collect();
    let results = match cache.messages(http, watermark, &ids) {
        Ok(results) => results,
        Err(error) => {
            for entry in batch.into_iter().rev() {
                pending.push_front(entry);
            }
            return Some(error);
        }
    };
    let count = batch.len();
    // When most of a batch fails at once, it is Gmail that is unwell, not
    // the messages.
    let unwell = results
        .iter()
        .filter(|read| {
            read.as_ref()
                .is_err_and(|error| error.kind == RemoteErrorKind::Unreachable)
        })
        .count();
    let outage = count > 1 && unwell * 2 > count;
    let mut failures = VecDeque::new();
    let mut failure: Option<RemoteError> = None;
    let priority = |error: &RemoteError| {
        (
            error.retry_after,
            error.kind == RemoteErrorKind::RateLimited,
        )
    };
    for (mut entry, result) in batch.into_iter().zip(results) {
        let Err(error) = result.and_then(|item| apply(&entry.id, item)) else {
            cache.failures().answered(&entry.id);
            continue;
        };
        if unread.on_failure != OnFailure::Report && concerns_message(&error) {
            let failing = if outage && error.kind == RemoteErrorKind::Unreachable {
                let since = *entry.since.get_or_insert(now);
                if now - since >= OUTAGE {
                    cache.failures().give_up(&entry.id, now)
                } else {
                    None
                }
            } else {
                cache.failed(&entry.id, now)
            };
            if let Some(failing) = failing {
                log::warn!("Gmail: message {} cannot be read: {error}", entry.id);
                unread.put(entry, failing);
                continue;
            }
        }
        failures.push_back(entry);
        if failure
            .as_ref()
            .is_none_or(|current| priority(&error) > priority(current))
        {
            failure = Some(error);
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
    waiting: &'a dyn Fn() -> bool,
}

impl<'a> Listing<'a> {
    fn new(folder: Option<&'a str>) -> Self {
        let mut listing = Self {
            folder,
            path: String::from("/messages?includeSpamTrash="),
            waiting: &|| true,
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
        unread: &mut Unread,
        keep: impl Fn(&mut RemoteItem) -> Result<bool, RemoteError>,
    ) -> Result<Listed, RemoteError> {
        let mut items = Vec::new();
        if limit == 0 || !(self.waiting)() {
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
        let tried = marks(&cursor.pending);
        let missing = unread.missing.len();
        let mut seen = HashSet::new();
        let mut visited = HashSet::new();
        let mut error = None;
        while items.len() < wanted && (listing.waiting)() {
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
                unread,
            );
            if error.is_some() {
                break;
            }
        }
        match error {
            // The cursor has to keep the start of an outage (see `apply_page`).
            Some(failure)
                if items.is_empty()
                    && unread.missing.len() == missing
                    && marks(&cursor.pending) == tried =>
            {
                Err(failure)
            }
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
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::{
        failures::Failures,
        tests::{batch_wire, json_wire, serve_wire},
    };

    #[derive(Default)]
    struct TestClock(AtomicI64);

    impl TestClock {
        fn pass(&self, seconds: i64) {
            self.0.fetch_add(seconds, Ordering::Relaxed);
        }
    }

    impl fluxmail_engine::Clock for TestClock {
        fn now(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }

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
            missing: Vec::new(),
        }
        .encode()
        .unwrap()
    }

    fn summary_path(id: &str) -> String {
        format!("/messages/{id}{}", message::METADATA_QUERY)
    }

    #[test]
    fn first_page_keeps_successes_and_asks_again_only_for_unresolved_ids() {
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
            history_step(json!({"historyId":"10"})),
            json_wire("GET", &retry, 200, metadata("retry", &["INBOX"])),
        ]);
        let clock = Arc::new(TestClock::default());
        let mut cache = SyncCache::new(clock.clone(), Arc::default());
        let first = changes(&http, &mut cache, "INBOX", None, 100).unwrap();
        assert_eq!(first.upserted.len(), 1);
        assert_eq!(first.upserted.first().unwrap().id, "good");
        assert!(!first.more);
        assert!(checkpoint_has_older(&first.state));
        assert!(cache.take_sync_error().is_none());
        // The persisted checkpoint works even after the session is gone.
        clock.pass(60 * 60);
        let mut cache = SyncCache::new(clock, Arc::default());
        let resumed = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap();
        assert_eq!(resumed.upserted.first().unwrap().id, "retry");
        assert!(!resumed.more);
        assert!(checkpoint_has_older(&resumed.state));
        server.join().unwrap();
    }

    #[test]
    fn history_goes_on_without_a_message_and_asks_for_it_again() {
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
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2&pageToken=tail",
                200,
                json!({"historyId":"21"}),
            ),
            json_wire(
                "GET",
                "/history?startHistoryId=21&maxResults=2",
                200,
                json!({"historyId":"21"}),
            ),
            json_wire("GET", &b, 200, metadata("b", &["INBOX"])),
        ]);
        let clock = Arc::new(TestClock::default());
        let mut cache = SyncCache::new(clock.clone(), Arc::default());
        let first = changes(&http, &mut cache, "INBOX", Some(&state_for("10")), 2).unwrap();
        assert_eq!(first.upserted.first().unwrap().id, "a");
        assert_eq!(first.removed, ["gone"]);
        assert!(first.more);
        assert!(cache.take_sync_error().is_none());
        let tail = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap();
        assert!(!tail.more);
        clock.pass(60);
        let resumed = changes(&http, &mut cache, "INBOX", Some(&tail.state), 2).unwrap();
        server.join().unwrap();
        assert_eq!(resumed.upserted.first().unwrap().id, "b");
        assert!(resumed.removed.is_empty());
        assert_eq!(resumed.state, state_for("21"));
    }

    #[test]
    fn a_message_gmail_never_gives_is_told_of_once_and_holds_nothing_back() {
        let bad = summary_path("bad");
        let mut steps = Vec::new();
        for round in 0..=MAX_ATTEMPTS {
            let (path, reply) = if round == 0 {
                (
                    "/history?startHistoryId=10&maxResults=2",
                    json!({"historyId":"20", "history":[{"messages":[{"id":"bad"}]}]}),
                )
            } else {
                (
                    "/history?startHistoryId=20&maxResults=2",
                    json!({"historyId":"20"}),
                )
            };
            steps.push(json_wire("GET", path, 200, reply));
            steps.push(json_wire("GET", &bad, 500, json!({})));
        }
        let (http, server) = serve_wire(steps);
        let clock = Arc::new(TestClock::default());
        let mut state = state_for("10");
        let mut told = Vec::new();
        for round in 0..=MAX_ATTEMPTS {
            // Every round starts from the stored checkpoint alone.
            let mut cache = SyncCache::new(clock.clone(), Arc::default());
            let page = changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap();
            assert!(!page.more);
            assert!(page.removed.is_empty());
            assert!(cache.take_sync_error().is_none());
            if cache.take_incomplete() {
                told.push(round);
            }
            state = page.state;
            clock.pass(60 * 60);
        }
        server.join().unwrap();
        assert_eq!(told, [MAX_ATTEMPTS - 1]);
        let checkpoint = Checkpoint::decode(&state).unwrap().unwrap();
        assert_eq!(checkpoint.history_id, "20");
        assert_eq!(checkpoint.missing.len(), 1);
    }

    #[test]
    fn what_one_label_could_not_read_is_not_asked_for_by_the_others() {
        let bad = summary_path("bad");
        let changed = || json!({"historyId":"20", "history":[{"messages":[{"id":"bad"}]}]});
        let unchanged = json!({"historyId":"20"});
        let next = "/history?startHistoryId=20&maxResults=2";
        // A request too many finds no answer.
        let (http, server) = serve_wire(vec![
            history_step(changed()),
            json_wire("GET", &bad, 500, json!({})),
            history_step(changed()),
            json_wire("GET", next, 200, unchanged),
            json_wire("GET", &bad, 200, metadata("bad", &["INBOX", "Label_1"])),
        ]);
        let clock = Arc::new(TestClock::default());
        let failures = Arc::new(Failures::default());
        let connect = || {
            let mut cache = SyncCache::new(clock.clone(), Arc::clone(&failures));
            cache.set_user_labels(HashMap::from([(
                "Label_1".to_owned(),
                "Projects".to_owned(),
            )]));
            cache.begin();
            cache
        };
        let start = state_for("10");
        let went_on = |cache: &mut SyncCache, label: &str| {
            let delta = changes(&http, cache, label, Some(&start), 2).unwrap();
            assert!(!delta.more);
            assert!(cache.take_sync_error().is_none());
            delta.state
        };
        let mut cache = connect();
        let inbox = went_on(&mut cache, "INBOX");
        // Not even when the round outlasts the wait.
        clock.pass(60);
        let label = went_on(&mut cache, "Label_1");
        clock.pass(-1);
        // Nor after the connection was lost.
        went_on(&mut connect(), "Label_2");

        clock.pass(1);
        let mut cache = connect();
        for (label, state) in [("INBOX", inbox), ("Label_1", label)] {
            let delta = changes(&http, &mut cache, label, Some(&state), 2).unwrap();
            assert_eq!(delta.upserted.first().unwrap().id, "bad");
            assert_eq!(delta.state, state_for("20"));
        }
        server.join().unwrap();
    }

    #[test]
    fn giving_a_message_up_is_known_to_all_labels_after_a_restart() {
        let bad = summary_path("bad");
        let unchanged = || history_step(json!({"historyId":"10"}));
        let (http, server) = serve_wire(vec![
            unchanged(),
            json_wire("GET", &bad, 500, json!({})),
            unchanged(),
            json_wire("GET", &bad, 500, json!({})),
        ]);
        let clock = Arc::new(TestClock::default());
        let start = || {
            let mut cache = SyncCache::new(clock.clone(), Arc::default());
            cache.begin();
            cache
        };
        let state = Checkpoint {
            missing: vec![Missing {
                id: "bad".to_owned(),
                arrived: true,
                attempts: MAX_ATTEMPTS - 1,
                due: 0,
            }],
            ..Checkpoint::decode(&state_for("10")).unwrap().unwrap()
        }
        .encode()
        .unwrap();
        let mut cache = start();
        changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap();
        assert!(cache.take_incomplete());
        let label = changes(&http, &mut cache, "Label_1", Some(&state), 2).unwrap();
        assert!(!cache.take_incomplete());

        clock.pass(60 * 60);
        let mut cache = start();
        changes(&http, &mut cache, "Label_1", Some(&label.state), 2).unwrap();
        server.join().unwrap();
        assert!(!cache.take_incomplete());
    }

    #[test]
    fn a_new_listing_goes_on_without_a_message_gmail_fails_to_give() {
        let bad = summary_path("bad");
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
                json!({"messages":[{"id":"bad"},{"id":"good"}]}),
            ),
            batch_wire(
                "GET",
                &[
                    (&bad, 500, json!({})),
                    (&summary_path("good"), 200, metadata("good", &["INBOX"])),
                ],
            ),
        ]);
        let mut cache = SyncCache::default();
        let page = changes(&http, &mut cache, "INBOX", None, 25).unwrap();
        server.join().unwrap();
        assert_eq!(page.upserted.first().unwrap().id, "good");
        assert!(!page.more);
        assert!(cache.take_sync_error().is_none());
        let checkpoint = Checkpoint::decode(&page.state).unwrap().unwrap();
        assert_eq!(due(&checkpoint, "bad"), Some(false));
    }

    #[test]
    fn messages_asked_for_by_id_each_have_their_own_answer() {
        let (here, moved, gone, bad) = (
            summary_path("here"),
            summary_path("moved"),
            summary_path("gone"),
            summary_path("bad"),
        );
        let (http, server) = serve_wire(vec![batch_wire(
            "GET",
            &[
                (&here, 200, metadata("here", &["INBOX"])),
                (&moved, 200, metadata("moved", &["Label_1"])),
                (&gone, 404, json!({})),
                (&bad, 500, json!({})),
            ],
        )]);
        let ids = ["here", "moved", "gone", "bad"];
        let labels = HashMap::from([("Label_1".to_owned(), "Work".to_owned())]);
        let answers = items(&http, &labels, "INBOX", &ids).unwrap();
        server.join().unwrap();
        let [Ok(Some(found)), Ok(None), Ok(None), Err(error)] = answers.as_slice() else {
            panic!("{answers:?}");
        };
        assert_eq!(found.id, "here");
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn a_search_goes_on_without_a_message_known_to_be_failing() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages?includeSpamTrash=false&labelIds=INBOX&q=%22x%22&maxResults=5",
                200,
                json!({"messages":[{"id":"bad"},{"id":"good"}]}),
            ),
            json_wire(
                "GET",
                &summary_path("good"),
                200,
                metadata("good", &["INBOX"]),
            ),
        ]);
        let mut cache = SyncCache::default();
        cache.failed("bad", now()).unwrap();
        let criteria = SearchCriteria {
            text: Some("x".to_owned()),
            ..SearchCriteria::default()
        };
        let found = search(&http, &mut cache, Some("INBOX"), &criteria, 5, &|| true).unwrap();
        server.join().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found.first().unwrap().id, "good");
    }

    fn now() -> i64 {
        fluxmail_engine::Clock::now(&fluxmail_engine::SystemClock)
    }

    /// Whether it is time to ask again for `id`; `None` when it is not
    /// missing.
    fn due(checkpoint: &Checkpoint, id: &str) -> Option<bool> {
        let entry = checkpoint.missing.iter().find(|entry| entry.id == id)?;
        Some(entry.due <= now())
    }

    fn state_without(missing: &[(&str, i64)]) -> String {
        Checkpoint {
            history_id: "10".to_owned(),
            history_page: None,
            older: None,
            retry: None,
            missing: missing
                .iter()
                .map(|&(id, due)| Missing {
                    id: id.to_owned(),
                    arrived: true,
                    attempts: MAX_ATTEMPTS,
                    due,
                })
                .collect(),
        }
        .encode()
        .unwrap()
    }

    fn history_step(reply: Value) -> crate::tests::Wire {
        json_wire("GET", "/history?startHistoryId=10&maxResults=2", 200, reply)
    }

    #[test]
    fn a_missing_message_is_asked_for_now_and_then_until_gmail_answers() {
        let wanted = summary_path("m");
        for (status, reply) in [(200, metadata("m", &["INBOX"])), (404, json!({}))] {
            let (http, server) = serve_wire(vec![
                history_step(json!({"historyId":"10"})),
                json_wire("GET", &wanted, 500, json!({})),
                history_step(json!({"historyId":"10"})),
                history_step(json!({"historyId":"10"})),
                json_wire("GET", &wanted, status, reply),
            ]);
            let read = |state: &str| {
                let mut cache = SyncCache::default();
                let delta = changes(&http, &mut cache, "INBOX", Some(state), 2).unwrap();
                // It holds nothing back and is no failure of the sync.
                assert!(!delta.more);
                assert!(cache.take_sync_error().is_none());
                assert!(!cache.take_incomplete());
                let checkpoint = Checkpoint::decode(&delta.state).unwrap().unwrap();
                (delta, checkpoint)
            };
            let (failed, checkpoint) = read(&state_without(&[("m", 0), ("later", i64::MAX)]));
            assert_eq!(due(&checkpoint, "m"), Some(false));
            // Not before its time.
            let (_, checkpoint) = read(&failed.state);
            assert_eq!(due(&checkpoint, "m"), Some(false));
            let (answered, checkpoint) = read(&state_without(&[("m", 0), ("later", i64::MAX)]));
            server.join().unwrap();
            assert_eq!(due(&checkpoint, "m"), None);
            assert_eq!(due(&checkpoint, "later"), Some(false));
            if status == 200 {
                assert_eq!(answered.upserted.first().unwrap().id, "m");
                assert_eq!(answered.arrived, ["m"]);
            } else {
                assert_eq!(answered.removed, ["m"]);
            }
        }
    }

    #[test]
    fn a_missing_message_that_changes_is_read_with_the_change() {
        let (http, server) = serve_wire(vec![
            history_step(json!({"historyId":"20", "history":[{
                "messages":[{"id":"m"}],
                "messagesDeleted":[{"message":{"id":"gone"}}]
            }]})),
            json_wire("GET", &summary_path("m"), 200, metadata("m", &["INBOX"])),
        ]);
        let state = state_without(&[("m", 0), ("gone", i64::MAX)]);
        let delta = changes(&http, &mut SyncCache::default(), "INBOX", Some(&state), 2).unwrap();
        server.join().unwrap();
        // It has yet to be announced.
        assert_eq!(delta.arrived, ["m"]);
        assert_eq!(delta.removed, ["gone"]);
        assert_eq!(delta.state, state_for("20"));
    }

    #[test]
    fn an_outage_of_gmail_does_not_count_against_the_messages() {
        let (a, b) = (summary_path("a"), summary_path("b"));
        let outage = || batch_wire("GET", &[(&a, 503, json!({})), (&b, 503, json!({}))]);
        let (http, server) = serve_wire(vec![
            history_step(json!({
                "historyId":"20", "history":[{"messages":[{"id":"a"},{"id":"b"}]}]
            })),
            outage(),
            outage(),
            outage(),
        ]);
        let mut cache = SyncCache::default();
        let first = changes(&http, &mut cache, "INBOX", Some(&state_for("10")), 2).unwrap();
        assert!(cache.take_sync_error().is_some());
        let mut checkpoint = Checkpoint::decode(&first.state).unwrap().unwrap();
        let error = changes(&http, &mut cache, "INBOX", Some(&first.state), 2).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(cache.failures().get("a").is_none() && cache.failures().get("b").is_none());
        assert!(!cache.take_incomplete());
        // Mail that came since cannot wait for good, though.
        for entry in &mut checkpoint.retry.as_mut().unwrap().pending {
            entry.since = Some(now() - OUTAGE);
        }
        let state = checkpoint.encode().unwrap();
        let last = changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap();
        server.join().unwrap();
        assert!(!last.more);
        let checkpoint = Checkpoint::decode(&last.state).unwrap().unwrap();
        assert_eq!(due(&checkpoint, "a"), Some(false));
        assert_eq!(due(&checkpoint, "b"), Some(false));
        assert!(cache.take_incomplete());
    }

    #[test]
    fn checkpoints_of_older_versions_are_read() {
        let state = format!(
            "{CHECKPOINT}{}",
            json!({
                "history_id":"20", "history_page":null, "older":null,
                "retry":{
                    "watermark":"20", "history":true,
                    "pending":[{"id":"m","attempts":7,"arrived":true}]
                }
            })
        );
        let (http, server) = serve_wire(vec![json_wire(
            "GET",
            &summary_path("m"),
            200,
            metadata("m", &["INBOX"]),
        )]);
        let delta = changes(&http, &mut SyncCache::default(), "INBOX", Some(&state), 2).unwrap();
        server.join().unwrap();
        assert_eq!(delta.arrived, ["m"]);
        assert_eq!(delta.state, state_for("20"));
    }

    #[test]
    fn older_checkpoints_name_only_messages_that_were_told_of() {
        let state = format!(
            "{CHECKPOINT}{}",
            json!({
                "history_id":"10", "history_page":null, "older":null,
                "missing":[{"id":"m","due":0}]
            })
        );
        let (http, server) = serve_wire(vec![
            history_step(json!({"historyId":"10"})),
            json_wire("GET", &summary_path("m"), 500, json!({})),
        ]);
        let mut cache = SyncCache::default();
        changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap();
        server.join().unwrap();
        assert!(!cache.take_incomplete());
    }

    #[test]
    fn backfill_goes_on_without_a_message_gmail_fails_to_give() {
        let state = Checkpoint {
            older: Some(ListCursor {
                page_size: 2,
                next_page_token: None,
                pending: VecDeque::from([MessageRef {
                    id: "bad".to_owned(),
                    since: None,
                    arrived: false,
                }]),
            }),
            ..Checkpoint::decode(&state_for("10")).unwrap().unwrap()
        }
        .encode()
        .unwrap();
        let (http, server) =
            serve_wire(vec![json_wire("GET", &summary_path("bad"), 500, json!({}))]);
        let mut cache = SyncCache::default();
        let page = older(&http, &mut cache, "INBOX", &state, 2).unwrap();
        server.join().unwrap();
        assert!(cache.take_sync_error().is_none());
        let state = page.state.unwrap();
        assert!(!checkpoint_has_older(&state));
        let checkpoint = Checkpoint::decode(&state).unwrap().unwrap();
        assert_eq!(due(&checkpoint, "bad"), Some(false));
    }

    #[test]
    fn being_offline_or_throttled_does_not_count_against_a_message() {
        let state = Checkpoint {
            history_id: "20".to_owned(),
            history_page: None,
            older: None,
            missing: Vec::new(),
            retry: Some(RetryPage {
                watermark: "20".to_owned(),
                history: true,
                pending: VecDeque::from([MessageRef {
                    id: "m".to_owned(),
                    since: Some(0),
                    arrived: true,
                }]),
            }),
        }
        .encode()
        .unwrap();
        let (http, server) = serve_wire(vec![json_wire("GET", &summary_path("m"), 429, json!({}))]);
        let mut cache = SyncCache::default();
        let mut read = || {
            let error = changes(&http, &mut cache, "INBOX", Some(&state), 2).unwrap_err();
            assert!(cache.failures().get("m").is_none());
            error.kind
        };
        assert_eq!(read(), RemoteErrorKind::RateLimited);
        server.join().unwrap();
        // Nothing listens any more.
        assert_eq!(read(), RemoteErrorKind::Unreachable);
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
            missing: Vec::new(),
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
                    (&a, 429, json!({})),
                    (&summary_path("b"), 200, metadata("b", &["INBOX"])),
                ],
            ),
            json_wire("GET", &a, 200, metadata("a", &["INBOX"])),
        ]);
        let mut cache = SyncCache::default();
        let first = older(&http, &mut cache, "INBOX", &state, 2).unwrap();
        assert_eq!(first.items.first().unwrap().id, "b");
        assert_eq!(
            cache.take_sync_error().unwrap().kind,
            RemoteErrorKind::RateLimited
        );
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
        assert_eq!(last.arrived, ["new"]);
        let new = last.upserted.first().unwrap();
        assert_eq!(new.id, "new");
        assert!(!new.flags.seen);
        assert_eq!(new.folders, ["Label_42", ALL]);
        server.join().unwrap();
    }

    #[test]
    fn older_mail_that_changed_in_the_folder_did_not_arrive() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=10&maxResults=5",
                200,
                json!({
                    "historyId":"20", "history":[{
                        "messagesAdded":[{"message":{"id":"new"}}],
                        "labelsAdded":[{"message":{"id":"old"},"labelIds":["UNREAD"]}]
                    }]
                }),
            ),
            (
                "GET",
                "/messages/new?format=metadata",
                200,
                metadata("new", &["INBOX", "UNREAD"]),
            ),
            (
                "GET",
                "/messages/old?format=metadata",
                200,
                metadata("old", &["INBOX", "UNREAD"]),
            ),
        ]);
        let delta = changes(
            &http,
            &mut SyncCache::default(),
            "INBOX",
            Some(&state_for("10")),
            5,
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(delta.upserted.len(), 2);
        assert_eq!(delta.arrived, ["new"]);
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
            missing: Vec::new(),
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
    fn abandoning_a_gmail_search_skips_the_next_page_token() {
        use std::sync::atomic::AtomicBool;

        use fluxmail_engine::StoreSession;

        let waiting = Arc::new(AtomicBool::new(true));
        let stop = Arc::clone(&waiting);
        let (http, server) = serve_wire(vec![crate::tests::wire(
            "GET",
            "/messages?includeSpamTrash=false&labelIds=INBOX&q=%22x%22&maxResults=5",
            200,
            "Content-Type: application/json\r\n",
            json!({"messages":[],"nextPageToken":"2"}).to_string(),
            move |_, _| stop.store(false, Ordering::Release),
        )]);
        let mut session = crate::Session::new(http);
        let criteria = SearchCriteria {
            text: Some("x".to_owned()),
            ..SearchCriteria::default()
        };
        session
            .search_hits_while(Some("INBOX"), &criteria, 5, &|| {
                waiting.load(Ordering::Acquire)
            })
            .unwrap();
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
            &|| true,
        )
        .unwrap();
        assert_eq!(items.first().unwrap().id, "unread");
        server.join().unwrap();
    }

    #[test]
    fn attachment_search_checks_mime_and_keeps_the_classified_result() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

        let path =
            "/messages?includeSpamTrash=false&labelIds=INBOX&q=has%3Aattachment&maxResults=1";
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
            &|| true,
        )
        .unwrap();
        let found = items.first().unwrap();
        assert_eq!(found.id, "file");
        assert_eq!(found.has_attachments, Some(true));
        server.join().unwrap();
    }

    #[test]
    fn old_mail_with_files_is_counted_by_id_and_paged_by_date() {
        let count =
            "/messages?includeSpamTrash=false&q=has%3Aattachment%20-in%3Adraft&maxResults=500";
        let more = format!("{count}&pageToken=2");
        let (http, server) = serve(vec![
            (
                "GET",
                count,
                200,
                json!({"messages":[{"id":"a"},{"id":"b"}],"nextPageToken":"2"}),
            ),
            ("GET", &more, 200, json!({"messages":[{"id":"c"}]})),
            (
                "GET",
                "/messages?includeSpamTrash=false&q=has%3Aattachment%20-in%3Adraft%20before%3A101&maxResults=3",
                200,
                // Both were examined before: nothing is read again.
                json!({"messages":[{"id":"a"},{"id":"b"}]}),
            ),
        ]);
        assert_eq!(count_with_files(&http, crate::folders::ALL).unwrap(), 3);
        let page = archive_page(&http, crate::folders::ALL, Some(100), 2, 1).unwrap();
        assert!(page.messages.is_empty() && !page.more);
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
    fn ids_are_listed_a_page_at_a_time_without_fetching_messages() {
        let path =
            "/messages?includeSpamTrash=true&labelIds=TRASH&q=before%3A1700000000&maxResults=500";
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
        let criteria = SearchCriteria {
            before: Some(1_700_000_000),
            ..SearchCriteria::default()
        };
        let (first, token) = list_ids(&http, "TRASH", &criteria, None).unwrap();
        assert_eq!(
            (first.as_slice(), token.as_deref()),
            (["a", "b"].map(str::to_owned).as_slice(), Some("2"))
        );
        let (last, token) = list_ids(&http, "TRASH", &criteria, token.as_deref()).unwrap();
        server.join().unwrap();
        assert_eq!(last, ["c"]);
        assert_eq!(token, None);
    }

    #[test]
    fn a_message_is_found_in_a_label_by_its_message_id() {
        let path = "/messages?includeSpamTrash=false&labelIds=INBOX&q=rfc822msgid%3Am%40example.org&maxResults=500";
        let (http, server) = serve(vec![
            ("GET", path, 200, json!({"messages":[{"id":"a"}]})),
            ("GET", path, 200, json!({})),
        ]);
        let find = || find_message(&http, "INBOX", "m@example.org").unwrap();
        assert_eq!(find().as_deref(), Some("a"));
        assert_eq!(find(), None);
        server.join().unwrap();
    }

    #[test]
    fn a_throttled_search_keeps_what_it_found() {
        let path = "/messages?includeSpamTrash=false&q=%22report%22&maxResults=2";
        for (status, kept) in [(429, true), (503, false)] {
            let (http, server) = serve_wire(vec![
                json_wire(
                    "GET",
                    path,
                    200,
                    json!({"messages":[{"id":"a"},{"id":"b"}]}),
                ),
                batch_wire(
                    "GET",
                    &[
                        (&summary_path("a"), 200, metadata("a", &["INBOX"])),
                        (&summary_path("b"), status, json!({})),
                    ],
                ),
            ]);
            let found = search(
                &http,
                &mut SyncCache::default(),
                Some(ALL),
                &SearchCriteria {
                    text: Some("report".to_owned()),
                    ..SearchCriteria::default()
                },
                2,
                &|| true,
            );
            server.join().unwrap();
            assert_eq!(found.is_ok_and(|items| items.len() == 1), kept);
        }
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
            missing: Vec::new(),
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
