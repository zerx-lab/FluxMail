//! Reading: folders, listings, deltas, search, bodies and quotas.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{BackfillPage, Delta, RemoteError, RemoteItem};
use fluxmail_proto::{MessageBody, MessageId, Quota, QuotaResource, SearchCriteria};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::ChangesResult;
use crate::api::{
    Batch, CallError, GetResult, QueryChangesResult, QueryResult, protocol, unsupported,
};
use crate::client::JmapSession;
use crate::email::{BODY_PROPERTIES, EmailBodyDoc, EmailDoc, LIST_PROPERTIES, QuotaDoc};
use crate::email::{format_utc, parse_date};
use crate::filter::{email_filter, outside, sort};
use crate::session::expand;
use crate::state::{Backfill, DeltaState};

/// What a query-and-get returned.
struct Listing {
    items: Vec<RemoteItem>,
    /// The email state before the query ran, when asked for.
    email_state: Option<String>,
    /// The query's state and whether the server can calculate its changes.
    query_state: String,
    can_calculate_changes: bool,
    backfill: Backfill,
}

/// Why a listing is not there.
enum ListError {
    /// The anchor email is not in the query's results (`anchorNotFound`).
    AnchorNotFound,
    Remote(RemoteError),
}

impl From<RemoteError> for ListError {
    fn from(error: RemoteError) -> Self {
        Self::Remote(error)
    }
}

impl ListError {
    fn into_remote(self, anchor_gone: &str) -> RemoteError {
        match self {
            Self::AnchorNotFound => protocol(anchor_gone),
            Self::Remote(error) => error,
        }
    }
}

fn usize_of(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

impl JmapSession {
    /// The newest `limit` emails matching `filter` (older than `anchor`
    /// when given), with their listing properties, newest first. `limit`
    /// is paged by the server's limits: one request when it fits.
    fn list(
        &mut self,
        filter: &Value,
        anchor: Option<&str>,
        limit: usize,
        want_state: bool,
    ) -> Result<Listing, ListError> {
        self.refresh_session()?;
        let account = self.account();
        let chunk = self.chunk();
        let max_calls = self.session.limits.max_calls;
        let limit = limit.max(1);
        let mut listing = Listing {
            items: Vec::new(),
            email_state: None,
            query_state: String::new(),
            can_calculate_changes: false,
            backfill: Backfill::End,
        };
        let mut anchor = anchor.map(str::to_owned);
        let mut first = true;
        while listing.items.len() < limit {
            let remaining = limit - listing.items.len();
            let mut batch = Batch::new();
            // The email state is read before the query: a change that lands
            // in between shows up in both, never in neither.
            let state_call = (first && want_state).then(|| {
                batch.call(
                    "Email/get",
                    &account,
                    json!({ "ids": [], "properties": ["id"] }),
                )
            });
            let state_call = if max_calls == 1 {
                if let Some(call) = state_call {
                    let reply = self.run(&batch)?;
                    let got: GetResult<serde::de::IgnoredAny> = reply.require(&call)?;
                    listing.email_state = Some(got.state);
                    batch = Batch::new();
                }
                None
            } else {
                state_call
            };
            let query = batch.call(
                "Email/query",
                &account,
                query_args(filter, anchor.as_deref(), remaining),
            );
            // Few enough ids and room for one more call in the same request.
            let inline = (remaining <= chunk && batch.len() < max_calls).then(|| {
                batch.call(
                    "Email/get",
                    &account,
                    json!({
                        "#ids": query.reference("/ids"),
                        "properties": LIST_PROPERTIES,
                    }),
                )
            });
            let reply = self.run(&batch)?;
            let page: QueryResult = match reply.get(&query) {
                Ok(page) => page,
                Err(error) if error.is("anchorNotFound") => return Err(ListError::AnchorNotFound),
                Err(error) => return Err(error.into_remote("Email/query").into()),
            };
            if let Some(call) = &state_call {
                let got: GetResult<serde::de::IgnoredAny> = reply.require(call)?;
                listing.email_state = Some(got.state);
            }
            if first {
                listing.query_state.clone_from(&page.query_state);
                listing.can_calculate_changes = page.can_calculate_changes;
            }
            let docs = match &inline {
                Some(call) => {
                    let ids = || page.ids.clone();
                    self.get_docs(&reply, call, ids)?
                }
                None => self.fetch_docs(&page.ids)?,
            };
            let returned = page.ids.len();
            let docs = in_order(docs, &page.ids);
            // Anchor on the last email still present if the tail of the query
            // page was deleted before its Email/get ran.
            let boundary = docs
                .last()
                .map(|doc| Backfill::After {
                    id: doc.id.clone(),
                    received: doc.received_at.as_deref().and_then(parse_date),
                })
                .or_else(|| {
                    page.ids.last().map(|id| Backfill::After {
                        id: id.clone(),
                        received: None,
                    })
                });
            if let Some(Backfill::After { id, .. }) = &boundary {
                anchor = Some(id.clone());
            }
            listing.items.extend(self.absorb(docs));
            // A full query page may be followed by more, whether the server
            // capped the limit or some of its ids have since disappeared.
            let effective = page
                .limit
                .and_then(|cap| usize::try_from(cap).ok())
                .map_or(remaining, |cap| cap.min(remaining));
            if returned == 0 || returned < effective {
                listing.backfill = Backfill::End;
                break;
            }
            if let Some(boundary) = boundary {
                listing.backfill = boundary;
            }
            first = false;
        }
        Ok(listing)
    }

    /// What changed in `folder` since `state`; the newest `limit` messages
    /// when there is no usable state.
    pub(crate) fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError> {
        let previous = state.and_then(DeltaState::decode);
        if let Some(previous) = &previous
            && let Some(delta) = self.delta(folder, previous, limit)?
        {
            return Ok(delta);
        }
        self.fresh(folder, limit, state.is_some())
    }

    /// The newest `limit` messages of `folder` and the state to continue
    /// from. `reset` tells the engine that what it holds is void.
    fn fresh(&mut self, folder: &str, limit: u32, reset: bool) -> Result<Delta, RemoteError> {
        let filter = email_filter(Some(folder), &SearchCriteria::default());
        let listing = self
            .list(&filter, None, usize_of(limit), true)
            .map_err(|error| error.into_remote("the anchor of a fresh listing is gone"))?;
        let email = listing
            .email_state
            .ok_or_else(|| protocol("the server returned no email state"))?;
        let state = DeltaState {
            email,
            query: listing.can_calculate_changes.then_some(listing.query_state),
            backfill: Some(listing.backfill),
        };
        Ok(Delta {
            upserted: listing.items,
            removed: Vec::new(),
            state: state.encode(),
            more: false,
            reset,
        })
    }

    /// The changes in `folder` since `previous`, normally in one request;
    /// `None` when the server has lost its email history.
    fn delta(
        &mut self,
        folder: &str,
        previous: &DeltaState,
        limit: u32,
    ) -> Result<Option<Delta>, RemoteError> {
        self.refresh_session()?;
        let account = self.account();
        let filter = email_filter(Some(folder), &SearchCriteria::default());
        let max_changes = usize_of(limit).clamp(1, self.chunk());
        let max_calls = self.session.limits.max_calls;
        let mut batch = Batch::new();
        let changes = batch.call(
            "Email/changes",
            &account,
            json!({ "sinceState": previous.email, "maxChanges": max_changes }),
        );
        let get_listed = |batch: &mut Batch, call: &crate::api::CallId, path: &str| {
            batch.call(
                "Email/get",
                &account,
                json!({ "#ids": call.reference(path), "properties": LIST_PROPERTIES }),
            )
        };
        // The folder query saves fetching creations in other folders. Cap
        // its result too: unlike Email/changes, queryChanges cannot page.
        let query_changes = previous
            .query
            .as_ref()
            .filter(|_| max_calls >= 4)
            .map(|query| {
                batch.call(
                    "Email/queryChanges",
                    &account,
                    json!({
                        "filter": filter,
                        "sort": sort(),
                        "sinceQueryState": query,
                        "maxChanges": max_changes,
                        "calculateTotal": false,
                    }),
                )
            });
        let added = query_changes
            .as_ref()
            .map(|call| get_listed(&mut batch, call, "/added/*/id"));
        let created = (query_changes.is_none() && max_calls >= 3)
            .then(|| get_listed(&mut batch, &changes, "/created"));
        let updated =
            (batch.len() < max_calls).then(|| get_listed(&mut batch, &changes, "/updated"));
        let reply = self.run(&batch)?;

        let changed: ChangesResult = match reply.get(&changes) {
            Ok(changed) => changed,
            Err(error) if error.is("cannotCalculateChanges") => return Ok(None),
            Err(error) => return Err(error.into_remote("Email/changes")),
        };
        let query_changed = match &query_changes {
            Some(call) => match reply.get::<QueryChangesResult>(call) {
                Ok(result) => Some(result),
                Err(error) if gone(&error) => None,
                Err(error) => return Err(error.into_remote("Email/queryChanges")),
            },
            None => None,
        };

        let mut docs: Vec<EmailDoc> = Vec::new();
        if let (Some(call), Some(result)) = (&added, &query_changed) {
            let ids = || result.added.iter().map(|item| item.id.clone()).collect();
            docs.extend(self.get_docs(&reply, call, ids)?);
        }
        if query_changed.is_none() {
            // The email state is still valid. Finish this page without the
            // query optimization, and keep paging its object changes.
            docs.extend(match &created {
                Some(call) => self.get_docs(&reply, call, || changed.created.clone())?,
                None => self.fetch_docs(&changed.created)?,
            });
        }
        docs.extend(match &updated {
            Some(call) => self.get_docs(&reply, call, || changed.updated.clone())?,
            None => self.fetch_docs(&changed.updated)?,
        });

        let mut removed: Vec<String> = Vec::new();
        let mut upserted_docs: Vec<EmailDoc> = Vec::new();
        let mut kept: HashSet<String> = HashSet::new();
        let mut seen: HashSet<String> = HashSet::new();
        for doc in docs {
            if !seen.insert(doc.id.clone()) {
                continue;
            }
            if doc.in_folder(folder) {
                kept.insert(doc.id.clone());
                upserted_docs.push(doc);
            } else if query_changed.is_none() {
                // Without a folder query nothing else says the email left.
                removed.push(doc.id);
            }
        }
        let query = match query_changed {
            Some(result) => {
                removed.extend(result.removed.into_iter().filter(|id| !kept.contains(id)));
                Some(result.new_query_state)
            }
            None => {
                removed.extend(changed.destroyed);
                None
            }
        };
        let state = DeltaState {
            email: changed.new_state,
            query,
            backfill: previous.backfill.clone(),
        };
        Ok(Some(Delta {
            upserted: self.absorb(upserted_docs),
            removed,
            state: state.encode(),
            more: changed.has_more_changes,
            reset: false,
        }))
    }

    /// Up to `count` messages of `folder` older than message `oldest`,
    /// newest first.
    pub(crate) fn older(
        &mut self,
        folder: &str,
        boundary: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        let mut checkpoint = DeltaState::decode(boundary).filter(|state| state.backfill.is_some());
        let (oldest, received) = match checkpoint
            .as_ref()
            .and_then(|state| state.backfill.as_ref())
        {
            Some(Backfill::After { id, received }) if count > 0 => (id.as_str(), *received),
            Some(_) => {
                return Ok(BackfillPage {
                    items: Vec::new(),
                    state: Some(boundary.to_owned()),
                });
            }
            None if count == 0 => {
                return Ok(BackfillPage {
                    items: Vec::new(),
                    state: None,
                });
            }
            None => (boundary, None),
        };
        let filter = email_filter(Some(folder), &SearchCriteria::default());
        let limit = usize_of(count);
        let listing = match self.list(&filter, Some(oldest), limit, false) {
            Ok(listing) => listing,
            Err(ListError::Remote(error)) => return Err(error),
            Err(ListError::AnchorNotFound) => {
                // The anchor left the folder. Revisit its arrival second,
                // including ties, rather than skipping potentially unseen ids.
                let received = match received {
                    Some(received) => Some(received),
                    None => self.received_at(oldest)?,
                };
                let Some(received) = received else {
                    return Err(protocol(format!(
                        "message {oldest} is gone, so what is older than it is unknown"
                    )));
                };
                let filter = json!({
                    "operator": "AND",
                    "conditions": [filter, { "before": format_utc(received.saturating_add(1)) }],
                });
                self.list(&filter, None, limit, false).map_err(|error| {
                    error.into_remote("the server lost an anchor it was not given")
                })?
            }
        };
        let state = checkpoint.as_mut().map(|state| {
            state.backfill = Some(listing.backfill);
            state.encode()
        });
        Ok(BackfillPage {
            items: listing.items,
            state,
        })
    }

    /// Every email of thread `id`, in whatever mailboxes: `Thread/get` names
    /// them, `Email/get` reads them by back reference, in one request.
    pub(crate) fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ThreadDoc {
            #[serde(default)]
            email_ids: Vec<String>,
        }
        let account = self.account();
        let mut batch = Batch::new();
        let threads = batch.call("Thread/get", &account, json!({ "ids": [id] }));
        let emails = batch.call(
            "Email/get",
            &account,
            json!({
                "#ids": threads.reference("/list/*/emailIds"),
                "properties": LIST_PROPERTIES,
            }),
        );
        let reply = self.run(&batch)?;
        let found: GetResult<ThreadDoc> = reply.require(&threads)?;
        let ids = || {
            found
                .list
                .iter()
                .flat_map(|thread| thread.email_ids.iter().cloned())
                .collect()
        };
        let docs = self.get_docs(&reply, &emails, ids)?;
        Ok(self.absorb(docs))
    }

    /// When the server received email `id`; `None` when it is gone.
    fn received_at(&mut self, id: &str) -> Result<Option<i64>, RemoteError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Received {
            #[serde(default)]
            received_at: Option<String>,
        }
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "Email/get",
            &account,
            json!({ "ids": [id], "properties": ["receivedAt"] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<Received> = reply.require(&get)?;
        Ok(got
            .list
            .into_iter()
            .next()
            .and_then(|email| email.received_at)
            .as_deref()
            .and_then(parse_date))
    }

    /// The newest `limit` messages matching `criteria`, in `folder` or the
    /// whole account.
    pub(crate) fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        let filter = self.search_filter(folder, criteria)?;
        let listing = self
            .list(&filter, None, usize_of(limit), false)
            .map_err(|error| error.into_remote("the server lost an anchor it was not given"))?;
        Ok(listing.items)
    }

    /// The filter of a search: `criteria` in `folder`. A search of the
    /// whole account leaves out the Trash and Junk mailboxes, as the person
    /// does not look for mail there unless they open them.
    pub(crate) fn search_filter(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
    ) -> Result<Value, RemoteError> {
        let filter = email_filter(folder, criteria);
        if folder.is_some() {
            return Ok(filter);
        }
        Ok(outside(filter, &self.discarded_folders()?))
    }

    /// The ids of the unread emails of mailbox `folder` that arrived before
    /// `before` (Unix seconds), without fetching them: a query alone, paged
    /// as far as the server's query limit asks.
    pub(crate) fn unread_ids(
        &mut self,
        folder: &str,
        before: i64,
    ) -> Result<Vec<String>, RemoteError> {
        let account = self.account();
        let filter = json!({
            "operator": "AND",
            "conditions": [
                { "inMailbox": folder },
                { "notKeyword": "$seen" },
                { "before": format_utc(before) },
            ],
        });
        let asked = u64::try_from(UNREAD_PAGE).unwrap_or(u64::MAX);
        let mut ids: Vec<String> = Vec::new();
        loop {
            let mut batch = Batch::new();
            let call = batch.call(
                "Email/query",
                &account,
                json!({
                    "filter": filter,
                    "sort": sort(),
                    "position": ids.len(),
                    "limit": UNREAD_PAGE,
                    "calculateTotal": false,
                }),
            );
            let reply = self.run(&batch)?;
            let page: QueryResult = reply.require(&call)?;
            let returned = page.ids.len();
            ids.extend(page.ids);
            // A page as long as asked, or as long as the server's cap, may
            // be followed by more.
            let capped = page
                .limit
                .is_some_and(|cap| cap < asked && usize::try_from(cap) == Ok(returned));
            if returned == 0 || !(capped || returned >= UNREAD_PAGE) {
                return Ok(ids);
            }
        }
    }

    /// The raw message `id`; `None` when it is gone.
    pub(crate) fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let cached = self.cached_blob(id);
        let blob = match &cached {
            Some(blob) => blob.clone(),
            None => match self.lookup_blob(id)? {
                Some(blob) => blob,
                None => return Ok(None),
            },
        };
        match self.download(&blob, "message.eml", "message/rfc822")? {
            Some(bytes) => Ok(Some(bytes)),
            None if cached.is_some() => {
                // The remembered blob id may predate a change of the
                // message's content: ask the server again.
                self.forget_blob(id);
                match self.lookup_blob(id)? {
                    Some(blob) => self.download(&blob, "message.eml", "message/rfc822"),
                    None => Ok(None),
                }
            }
            None => Ok(None),
        }
    }

    /// Structured message body without downloading attachment blobs.
    pub(crate) fn fetch_body(
        &mut self,
        id: &str,
        message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "Email/get",
            &account,
            json!({
                "ids": [id],
                "properties": BODY_PROPERTIES,
                "fetchTextBodyValues": true,
                "fetchHTMLBodyValues": true,
                "maxBodyValueBytes": 2_097_152,
            }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<EmailBodyDoc> = reply.require(&get)?;
        Ok(got
            .list
            .into_iter()
            .find(|doc| doc.id == id)
            .and_then(|doc| doc.into_body(message)))
    }
    /// The decoded content of the part held by blob `part`.
    pub(crate) fn download_part(&mut self, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        self.download(part, "attachment", "application/octet-stream")
    }

    /// At most `length` bytes of the part held by blob `part`, from
    /// `offset`; the server is asked for just that range.
    pub(crate) fn download_part_range(
        &mut self,
        part: &str,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        let url = self.download_url(part, "attachment", "application/octet-stream");
        self.http.download_range(&url, offset, length)
    }

    /// The blob of email `id`; `None` when the email is gone.
    pub(crate) fn lookup_blob(&mut self, id: &str) -> Result<Option<String>, RemoteError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Blob {
            #[serde(default)]
            blob_id: Option<String>,
        }
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "Email/get",
            &account,
            json!({ "ids": [id], "properties": ["blobId"] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<Blob> = reply.require(&get)?;
        let blob = got.list.into_iter().next().and_then(|email| email.blob_id);
        if let Some(blob) = &blob {
            self.remember_blob(id, blob);
        }
        Ok(blob)
    }

    /// Downloads blob `blob`; `None` when the server has none by that id.
    pub(crate) fn download(
        &mut self,
        blob: &str,
        name: &str,
        content_type: &str,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        let url = self.download_url(blob, name, content_type);
        self.http.download(&url)
    }

    /// The URL of blob `blob` (RFC 8620 §6.2).
    fn download_url(&self, blob: &str, name: &str, content_type: &str) -> String {
        expand(
            &self.session.download_url,
            &[
                ("accountId", self.session.account_id.as_str()),
                ("blobId", blob),
                ("name", name),
                ("type", content_type),
            ],
        )
    }

    /// The account's quotas that count mail.
    pub(crate) fn quotas(&mut self) -> Result<Vec<Quota>, RemoteError> {
        if !self.session.quota {
            return Err(unsupported("the server has no quota support"));
        }
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call("Quota/get", &account, json!({ "ids": null }));
        let reply = self.run(&batch)?;
        let got: GetResult<QuotaDoc> = reply.require(&get)?;
        Ok(got
            .list
            .into_iter()
            .filter(|quota| quota.types.is_empty() || quota.types.iter().any(|ty| ty == "Mail"))
            .filter_map(|quota| {
                let resource = match quota.resource_type.as_str() {
                    "octets" => QuotaResource::Storage,
                    "count" => QuotaResource::Messages,
                    _ => return None,
                };
                Some(Quota {
                    root: quota.id,
                    resource,
                    used: quota.used,
                    limit: quota.hard_limit,
                })
            })
            .collect())
    }
}

/// The arguments of an `Email/query` for the newest `limit` emails
/// matching `filter`, after `anchor` when given.
fn query_args(filter: &Value, anchor: Option<&str>, limit: usize) -> Value {
    let mut args = json!({
        "filter": filter,
        "sort": sort(),
        "limit": limit,
        "calculateTotal": false,
    });
    if let (Some(anchor), Some(map)) = (anchor, args.as_object_mut()) {
        map.insert("anchor".to_owned(), Value::String(anchor.to_owned()));
        map.insert("anchorOffset".to_owned(), Value::from(1));
    }
    args
}

/// How many ids one unread listing asks for.
const UNREAD_PAGE: usize = 500;

/// `docs` in the order of `ids`, without ids that have no email.
fn in_order(docs: Vec<EmailDoc>, ids: &[String]) -> Vec<EmailDoc> {
    let mut by_id: HashMap<String, EmailDoc> =
        docs.into_iter().map(|doc| (doc.id.clone(), doc)).collect();
    ids.iter().filter_map(|id| by_id.remove(id)).collect()
}

/// Whether a query-changes failure means the old query state is of no use.
fn gone(error: &CallError) -> bool {
    [
        "cannotCalculateChanges",
        "tooManyChanges",
        "unsupportedFilter",
        "unsupportedSort",
        "unknownMethod",
    ]
    .iter()
    .any(|kind| error.is(kind))
}
