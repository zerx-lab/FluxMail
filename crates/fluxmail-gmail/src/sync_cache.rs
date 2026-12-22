//! Gmail reads shared by labels of one account during a sync round.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use fluxmail_engine::{Clock, RemoteError, RemoteItem, SystemClock};

use crate::{
    failures::{Failing, Failures},
    http::{Http, protocol, segment},
    message,
    sync::{Affected, HistoryPage},
};

const MAX_HISTORY_PAGES: usize = 32;
const MAX_HISTORY_IDS: usize = 2_048;
const MAX_MESSAGE_READS: usize = 2_048;

type MessageRead = Result<Option<RemoteItem>, RemoteError>;

pub(crate) struct SyncCache {
    clock: Arc<dyn Clock>,
    round: Option<RoundCache>,
    sync_error: Option<RemoteError>,
    /// User label names by label id, read with the folders of the account.
    user_labels: HashMap<String, String>,
    /// The messages Gmail fails to give, shared by the account's sessions.
    failures: Arc<Failures>,
}

#[derive(Default)]
struct RoundCache {
    history: Vec<HistoryRead>,
    messages: HashMap<String, Option<RemoteItem>>,
    /// The messages Gmail failed to give in this round.
    failed: HashSet<String>,
    watermark: Option<String>,
}

struct HistoryRead {
    start: String,
    token: Option<String>,
    limit: u32,
    page: Option<Arc<CachedHistoryPage>>,
}

pub(crate) struct CachedHistoryPage {
    pub(crate) history_id: String,
    pub(crate) next_page_token: Option<String>,
    pub(crate) affected: BTreeMap<String, Affected>,
}

impl Default for SyncCache {
    fn default() -> Self {
        Self::new(Arc::new(SystemClock), Arc::default())
    }
}

impl SyncCache {
    pub(crate) fn new(clock: Arc<dyn Clock>, failures: Arc<Failures>) -> Self {
        Self {
            clock,
            round: None,
            sync_error: None,
            user_labels: HashMap::new(),
            failures,
        }
    }

    /// The time in Unix seconds.
    pub(crate) fn now(&self) -> i64 {
        self.clock.now()
    }

    pub(crate) fn begin(&mut self) {
        self.round = Some(RoundCache::default());
        self.sync_error = None;
    }

    pub(crate) fn end(&mut self) {
        self.round = None;
        self.sync_error = None;
    }

    pub(crate) fn set_user_labels(&mut self, labels: HashMap<String, String>) {
        self.user_labels = labels;
    }

    pub(crate) fn user_labels(&self) -> &HashMap<String, String> {
        &self.user_labels
    }

    // Do this before a write. A failed write can still have applied some
    // of its changes on the server.
    pub(crate) fn invalidate(&mut self) {
        if let Some(round) = &mut self.round {
            *round = RoundCache {
                failed: std::mem::take(&mut round.failed),
                ..RoundCache::default()
            };
        }
    }

    // Interleaved foreground reads can update stored message flags.
    pub(crate) fn invalidate_messages(&mut self) {
        if let Some(round) = &mut self.round {
            round.messages.clear();
        }
    }

    pub(crate) fn observe_watermark(&mut self, watermark: &str) {
        if let Some(round) = &mut self.round {
            round.observe(watermark);
        }
    }

    pub(crate) fn defer_sync_error(&mut self, error: RemoteError) {
        self.sync_error = Some(error);
    }

    pub(crate) fn take_sync_error(&mut self) -> Option<RemoteError> {
        self.sync_error.take()
    }

    pub(crate) fn failures(&self) -> &Failures {
        &self.failures
    }

    /// What is known of message `id` when it is failing and not to be asked
    /// for at `now`: its wait is not over, or this round did ask.
    pub(crate) fn passed_over(&self, id: &str, now: i64) -> Option<Failing> {
        let failed = self
            .round
            .as_ref()
            .is_some_and(|round| round.failed.contains(id));
        self.failures
            .get(id)
            .filter(|failing| failed || failing.due > now)
    }

    /// Counts a failure to give message `id` (see [`Failures::failed`]).
    pub(crate) fn failed(&mut self, id: &str, now: i64) -> Option<Failing> {
        if let Some(round) = &mut self.round {
            round.failed.insert(id.to_owned());
        }
        self.failures.failed(id, now)
    }

    /// Whether messages were given up for the first time since the last
    /// call, in this session or one before it.
    pub(crate) fn take_incomplete(&mut self) -> bool {
        self.failures.take_untold()
    }

    pub(crate) fn history(
        &mut self,
        http: &Http,
        start: &str,
        token: Option<&str>,
        limit: u32,
    ) -> Result<Option<Arc<CachedHistoryPage>>, RemoteError> {
        if let Some(round) = &self.round
            && let Some(hit) = round.history.iter().find(|read| {
                read.start == start && read.token.as_deref() == token && read.limit == limit
            })
        {
            return Ok(hit.page.clone());
        }

        let mut path = format!(
            "/history?startHistoryId={}&maxResults={limit}",
            segment(start)
        );
        if let Some(token) = token {
            path.push_str("&pageToken=");
            path.push_str(&segment(token));
        }
        let page = http.get_optional::<HistoryPage>(&path)?.map(|mut page| {
            Arc::new(CachedHistoryPage {
                history_id: std::mem::take(&mut page.history_id),
                next_page_token: page.next_page_token.take(),
                affected: page.affected(),
            })
        });
        if let Some(round) = &mut self.round {
            if let Some(page) = &page {
                round.observe(&page.history_id);
            }
            // Keep the initial pages during a long walk so later labels can
            // still reuse them. Large pages are processed without retention.
            if round.history.len() < MAX_HISTORY_PAGES
                && page
                    .as_ref()
                    .is_none_or(|page| page.affected.len() <= MAX_HISTORY_IDS)
            {
                round.history.push(HistoryRead {
                    start: start.to_owned(),
                    token: token.map(str::to_owned),
                    limit,
                    page: page.clone(),
                });
            }
        }
        Ok(page)
    }

    pub(crate) fn messages(
        &mut self,
        http: &Http,
        watermark: Option<&str>,
        ids: &[&str],
    ) -> Result<Vec<MessageRead>, RemoteError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let (Some(round), Some(watermark)) = (&mut self.round, watermark) else {
            return message::get_many(http, ids, &self.user_labels);
        };
        round.observe(watermark);

        let mut missing = Vec::new();
        let reads: Vec<_> = ids
            .iter()
            .map(|&id| match round.messages.get(id) {
                Some(item) => Ok(item.clone()),
                None => {
                    missing.push(id);
                    Err(id)
                }
            })
            .collect();
        let mut fetched = if missing.is_empty() {
            Vec::new().into_iter()
        } else {
            message::get_many(http, &missing, &self.user_labels)?.into_iter()
        };
        reads
            .into_iter()
            .map(|read| match read {
                Ok(item) => Ok(Ok(item)),
                Err(id) => {
                    let read = fetched.next().ok_or_else(|| {
                        protocol("Gmail did not return a result for every message")
                    })?;
                    if round.messages.len() < MAX_MESSAGE_READS
                        && let Ok(item) = &read
                    {
                        round.messages.insert(id.to_owned(), item.clone());
                    }
                    Ok(read)
                }
            })
            .collect()
    }
}

impl RoundCache {
    fn observe(&mut self, watermark: &str) {
        // A newly observed Gmail history id can include changes to any
        // message. Replaying a previously cached older page must not roll
        // back the watermark, or overwrite a newer label or flags read.
        if self.watermark.as_deref().is_some_and(|current| {
            current == watermark
                || current
                    .parse::<u64>()
                    .ok()
                    .zip(watermark.parse::<u64>().ok())
                    .is_some_and(|(current, observed)| observed < current)
        }) {
            return;
        }
        self.messages.clear();
        self.watermark = Some(watermark.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use fluxmail_engine::{Delta, StoreSession as _};
    use serde_json::{Value, json};

    use crate::{
        Session,
        message::METADATA_QUERY,
        tests::{batch_wire, json_wire, serve, serve_wire},
    };

    fn state(history_id: &str) -> String {
        let value = json!({"history_id":history_id,"history_page":null,"older":null});
        format!("gmail:1:{value}")
    }

    fn cursor(delta: &Delta) -> (String, Option<String>) {
        #[derive(serde::Deserialize)]
        struct Cursor {
            history_id: String,
            history_page: Option<String>,
        }
        let cursor: Cursor =
            serde_json::from_str(delta.state.strip_prefix("gmail:1:").unwrap()).unwrap();
        (cursor.history_id, cursor.history_page)
    }

    fn metadata_path(id: &str) -> String {
        format!("/messages/{id}{METADATA_QUERY}")
    }

    fn metadata(labels: &[&str]) -> Value {
        json!({"id":"m","labelIds":labels,"internalDate":"1700000000000"})
    }

    fn changed(history_id: &str) -> Value {
        json!({"historyId":history_id,"history":[{"messages":[{"id":"m"}]}]})
    }

    #[test]
    fn overlapping_labels_share_history_pages_and_message_reads_until_round_ends() {
        let item = metadata_path("m");
        let gone = metadata_path("gone");
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                json!({
                    "historyId":"20","nextPageToken":"tail",
                    "history":[{"messages":[{"id":"m"},{"id":"gone"}]}]
                }),
            ),
            batch_wire(
                "GET",
                &[
                    (&gone, 404, json!({})),
                    (&item, 200, metadata(&["INBOX", "Label_1", "UNREAD"])),
                ],
            ),
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2&pageToken=tail",
                200,
                changed("20"),
            ),
            json_wire(
                "GET",
                "/history?startHistoryId=10&maxResults=2",
                200,
                changed("21"),
            ),
            json_wire("GET", &item, 200, metadata(&["INBOX", "STARRED"])),
        ]);
        let mut session = Session::new(http);
        session.sync_cache.set_user_labels(HashMap::from([(
            "Label_1".to_owned(),
            "Projects".to_owned(),
        )]));
        session.begin_sync_round();
        let start = state("10");
        for label in ["INBOX", "Label_1"] {
            let first = session.changes(label, Some(&start), 2).unwrap();
            assert!(first.more);
            assert_eq!(cursor(&first), ("10".to_owned(), Some("tail".to_owned())));
            assert_eq!(first.removed, ["gone"]);
            assert_eq!(first.upserted.len(), 1);
            assert!(!first.upserted[0].flags.seen);
            let tail = session.changes(label, Some(&first.state), 2).unwrap();
            assert!(!tail.more);
            assert_eq!(cursor(&tail), ("20".to_owned(), None));
        }
        session.end_sync_round();
        session.begin_sync_round();
        let fresh = session.changes("Label_1", Some(&start), 2).unwrap();
        assert_eq!(fresh.removed, ["m"]);
        assert!(fresh.upserted.is_empty());
        assert_eq!(cursor(&fresh), ("21".to_owned(), None));
        server.join().unwrap();
    }

    #[test]
    fn newer_history_refreshes_flags_on_older_cached_pages() {
        let item = metadata_path("m");
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=100&maxResults=2",
                200,
                changed("101"),
            ),
            ("GET", &item, 200, metadata(&["INBOX", "Label_1", "UNREAD"])),
            (
                "GET",
                "/history?startHistoryId=101&maxResults=2",
                200,
                changed("102"),
            ),
            ("GET", &item, 200, metadata(&["INBOX", "STARRED"])),
        ]);
        let mut session = Session::new(http);
        session.sync_cache.set_user_labels(HashMap::from([(
            "Label_1".to_owned(),
            "Projects".to_owned(),
        )]));
        session.begin_sync_round();
        let start = state("100");
        let first = session.changes("INBOX", Some(&start), 2).unwrap();
        assert!(!first.upserted[0].flags.seen);
        let latest = session.changes("INBOX", Some(&first.state), 2).unwrap();
        assert!(latest.upserted[0].flags.flagged);
        let removed = session.changes("Label_1", Some(&start), 2).unwrap();
        assert_eq!(removed.removed, ["m"]);
        assert_eq!(cursor(&removed), ("101".to_owned(), None));
        let older = session.changes("INBOX", Some(&start), 2).unwrap();
        assert!(older.upserted[0].flags.seen);
        assert!(older.upserted[0].flags.flagged);
        server.join().unwrap();
    }

    #[test]
    fn mark_read_invalidates_cached_reads_before_the_next_label() {
        let item = metadata_path("m");
        let path = "/history?startHistoryId=10&maxResults=2";
        let (http, server) = serve(vec![
            ("GET", path, 200, changed("11")),
            ("GET", &item, 200, metadata(&["INBOX", "Label_1", "UNREAD"])),
            ("POST", "/messages/batchModify", 204, json!({})),
            ("GET", path, 200, changed("12")),
            ("GET", &item, 200, metadata(&["INBOX", "Label_1"])),
        ]);
        let mut session = Session::new(http);
        session.sync_cache.set_user_labels(HashMap::from([(
            "Label_1".to_owned(),
            "Projects".to_owned(),
        )]));
        session.begin_sync_round();
        let start = state("10");
        let unread = session.changes("INBOX", Some(&start), 2).unwrap();
        assert!(!unread.upserted[0].flags.seen);
        session.mark_read(&["m".to_owned()]).unwrap();
        let read = session.changes("Label_1", Some(&start), 2).unwrap();
        assert!(read.upserted[0].flags.seen);
        assert_eq!(cursor(&read), ("12".to_owned(), None));
        server.join().unwrap();
    }

    #[test]
    fn expired_history_page_resets_each_label_to_its_own_watermark() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/history?startHistoryId=40&maxResults=2",
                200,
                json!({"historyId":"50","nextPageToken":"dead"}),
            ),
            (
                "GET",
                "/history?startHistoryId=40&maxResults=2&pageToken=dead",
                404,
                json!({}),
            ),
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"60"}),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&labelIds=INBOX&maxResults=2",
                200,
                json!({}),
            ),
            (
                "GET",
                "/profile?fields=historyId",
                200,
                json!({"historyId":"61"}),
            ),
            (
                "GET",
                "/messages?includeSpamTrash=false&labelIds=Label_1&maxResults=2",
                200,
                json!({}),
            ),
            (
                "GET",
                "/history?startHistoryId=61&maxResults=3",
                200,
                json!({"historyId":"62"}),
            ),
        ]);
        let mut session = Session::new(http);
        session.begin_sync_round();
        let start = state("40");
        for (label, watermark) in [("INBOX", "60"), ("Label_1", "61")] {
            let first = session.changes(label, Some(&start), 2).unwrap();
            assert!(first.more);
            assert_eq!(cursor(&first), ("40".to_owned(), Some("dead".to_owned())));
            let reset = session.changes(label, Some(&first.state), 2).unwrap();
            assert!(reset.reset);
            assert_eq!(cursor(&reset), (watermark.to_owned(), None));
        }
        let resumed = session.changes("Label_1", Some(&state("61")), 3).unwrap();
        assert!(!resumed.reset);
        assert_eq!(cursor(&resumed), ("62".to_owned(), None));
        server.join().unwrap();
    }
}
