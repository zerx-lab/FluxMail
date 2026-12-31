//! Reading: folders, listings, deltas, search, bodies and quotas.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{
    ArchivePage, ArchivedFiles, BackfillPage, Delta, Lookup, RemoteError, RemoteItem, parse,
};
use fluxmail_proto::{Invitation, MessageBody, MessageId, Quota, QuotaResource, SearchCriteria};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::ChangesResult;
use crate::api::{
    Batch, CallError, GetResult, QueryChangesResult, QueryResult, nullable, protocol, unsupported,
};
use crate::client::JmapSession;
use crate::email::{
    BODY_PROPERTIES, EmailBodyDoc, EmailDoc, EmailFilesDoc, LIST_PROPERTIES, QuotaDoc,
};
use crate::email::{format_utc, parse_date};
use crate::filter::{email_filter, outside, sort};
use crate::session::expand;
use crate::state::{Backfill, DeltaState, Members};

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

/// Where a page of a listing starts.
enum Cursor {
    /// At the newest email.
    Newest,
    /// Right after an email (`anchor`).
    After { id: String, received: Option<i64> },
    /// For a server without `anchor`, and for an anchor that left the
    /// folder: among the emails received no later than email `id` was, from
    /// `position` on.
    Until {
        id: String,
        received: i64,
        position: usize,
        /// Email `id` may still be in the folder: what comes down to it was
        /// listed before.
        sought: bool,
    },
}

/// What a folder's query returned to track the folder from there on.
#[derive(Default)]
struct Baseline {
    /// The query's state, when the server says it can calculate changes.
    query: Option<String>,
    members: Option<Members>,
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
    /// The newest `limit` emails matching `filter` from `cursor` on, with
    /// their listing properties, newest first. `limit` is paged by the
    /// server's limits: one request when it fits.
    fn list(
        &mut self,
        filter: &Value,
        mut cursor: Cursor,
        limit: usize,
        want_state: bool,
        waiting: &dyn Fn() -> bool,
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
        // The emails of a sought email's second, which may precede it.
        let mut ties: Vec<EmailDoc> = Vec::new();
        let mut first = true;
        while listing.items.len() < limit && waiting() {
            if let Cursor::After { id, received } = &cursor
                && self.anchor_refused
            {
                let (id, received) = (id.clone(), *received);
                cursor = self.until(&id, received, true)?;
            }
            let remaining = limit - listing.items.len();
            let (args, asked) = match &cursor {
                Cursor::Newest => (query_args(filter, None, remaining), remaining),
                Cursor::After { id, .. } => (query_args(filter, Some(id), remaining), remaining),
                Cursor::Until {
                    received,
                    position,
                    sought,
                    ..
                } => {
                    // Room for the sought email itself.
                    let asked = remaining.saturating_add(usize::from(*sought));
                    let mut args = query_args(&no_later_than(filter, *received), None, asked);
                    if let Some(map) = args.as_object_mut()
                        && *position > 0
                    {
                        map.insert("position".to_owned(), Value::from(*position));
                    }
                    (args, asked)
                }
            };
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
            let query = batch.call("Email/query", &account, args);
            // Few enough ids and room for one more call in the same request.
            let inline = (asked <= chunk && batch.len() < max_calls).then(|| {
                batch.call(
                    "Email/get",
                    &account,
                    json!({
                        "#ids": query.reference("/ids"),
                        "properties": LIST_PROPERTIES,
                    }),
                )
            });
            if !waiting() {
                break;
            }
            let reply = self.run(&batch)?;
            if !waiting() {
                break;
            }
            let page: QueryResult = match reply.get(&query) {
                Ok(page) => page,
                Err(error) if error.is("anchorNotFound") => return Err(ListError::AnchorNotFound),
                Err(error) => {
                    if matches!(cursor, Cursor::After { .. })
                        && self.refuses_anchor(&error, filter)?
                    {
                        continue;
                    }
                    return Err(error.into_remote("Email/query").into());
                }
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
            first = false;
            let is_last = page.is_last(asked);
            let mut docs = in_order(docs, &page.ids);
            if let Cursor::Until {
                id,
                received,
                position,
                sought,
            } = &mut cursor
            {
                *position = position.saturating_add(page.ids.len());
                if *sought {
                    if let Some(at) = docs.iter().position(|doc| doc.id == *id) {
                        docs.drain(..=at);
                        ties.clear();
                    } else if !is_last
                        && docs
                            .iter()
                            .all(|doc| doc.received().is_none_or(|at| at >= *received))
                    {
                        ties.append(&mut docs);
                        continue;
                    } else {
                        // It left the folder: its second is listed again
                        // rather than an email of it skipped.
                        docs.splice(0..0, ties.drain(..));
                    }
                    *sought = false;
                }
            }
            // Anchor on the last email still present if the tail of the query
            // page was deleted before its Email/get ran. A page by date with
            // nothing new goes on by position.
            let boundary = match docs.last() {
                Some(doc) => Some((doc.id.clone(), doc.received())),
                None if matches!(cursor, Cursor::Until { .. }) => None,
                None => page.ids.last().map(|id| (id.clone(), None)),
            };
            listing.items.extend(self.absorb(docs));
            // Judged by the query's ids: some may have disappeared since.
            if is_last {
                listing.backfill = Backfill::End;
                break;
            }
            if let Some((id, received)) = boundary {
                listing.backfill = Backfill::After {
                    id: id.clone(),
                    received,
                };
                cursor = Cursor::After { id, received };
            }
        }
        Ok(listing)
    }

    /// The cursor that goes on after email `id` by the second it was received
    /// in, `received` when known.
    fn until(
        &mut self,
        id: &str,
        received: Option<i64>,
        sought: bool,
    ) -> Result<Cursor, RemoteError> {
        let received = match received {
            Some(received) => Some(received),
            None => self.received_at(id)?,
        };
        let Some(received) = received else {
            return Err(protocol(format!(
                "message {id} is gone, so what is older than it is unknown"
            )));
        };
        Ok(Cursor::Until {
            id: id.to_owned(),
            received,
            position: 0,
            sought,
        })
    }

    /// Whether `error`, the answer to a query of `filter` with an `anchor`,
    /// refuses the anchor as such, as Apache James does with
    /// `invalidArguments`: the same query without one then goes through.
    /// Remembered for the session.
    fn refuses_anchor(&mut self, error: &CallError, filter: &Value) -> Result<bool, RemoteError> {
        if !error.is("invalidArguments") {
            return Ok(false);
        }
        let account = self.account();
        let mut batch = Batch::new();
        let probe = batch.call("Email/query", &account, query_args(filter, None, 1));
        let reply = self.run(&batch)?;
        self.anchor_refused = reply.get::<QueryResult>(&probe).is_ok();
        Ok(self.anchor_refused)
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
            .list(&filter, Cursor::Newest, usize_of(limit), true, &|| true)
            .map_err(|error| error.into_remote("the anchor of a fresh listing is gone"))?;
        let email = listing
            .email_state
            .ok_or_else(|| protocol("the server returned no email state"))?;
        let query = (listing.can_calculate_changes && self.asks_query_changes())
            .then_some(listing.query_state);
        // The listing names every member only when it reached the end; the
        // next delta queries for them otherwise.
        let members = if query.is_none() && listing.backfill == Backfill::End {
            Members::new(listing.items.iter().map(|item| item.id.as_str()), None)
        } else {
            None
        };
        let state = DeltaState {
            email,
            query,
            members,
            paging: false,
            backfill: Some(listing.backfill),
        };
        Ok(Delta {
            upserted: listing.items,
            state: state.encode(),
            reset,
            ..Delta::default()
        })
    }

    /// Whether a delta request has room for `Email/queryChanges`.
    fn asks_query_changes(&self) -> bool {
        self.session.limits.max_calls >= 4
    }

    /// Queries the folder that `filter` names for a new baseline.
    fn baseline(&mut self, filter: &Value) -> Result<Baseline, RemoteError> {
        let account = self.account();
        let mut query = None;
        let mut ids: Vec<String> = Vec::new();
        let whole = loop {
            let remaining = Members::BASELINE.saturating_sub(ids.len());
            // Without `anchor` only the newest page is read: the floor stands
            // for the rest.
            if remaining == 0 || (self.anchor_refused && !ids.is_empty()) {
                break false;
            }
            let mut batch = Batch::new();
            let call = batch.call(
                "Email/query",
                &account,
                query_args(filter, ids.last().map(String::as_str), remaining),
            );
            let reply = self.run(&batch)?;
            let page: QueryResult = match reply.get(&call) {
                Ok(page) => page,
                // The email to continue after just left the folder: the next
                // delta tries again.
                Err(error) if error.is("anchorNotFound") => {
                    return Ok(Baseline {
                        query,
                        members: None,
                    });
                }
                Err(error) => {
                    if !ids.is_empty() && self.refuses_anchor(&error, filter)? {
                        break false;
                    }
                    return Err(error.into_remote("Email/query"));
                }
            };
            let is_last = page.is_last(remaining);
            if ids.is_empty() && page.can_calculate_changes && self.asks_query_changes() {
                query = Some(page.query_state);
            }
            ids.extend(page.ids);
            if is_last {
                break true;
            }
        };
        let floor = match ids.last() {
            Some(oldest) if !whole => self.received_at(oldest)?,
            _ => None,
        };
        let members = if whole || floor.is_some() {
            Members::new(ids.iter().map(String::as_str), floor)
        } else {
            None
        };
        Ok(Baseline { query, members })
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
        // Asked before the email changes, so that these cover all that
        // happened up to the new baseline. That holds only for their last
        // page: while there are more, a query would be in vain.
        let baseline = if previous.query.is_none() && previous.members.is_none() && !previous.paging
        {
            self.baseline(&filter)?
        } else {
            Baseline::default()
        };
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
            .filter(|_| self.asks_query_changes())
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
        let mut too_many = false;
        let query_changed = match &query_changes {
            Some(call) => match reply.get::<QueryChangesResult>(call) {
                Ok(result) => Some(result),
                Err(error) if gone(&error) => {
                    too_many = error.is("tooManyChanges");
                    None
                }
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
        let arrived: Vec<String> = match &query_changed {
            Some(result) => {
                // A server that cannot tell whether a changed email was in
                // the folder before lists it as removed and added again.
                let before: HashSet<&String> = result.removed.iter().collect();
                result
                    .added
                    .iter()
                    .map(|item| &item.id)
                    .filter(|id| !before.contains(id) || changed.created.contains(id))
                    .filter(|id| kept.contains(*id))
                    .cloned()
                    .collect()
            }
            None => {
                let created: HashSet<&String> = changed.created.iter().collect();
                upserted_docs
                    .iter()
                    .filter(|doc| {
                        created.contains(&doc.id) || previous.came(&doc.id, doc.received())
                    })
                    .map(|doc| doc.id.clone())
                    .collect()
            }
        };
        let (query, members) = match query_changed {
            Some(result) => {
                removed.extend(result.removed.into_iter().filter(|id| !kept.contains(id)));
                // The server does calculate them: the members are not needed.
                (Some(result.new_query_state), None)
            }
            None => {
                removed.extend(changed.destroyed);
                let (query, members) = if too_many {
                    // It can, though not from that far back: a new query
                    // state will do.
                    (None, None)
                } else if changed.has_more_changes {
                    (None, previous.members.clone())
                } else {
                    // A new query state is kept along with the members until
                    // the server has proved that it is of use.
                    let members = previous.members.clone().or(baseline.members);
                    (baseline.query, members)
                };
                let members = members.and_then(|members| {
                    members.updated(
                        kept.iter().map(String::as_str),
                        removed.iter().map(String::as_str),
                    )
                });
                (query, members)
            }
        };
        let state = DeltaState {
            email: changed.new_state,
            query,
            members,
            paging: changed.has_more_changes,
            backfill: previous.backfill.clone(),
        };
        Ok(Some(Delta {
            upserted: self.absorb(upserted_docs),
            arrived,
            removed,
            state: state.encode(),
            more: changed.has_more_changes,
            ..Delta::default()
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
        let after = Cursor::After {
            id: oldest.to_owned(),
            received,
        };
        let listing = match self.list(&filter, after, limit, false, &|| true) {
            Ok(listing) => listing,
            Err(ListError::Remote(error)) => return Err(error),
            Err(ListError::AnchorNotFound) => {
                // The anchor left the folder. Revisit its arrival second,
                // including ties, rather than skipping potentially unseen ids.
                let from = self.until(oldest, received, false)?;
                self.list(&filter, from, limit, false, &|| true)
                    .map_err(|error| {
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

    /// Each of the emails `ids`, in their order, as `folder` lists it; `None`
    /// for one that is gone or not there.
    pub(crate) fn items(&mut self, folder: &str, ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Found {
            #[serde(default, deserialize_with = "nullable")]
            list: Vec<EmailDoc>,
            #[serde(default, deserialize_with = "nullable")]
            not_found: Vec<String>,
        }
        let account = self.account();
        let mut answers = Vec::with_capacity(ids.len());
        for ids in ids.chunks(self.chunk()) {
            let mut batch = Batch::new();
            let get = batch.call(
                "Email/get",
                &account,
                json!({ "ids": ids, "properties": LIST_PROPERTIES }),
            );
            let reply = self.run(&batch)?;
            let mut found: Found = reply.require(&get)?;
            for &id in ids {
                let place = found.list.iter().position(|doc| doc.id == id);
                answers.push(if let Some(place) = place {
                    let doc = found.list.swap_remove(place);
                    let listed = doc.in_folder(folder).then_some(doc);
                    Ok(self.absorb(listed.into_iter().collect()).pop())
                } else if found.not_found.iter().any(|gone| gone == id) {
                    Ok(None)
                } else {
                    Err(protocol(format!("the server left out message {id}")))
                });
            }
        }
        Ok(answers)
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
        self.search_while(folder, criteria, limit, &|| true)
    }

    pub(crate) fn search_while(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        if !waiting() {
            return Ok(Vec::new());
        }
        let filter = self.search_filter(folder, criteria)?;
        let listing = self
            .list(&filter, Cursor::Newest, usize_of(limit), false, waiting)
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

    /// How many emails of mailbox `folder` have attachments, counted by id:
    /// a server may refuse to calculate a total.
    pub(crate) fn count_with_files(&mut self, folder: &str) -> Result<u32, RemoteError> {
        let account = self.account();
        let filter = json!({
            "operator": "AND",
            "conditions": [{ "inMailbox": folder }, { "hasAttachment": true }],
        });
        let ids = self.query_all("Email/query", &account, &filter, &sort())?;
        Ok(u32::try_from(ids.len()).unwrap_or(u32::MAX))
    }

    /// A page of emails with attachments; those are listed without their
    /// content.
    pub(crate) fn files_page(
        &mut self,
        folder: &str,
        until: Option<i64>,
        skip: u32,
        count: u32,
    ) -> Result<ArchivePage, RemoteError> {
        let criteria = SearchCriteria {
            has_attachments: Some(true),
            before: until.map(|until| until.saturating_add(1)),
            ..SearchCriteria::default()
        };
        let wanted = skip.saturating_add(count);
        let mut items = self.search(Some(folder), &criteria, wanted)?;
        let more = u32::try_from(items.len()).is_ok_and(|read| read >= wanted);
        items.drain(..usize_of(skip).min(items.len()));
        if items.is_empty() {
            return Ok(ArchivePage::default());
        }
        let oldest = ArchivePage::oldest_of(items.iter().filter_map(|item| item.received));
        let account = self.account();
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        let mut batch = Batch::new();
        let get = batch.call(
            "Email/get",
            &account,
            json!({
                "ids": ids,
                "properties": ["id", "attachments"],
                "bodyProperties": ["blobId", "size", "name", "type", "disposition", "cid"],
            }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<EmailFilesDoc> = reply.require(&get)?;
        let mut files: HashMap<_, _> = got
            .list
            .iter()
            .map(|email| (email.id.as_str(), email.files()))
            .collect();
        let messages = items
            .into_iter()
            .map(|item| {
                let files = files.remove(item.id.as_str())?;
                Some(ArchivedFiles::of(item, files))
            })
            .collect();
        Ok(ArchivePage {
            messages,
            more,
            oldest,
        })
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
        self.query_all("Email/query", &account, &filter, &sort())
    }

    /// The ids of the emails of mailbox `folder` that match `criteria`,
    /// without fetching them.
    pub(crate) fn matching_ids(
        &mut self,
        folder: &str,
        criteria: &SearchCriteria,
    ) -> Result<Vec<String>, RemoteError> {
        let account = self.account();
        let filter = email_filter(Some(folder), criteria);
        self.query_all("Email/query", &account, &filter, &sort())
    }

    /// The ids of everything the query `method` finds, paged as far as the
    /// server's query limit asks. A server without that query or filter is
    /// an [`Unsupported`](fluxmail_engine::RemoteErrorKind::Unsupported)
    /// error.
    pub(crate) fn query_all(
        &mut self,
        method: &'static str,
        account: &str,
        filter: &Value,
        sort: &Value,
    ) -> Result<Vec<String>, RemoteError> {
        let mut ids: Vec<String> = Vec::new();
        loop {
            let page = self.query_page(method, account, filter, sort, ids.len())?;
            let last = page.is_last(QUERY_PAGE);
            ids.extend(page.ids);
            if last {
                return Ok(ids);
            }
        }
    }

    /// Up to [`QUERY_PAGE`] results of the query `method`, from `position`
    /// on; errors as [`query_all`](Self::query_all) reports them.
    pub(crate) fn query_page(
        &mut self,
        method: &'static str,
        account: &str,
        filter: &Value,
        sort: &Value,
        position: usize,
    ) -> Result<QueryResult, RemoteError> {
        let mut batch = Batch::new();
        let call = batch.call(
            method,
            account,
            json!({
                "filter": filter,
                "sort": sort,
                "position": position,
                "limit": QUERY_PAGE,
                "calculateTotal": false,
            }),
        );
        let reply = self.run(&batch)?;
        reply.get(&call).map_err(|error| {
            let lacking = error.is("unsupportedFilter") || error.is("unknownMethod");
            let error = error.into_remote(method);
            if lacking {
                unsupported(error.message)
            } else {
                error
            }
        })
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

    /// Structured message body without downloading attachment blobs, except
    /// for the calendar of an invitation.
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
        let Some(doc) = got.list.into_iter().find(|doc| doc.id == id) else {
            return Ok(None);
        };
        let calendars = doc.calendar_blobs();
        let Some(mut body) = doc.into_body(message) else {
            return Ok(None);
        };
        body.invitation = self.invitation(&calendars)?.map(Box::new);
        Ok(Some(body))
    }

    /// The event of the first of the calendars `blobs` that holds one.
    fn invitation(&mut self, blobs: &[String]) -> Result<Option<Invitation>, RemoteError> {
        for blob in blobs {
            let Some(calendar) = self.download(blob, "invite.ics", "text/calendar")? else {
                continue;
            };
            // A blob is a part's content without its headers; the engine
            // reads calendars as parts of a message.
            let mut part = b"Content-Type: text/calendar\r\n\r\n".to_vec();
            part.extend_from_slice(&calendar);
            if let Some(invitation) = parse::invitation(&part) {
                return Ok(Some(invitation));
            }
        }
        Ok(None)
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

/// `filter` narrowed to the emails received up to the second `received`.
fn no_later_than(filter: &Value, received: i64) -> Value {
    let before = json!({ "before": format_utc(received.saturating_add(1)) });
    if filter.is_null() {
        before
    } else {
        json!({ "operator": "AND", "conditions": [filter, before] })
    }
}

/// How many ids one page of a whole listing asks for.
pub(crate) const QUERY_PAGE: usize = 500;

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
