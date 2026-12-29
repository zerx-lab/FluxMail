//! One signed-in JMAP connection: the session resource, the request
//! runner and the helpers every operation shares.

use std::collections::HashMap;
use std::sync::Arc;

use fluxmail_engine::{RemoteError, RemoteItem};

use crate::api::{Batch, CallId, GetResult, Reply, protocol, unsent, unsettled};
use crate::email::{EmailDoc, IdentityDoc, LIST_PROPERTIES};
use crate::folders::Mailboxes;
use crate::gate::Gates;
use crate::http::Http;
use crate::identities::Identities;
use crate::push::{Push, Resume};
use crate::session::Session;

/// The most ids one `/get` is asked for, whatever the server allows: keeps
/// answers to a few MiB.
pub(crate) const GET_CHUNK: usize = 500;

/// Email ids whose blob ids are remembered; the cache starts over when full.
const BLOB_CACHE: usize = 4096;

/// What sending needs to know about the account, fetched once.
#[derive(Debug)]
pub(crate) struct SubmitContext {
    pub(crate) identities: Vec<IdentityDoc>,
    /// The drafts mailbox, where a message waits while it is submitted.
    pub(crate) drafts: Option<String>,
}

/// A JMAP account's connection.
pub(crate) struct JmapSession {
    pub(crate) http: Http,
    session_url: String,
    /// The mail account the settings name; the primary one when `None`.
    wanted: Option<String>,
    pub(crate) session: Session,
    /// The places the server leaves this account for requests and uploads,
    /// shared with its other sessions.
    pub(crate) gates: Arc<Gates>,
    /// The server's session state changed: fetch the resource again before
    /// the next call.
    stale: bool,
    /// The server refused the `anchor` of an `Email/query`: listings go on
    /// by date instead.
    pub(crate) anchor_refused: bool,
    /// Blob ids of the emails listed, so that a download needs no lookup.
    blobs: HashMap<String, String>,
    pub(crate) submit: Option<SubmitContext>,
    pub(crate) push: Option<Push>,
    /// What push connections heard, so that the next one resumes from it.
    pub(crate) resume: Arc<Resume>,
    /// The account's mailboxes as of the state `Mailbox/changes` continues
    /// from.
    pub(crate) mailboxes: Option<Mailboxes>,
    /// The account's identities as of the state `Identity/changes` continues
    /// from.
    pub(crate) identities: Option<Identities>,
}

impl JmapSession {
    pub(crate) fn new(
        http: Http,
        session_url: String,
        session: Session,
        wanted: Option<String>,
        gates: Arc<Gates>,
    ) -> Self {
        Self {
            http,
            session_url,
            wanted,
            session,
            gates,
            stale: false,
            anchor_refused: false,
            blobs: HashMap::new(),
            submit: None,
            push: None,
            resume: Arc::default(),
            mailboxes: None,
            identities: None,
        }
    }

    /// The mail account's id.
    pub(crate) fn account(&self) -> String {
        self.session.account_id.clone()
    }

    /// How many ids one `/get` call carries.
    pub(crate) fn chunk(&self) -> usize {
        self.session.limits.max_get.min(GET_CHUNK)
    }

    /// Fetches the session resource again when the server reports a new state.
    pub(crate) fn refresh_session(&mut self) -> Result<(), RemoteError> {
        if self.stale {
            let refreshed = Session::fetch(&self.http, &self.session_url, self.wanted.as_deref())?;
            if refreshed.account_id != self.session.account_id {
                self.submit = None;
                self.mailboxes = None;
                self.identities = None;
                self.push = None;
                self.resume = Arc::default();
            }
            self.gates.adopt(&refreshed.limits);
            self.session = refreshed;
            self.stale = false;
        }
        Ok(())
    }

    /// Sends `batch` as one request.
    pub(crate) fn run(&mut self, batch: &Batch) -> Result<Reply, RemoteError> {
        let body = self.prepare(batch)?;
        let bytes = {
            let _place = self.gates.requests.enter(|| self.http.interrupted())?;
            self.http.post_json(&self.session.api_url, &body)?
        };
        self.read_reply(&bytes)
    }

    /// Like [`run`](Self::run), for a request that sends a message: once it
    /// is posted, a lost connection or an answer that cannot be read leaves
    /// it open whether the message went out. A failure before that does not.
    pub(crate) fn run_sending(&mut self, batch: &Batch) -> Result<Reply, RemoteError> {
        let body = self.prepare(batch).map_err(unsent)?;
        let bytes = {
            let _place = self
                .gates
                .requests
                .enter(|| self.http.interrupted())
                .map_err(unsent)?;
            self.http.post_json(&self.session.api_url, &body)?
        };
        self.read_reply(&bytes)
            .map_err(|error| unsettled(error.message))
    }

    /// The body that posts `batch`, within the limits of the current session.
    fn prepare(&mut self, batch: &Batch) -> Result<Vec<u8>, RemoteError> {
        self.refresh_session()?;
        let limit = self.session.limits.max_calls;
        if batch.len() > limit {
            return Err(protocol(format!(
                "a request of {} calls exceeds the server's limit of {limit}",
                batch.len()
            )));
        }
        let body = batch.encode()?;
        if let Some(max) = self.session.limits.max_request
            && u64::try_from(body.len()).is_ok_and(|size| size > max)
        {
            return Err(protocol(format!(
                "a request of {} bytes exceeds the server's limit of {max}",
                body.len()
            )));
        }
        Ok(body)
    }

    fn read_reply(&mut self, bytes: &[u8]) -> Result<Reply, RemoteError> {
        let reply = Reply::parse(bytes)?;
        if reply
            .session_state
            .as_ref()
            .is_some_and(|state| *state != self.session.state)
        {
            self.stale = true;
        }
        Ok(reply)
    }

    /// The emails `ids`, in that order; ones the server does not have are
    /// left out. As few requests as the server's limits allow.
    pub(crate) fn fetch_docs(&mut self, ids: &[String]) -> Result<Vec<EmailDoc>, RemoteError> {
        self.fetch_properties(ids, &LIST_PROPERTIES)
    }

    /// [`fetch_docs`](Self::fetch_docs) with only `properties` filled in.
    pub(crate) fn fetch_properties(
        &mut self,
        ids: &[String],
        properties: &[&str],
    ) -> Result<Vec<EmailDoc>, RemoteError> {
        let account = self.account();
        let mut found: HashMap<String, EmailDoc> = HashMap::with_capacity(ids.len());
        let groups = crate::api::plan(
            ids.to_vec(),
            self.chunk(),
            self.session.limits.chunk_calls(),
        );
        for group in groups {
            let mut batch = Batch::new();
            let calls: Vec<CallId> = group
                .iter()
                .map(|part| {
                    batch.call(
                        "Email/get",
                        &account,
                        serde_json::json!({
                            "ids": crate::api::strings(part),
                            "properties": properties,
                        }),
                    )
                })
                .collect();
            let reply = self.run(&batch)?;
            for call in &calls {
                let got: GetResult<EmailDoc> = reply.require(call)?;
                found.extend(got.list.into_iter().map(|doc| (doc.id.clone(), doc)));
            }
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    /// The list of `/get` call `call`, or, when the server refuses the
    /// back-referenced ids as too many (`requestTooLarge`), the emails
    /// `ids` fetched in pieces.
    pub(crate) fn get_docs(
        &mut self,
        reply: &Reply,
        call: &CallId,
        ids: impl FnOnce() -> Vec<String>,
    ) -> Result<Vec<EmailDoc>, RemoteError> {
        match reply.get::<GetResult<EmailDoc>>(call) {
            Ok(got) => Ok(got.list),
            Err(error) if error.is("requestTooLarge") => self.fetch_docs(&ids()),
            Err(error) => Err(error.into_remote(call.method())),
        }
    }

    /// Items for `docs`, remembering their blob ids.
    pub(crate) fn absorb(&mut self, docs: Vec<EmailDoc>) -> Vec<RemoteItem> {
        if self.blobs.len() + docs.len() > BLOB_CACHE {
            self.blobs.clear();
        }
        docs.into_iter()
            .map(|doc| {
                if let Some(blob) = &doc.blob_id {
                    self.blobs.insert(doc.id.clone(), blob.clone());
                }
                doc.into_item()
            })
            .collect()
    }

    /// The remembered blob id of email `id`.
    pub(crate) fn cached_blob(&self, id: &str) -> Option<String> {
        self.blobs.get(id).cloned()
    }

    pub(crate) fn remember_blob(&mut self, id: &str, blob: &str) {
        if self.blobs.len() >= BLOB_CACHE {
            self.blobs.clear();
        }
        self.blobs.insert(id.to_owned(), blob.to_owned());
    }

    pub(crate) fn forget_blob(&mut self, id: &str) {
        self.blobs.remove(id);
    }
}

impl Drop for JmapSession {
    fn drop(&mut self) {
        // Ends the push reader thread too.
        self.http.shutdown();
    }
}
