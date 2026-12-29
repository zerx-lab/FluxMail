//! A Graph server on loopback HTTP for the tests: folders and messages in
//! memory, delta links, `$batch`, throttling. It validates what the client
//! sends (the token, the stable-id preference, the batch size, the `$select`
//! of every field a test reads), so a client that forgets one fails a test.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};

use crate::stamp;

pub(crate) mod contacts;

/// The only access token the server accepts.
pub(crate) const TOKEN: &str = "test-token";

pub(crate) const ROOT: &str = "root-id";
pub(crate) const INBOX: &str = "inbox-id";
pub(crate) const DRAFTS: &str = "drafts-id";
pub(crate) const SENT: &str = "sent-id";
pub(crate) const TRASH: &str = "trash-id";
pub(crate) const JUNK: &str = "junk-id";
pub(crate) const OUTBOX: &str = "outbox-id";

pub(crate) struct Folder {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) parent: String,
    pub(crate) hidden: bool,
}

impl Msg {
    fn received_millis(&self) -> i64 {
        self.received * 1000 + self.millis
    }
}

#[derive(Clone)]
pub(crate) struct Msg {
    pub(crate) id: String,
    pub(crate) folder: String,
    pub(crate) subject: String,
    pub(crate) from: (String, String),
    pub(crate) to: Vec<String>,
    pub(crate) cc: Vec<String>,
    pub(crate) received: i64,
    /// What Exchange keeps of the receive time below a second: it filters
    /// and sorts by it, and Graph does not show it.
    pub(crate) millis: i64,
    pub(crate) sent: i64,
    pub(crate) created: i64,
    /// The fake has no clock: a `PATCH` moves this on by a second, an
    /// attachment by the two minutes its upload is taken to last.
    pub(crate) modified: i64,
    pub(crate) read: bool,
    pub(crate) flagged: bool,
    pub(crate) draft: bool,
    pub(crate) categories: Vec<String>,
    pub(crate) verb: Option<i64>,
    /// `PidTagDeferredSendTime` as the client wrote it.
    pub(crate) deferred: Option<String>,
    pub(crate) size: i64,
    pub(crate) message_id: String,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) references: Option<String>,
    pub(crate) preview: String,
    pub(crate) attachments: Vec<(String, Vec<u8>)>,
    /// Inline attachments by `contentId`, which `hasAttachments` leaves out.
    pub(crate) inline: Vec<(String, Vec<u8>)>,
    /// The HTML body; `None` is a plain text one.
    pub(crate) html: Option<String>,
    /// The derived type of a meeting message (`eventMessageRequest`).
    pub(crate) event: Option<&'static str>,
    pub(crate) raw: Vec<u8>,
    pub(crate) conversation: String,
    /// `inferenceClassification`: `focused` or `other`; `None` for a mailbox
    /// without Focused Inbox.
    pub(crate) classification: Option<String>,
    /// `importance`: `low` or `high`; `None` is normal.
    pub(crate) importance: Option<String>,
    /// `flag.dueDateTime` and `flag.completedDateTime`, as `(dateTime,
    /// timeZone)`.
    pub(crate) flag_due: Option<(String, String)>,
    pub(crate) flag_completed: Option<(String, String)>,
}

/// An upload session: the bytes of one attachment as they arrive.
pub(crate) struct Upload {
    pub(crate) message: String,
    pub(crate) name: String,
    pub(crate) size: usize,
    pub(crate) received: Vec<u8>,
    pub(crate) done: bool,
    /// `(start, length)` of every range `PUT`, whatever came of it.
    pub(crate) puts: Vec<(usize, usize)>,
}

/// How the next `PUT` of an upload fails.
#[derive(Clone, Copy)]
pub(crate) struct PutFault {
    pub(crate) status: u16,
    /// The server stores the range, then answers with the failure anyway.
    pub(crate) kept: bool,
    pub(crate) retry_after: Option<u32>,
}

/// How a request fails, once: the first not yet served whose `method` and
/// `needle` (a part of its URL) match.
#[derive(Clone)]
pub(crate) struct BatchFault {
    pub(crate) method: &'static str,
    pub(crate) needle: String,
    /// 0 for a request outside a batch: the connection closes unanswered.
    pub(crate) status: u16,
    pub(crate) retry_after: Option<u32>,
    /// The server does the request, then answers with the failure anyway.
    pub(crate) committed: bool,
}

/// One request of a batch as the server read it.
#[derive(Clone, Debug)]
pub(crate) struct BatchItem {
    pub(crate) request: String,
    /// The `dependsOn` ids it carried.
    pub(crate) depends_on: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Upsert,
    Removed,
}

struct Change {
    folder: String,
    id: String,
    event: Event,
}

/// A request the server saw.
#[derive(Clone, Debug)]
pub(crate) struct Logged {
    pub(crate) method: String,
    /// The path and query as sent (a batch sub-request: its `url`).
    pub(crate) target: String,
}

/// Holds a request until the test lets it go.
pub(crate) struct Gate {
    /// (a request is waiting, the test let it go)
    flags: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            flags: Mutex::new((false, false)),
            changed: Condvar::new(),
        })
    }

    /// Blocks until a request waits at the gate.
    pub(crate) fn wait_for_request(&self) {
        let mut flags = self.flags.lock().unwrap();
        let mut tries = 0;
        while !flags.0 {
            tries += 1;
            assert!(tries < 300, "no request reached the gate");
            flags = self
                .changed
                .wait_timeout(flags, Duration::from_millis(100))
                .unwrap()
                .0;
        }
    }

    pub(crate) fn release(&self) {
        self.flags.lock().unwrap().1 = true;
        self.changed.notify_all();
    }

    /// Called by the server on the held request.
    fn hold(&self) {
        let mut flags = self.flags.lock().unwrap();
        flags.0 = true;
        self.changed.notify_all();
        let mut tries = 0;
        while !flags.1 && tries < 300 {
            tries += 1;
            flags = self
                .changed
                .wait_timeout(flags, Duration::from_millis(100))
                .unwrap()
                .0;
        }
    }
}

pub(crate) struct State {
    pub(crate) folders: Vec<Folder>,
    pub(crate) messages: Vec<Msg>,
    log: Vec<Change>,
    epoch: u32,
    counter: u32,
    well_known: HashMap<&'static str, String>,
    origin: String,
    /// HTTP requests, in order; sub-requests of a batch are in `sub_requests`.
    pub(crate) requests: Vec<Logged>,
    pub(crate) sub_requests: Vec<Logged>,
    /// What the client got wrong, in words.
    pub(crate) violations: Vec<String>,
    /// Answer this many requests with 429 and this `Retry-After`.
    pub(crate) throttle: Option<(u32, u32)>,
    /// Answer every request of a batch with 429 and this `Retry-After`.
    pub(crate) throttle_batched: Option<u32>,
    /// Failures for single requests of batches, first first.
    pub(crate) batch_faults: Vec<BatchFault>,
    /// Failures for requests outside batches, first first.
    pub(crate) faults: Vec<BatchFault>,
    /// Take a send, but leave the message a draft, as Exchange does until it
    /// gets to it.
    pub(crate) send_lags: bool,
    /// Every `$batch` the server got, its requests in order.
    pub(crate) batches: Vec<Vec<BatchItem>>,
    /// Apply the next copy normally, then omit its subresponse.
    pub(crate) omit_copy_answer: bool,
    /// Answer batches with a request whose URL contains this with what is no
    /// JSON, so many times: a request's `body` is a proxy's HTML.
    pub(crate) garbling: Option<(String, usize)>,
    /// Somebody files the next message that is deleted from its folder in
    /// this one, just before Graph gets to the deletion.
    pub(crate) moved_meanwhile: Option<String>,
    /// A move gives the message a new id, as Graph does without the
    /// stable-id preference.
    pub(crate) renumber_on_move: bool,
    /// The next request waits at this gate.
    pub(crate) hold: Option<Arc<Gate>>,
    /// The most items Graph puts on a page, whatever `$top` asks.
    pub(crate) page_cap: usize,
    /// Replace the next message delta page's entries.
    pub(crate) delta_value: Option<Vec<Value>>,
    /// The MIME messages `sendMail` received.
    pub(crate) sent_mail: Vec<Vec<u8>>,
    /// Folders that changed (a message came or went, or the folder itself),
    /// for `mailFolders/delta`.
    folder_log: Vec<(String, Event)>,
    /// The addresses of shared mailboxes served under `/users/{address}`.
    pub(crate) shared: Vec<String>,
    pub(crate) uploads: Vec<Upload>,
    /// Failures for the next `PUT`s of uploads, first first.
    pub(crate) put_faults: Vec<PutFault>,
    /// The Inbox's rules as Graph stores them (`messageRule` objects), in
    /// the order they were made.
    pub(crate) rules: Vec<Value>,
    /// `mailboxSettings.automaticRepliesSetting`.
    pub(crate) automatic_replies: Value,
    /// The signed-in user (`/me`): `mail`, `proxyAddresses`, `displayName`.
    /// `None`: the token may not read it (403).
    pub(crate) profile: Option<Value>,
    /// `outlook/masterCategories`, in the order they were made.
    pub(crate) categories: Vec<Value>,
    /// Outlook contacts: folders, contacts, photos and what happened to them.
    pub(crate) contacts: contacts::Contacts,
}

impl State {
    fn new(origin: String) -> Self {
        let mut state = Self {
            folders: Vec::new(),
            messages: Vec::new(),
            log: Vec::new(),
            epoch: 1,
            counter: 0,
            well_known: HashMap::new(),
            origin,
            requests: Vec::new(),
            sub_requests: Vec::new(),
            violations: Vec::new(),
            throttle: None,
            throttle_batched: None,
            batch_faults: Vec::new(),
            faults: Vec::new(),
            send_lags: false,
            batches: Vec::new(),
            omit_copy_answer: false,
            garbling: None,
            moved_meanwhile: None,
            renumber_on_move: false,
            hold: None,
            sent_mail: Vec::new(),
            page_cap: usize::MAX,
            delta_value: None,
            folder_log: Vec::new(),
            shared: Vec::new(),
            uploads: Vec::new(),
            put_faults: Vec::new(),
            rules: Vec::new(),
            profile: Some(json!({
                "mail": "me@example.com",
                "proxyAddresses": ["SMTP:me@example.com"],
                "displayName": "Me",
            })),
            categories: Vec::new(),
            contacts: contacts::Contacts::default(),
            automatic_replies: json!({
                "status": "disabled",
                "externalAudience": "all",
                "internalReplyMessage": "",
                "externalReplyMessage": "",
                "scheduledStartDateTime": {"dateTime": "2024-01-01T00:00:00.0000000", "timeZone": "UTC"},
                "scheduledEndDateTime": {"dateTime": "2024-01-01T00:00:00.0000000", "timeZone": "UTC"},
            }),
        };
        state.folder(ROOT, "Top of Information Store", "");
        for (name, id, title) in [
            ("inbox", INBOX, "Inbox"),
            ("drafts", DRAFTS, "Drafts"),
            ("sentitems", SENT, "Sent Items"),
            ("deleteditems", TRASH, "Deleted Items"),
            ("junkemail", JUNK, "Junk Email"),
        ] {
            state.well_known.insert(name, id.to_owned());
            state.folder(id, title, ROOT);
        }
        state.well_known.insert("msgfolderroot", ROOT.to_owned());
        state
    }

    /// Adds a folder under `parent` (a folder id or [`ROOT`]).
    pub(crate) fn folder(&mut self, id: &str, name: &str, parent: &str) -> &mut Folder {
        self.folders.push(Folder {
            id: id.to_owned(),
            name: name.to_owned(),
            parent: parent.to_owned(),
            hidden: false,
        });
        self.folders.last_mut().unwrap()
    }

    /// Makes `id` the folder behind a well-known name (`archive`).
    pub(crate) fn name_folder(&mut self, name: &'static str, id: &str) {
        self.well_known.insert(name, id.to_owned());
    }

    /// Adds a message received at `received` (Unix seconds) and returns its
    /// id.
    pub(crate) fn message(&mut self, folder: &str, subject: &str, received: i64) -> String {
        self.counter += 1;
        let id = format!("m{}", self.counter);
        self.messages.push(Msg {
            id: id.clone(),
            folder: folder.to_owned(),
            subject: subject.to_owned(),
            from: ("Ada".to_owned(), "ada@example.com".to_owned()),
            to: vec!["me@example.com".to_owned()],
            cc: Vec::new(),
            received,
            millis: 0,
            sent: received - 5,
            created: received,
            modified: received,
            read: false,
            flagged: false,
            draft: false,
            categories: Vec::new(),
            verb: None,
            deferred: None,
            size: 2048,
            message_id: format!("<{id}@example.com>"),
            in_reply_to: None,
            references: None,
            preview: format!("preview of {subject}"),
            attachments: Vec::new(),
            inline: Vec::new(),
            html: None,
            event: None,
            raw: format!("Subject: {subject}\r\n\r\nbody of {id}\r\n").into_bytes(),
            conversation: format!("conv-{id}"),
            classification: None,
            importance: None,
            flag_due: None,
            flag_completed: None,
        });
        self.record(folder, &id, Event::Upsert);
        id
    }

    /// Changes a message the way a mailbox owner would elsewhere; the change
    /// shows in the next delta.
    pub(crate) fn update(&mut self, id: &str, change: impl FnOnce(&mut Msg)) {
        let message = self.messages.iter_mut().find(|m| m.id == id).unwrap();
        change(message);
        let folder = message.folder.clone();
        self.record(&folder, id, Event::Upsert);
    }

    /// The Outbox, made when it is first asked for or used (Exchange has it
    /// from the start; the tests that list folders need not know of it).
    fn ensure_outbox(&mut self) {
        if self.folders.iter().all(|f| f.id != OUTBOX) {
            self.folder(OUTBOX, "Outbox", ROOT);
            self.well_known.insert("outbox", OUTBOX.to_owned());
            self.folder_changed(OUTBOX);
        }
    }

    /// Delivers what waits in the Outbox: the messages move to Sent Items,
    /// as Exchange does at their deferred send time.
    pub(crate) fn deliver_outbox(&mut self) {
        let waiting: Vec<String> = self
            .messages
            .iter()
            .filter(|m| m.folder == OUTBOX)
            .map(|m| m.id.clone())
            .collect();
        for id in waiting {
            self.update(&id, |m| m.folder = SENT.to_owned());
            self.record(SENT, &id, Event::Upsert);
        }
    }

    /// Deletes a message the way a mailbox owner would elsewhere.
    pub(crate) fn remove(&mut self, id: &str) {
        let at = self.messages.iter().position(|m| m.id == id).unwrap();
        let message = self.messages.remove(at);
        self.record(&message.folder, id, Event::Removed);
    }

    pub(crate) fn message_ref(&self, id: &str) -> &Msg {
        self.messages.iter().find(|m| m.id == id).unwrap()
    }

    /// Makes every delta link issued so far unknown to the server.
    pub(crate) fn expire_deltas(&mut self) {
        self.epoch += 1;
    }

    /// Reports the folder `id` as changed in the next folder delta, the way
    /// Graph does when something other than its messages changed.
    fn folder_changed(&mut self, id: &str) {
        self.folder_log.push((id.to_owned(), Event::Upsert));
    }

    /// How many HTTP requests (a batch is one) went to `needle`-matching
    /// targets.
    pub(crate) fn count(&self, needle: &str) -> usize {
        self.requests
            .iter()
            .filter(|r| r.target.contains(needle))
            .count()
    }

    fn record(&mut self, folder: &str, id: &str, event: Event) {
        // A folder whose messages change is a folder whose counts change.
        self.folder_log.push((folder.to_owned(), Event::Upsert));
        self.log.push(Change {
            folder: folder.to_owned(),
            id: id.to_owned(),
            event,
        });
    }

    fn resolve_folder(&self, name: &str) -> Option<&Folder> {
        let id = self.well_known.get(name).map_or(name, String::as_str);
        self.folders.iter().find(|f| f.id == id)
    }
}

/// The running server. Dropping it stops accepting connections.
pub(crate) struct FakeGraph {
    port: u16,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl FakeGraph {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::new(format!("http://127.0.0.1:{port}"))));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(stream) = stream else { return };
                    let state = Arc::clone(&state);
                    std::thread::spawn(move || serve(stream, &state));
                }
            });
        }
        Self { port, state, stop }
    }

    /// `http://127.0.0.1:PORT/v1.0`
    pub(crate) fn api(&self) -> String {
        format!("http://127.0.0.1:{}/v1.0", self.port)
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl Drop for FakeGraph {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop so that it sees the flag.
        drop(TcpStream::connect(("127.0.0.1", self.port)));
    }
}

struct Request {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(body).unwrap(),
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn bytes(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            body,
        }
    }

    fn error(status: u16, code: &str, message: &str) -> Self {
        Self::json(
            status,
            &json!({"error": {"code": code, "message": message}}),
        )
    }

    fn not_found() -> Self {
        Self::error(
            404,
            "ErrorItemNotFound",
            "The specified object was not found",
        )
    }
}

fn serve(stream: TcpStream, state: &Mutex<State>) {
    stream.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        let Some(request) = read_request(&mut reader) else {
            return;
        };
        let hold = state.lock().unwrap().hold.take();
        if let Some(gate) = hold {
            gate.hold();
        }
        let response = handle_http(state, &request);
        if response.status == 0 {
            return;
        }
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\n",
            response.status,
            reason(response.status),
            response.body.len()
        );
        for (name, value) in &response.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        if writer.write_all(head.as_bytes()).is_err() || writer.write_all(&response.body).is_err() {
            return;
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        403 => "Forbidden",
        410 => "Gone",
        411 => "Length Required",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        target,
        headers,
        body,
    })
}

fn handle_http(state: &Mutex<State>, request: &Request) -> Response {
    let mut state = state.lock().unwrap();
    state.requests.push(Logged {
        method: request.method.clone(),
        target: request.target.clone(),
    });
    if request.method == "POST" && !request.headers.contains_key("content-length") {
        return Response::error(411, "LengthRequired", "a POST needs a Content-Length");
    }
    if let Some((remaining, seconds)) = state.throttle {
        state.throttle = (remaining > 1).then_some((remaining - 1, seconds));
        let mut response = Response::error(429, "TooManyRequests", "slow down");
        response
            .headers
            .push(("Retry-After".into(), seconds.to_string()));
        return response;
    }
    if request.target.starts_with("/upload/") {
        return upload(&mut state, request);
    }
    if request.headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {TOKEN}"))
    {
        return Response::error(401, "InvalidAuthenticationToken", "bad token");
    }
    if !request
        .headers
        .get("prefer")
        .is_some_and(|prefer| prefer.contains("IdType=\"ImmutableId\""))
    {
        state.violations.push(format!(
            "{} {} lacks the stable-id preference",
            request.method, request.target
        ));
    }

    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((request.target.as_str(), ""));
    let path = path.strip_prefix("/v1.0").unwrap_or(path).to_owned();
    let query = parse_query(query);
    let prefer = request.headers.get("prefer").cloned().unwrap_or_default();
    let content_type = request
        .headers
        .get("content-type")
        .cloned()
        .unwrap_or_default();

    if path == "/$batch" && request.method == "POST" {
        return batch(&mut state, &request.body);
    }
    let fault = state
        .faults
        .iter()
        .position(|fault| fault.method == request.method && request.target.contains(&fault.needle))
        .map(|at| state.faults.remove(at));
    if let Some(fault) = fault.as_ref().filter(|fault| !fault.committed) {
        return fault_response(fault);
    }
    let (_, response) = route(
        &mut state,
        &request.method,
        &path,
        &query,
        &prefer,
        &content_type,
        &request.body,
    );
    fault.map_or(response, |fault| fault_response(&fault))
}

/// The answer of a request outside a batch that `fault` fails.
fn fault_response(fault: &BatchFault) -> Response {
    let mut response = Response::error(fault.status, "Scripted", "a scripted failure");
    if let Some(seconds) = fault.retry_after {
        response
            .headers
            .push(("Retry-After".into(), seconds.to_string()));
    }
    response
}

fn batch(state: &mut State, body: &[u8]) -> Response {
    let body: Value = serde_json::from_slice(body).unwrap();
    let requests = body["requests"].as_array().unwrap().clone();
    if requests.len() > 20 {
        state
            .violations
            .push(format!("a batch of {} requests", requests.len()));
    }
    state.batches.push(
        requests
            .iter()
            .map(|request| BatchItem {
                request: format!(
                    "{} {}",
                    request["method"].as_str().unwrap(),
                    request["url"].as_str().unwrap()
                ),
                depends_on: request["dependsOn"]
                    .as_array()
                    .map(|ids| {
                        ids.iter()
                            .map(|id| id.as_str().unwrap().to_owned())
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect(),
    );
    let mut responses = Vec::new();
    // What each request answered so far, by id.
    let mut statuses: HashMap<String, u16> = HashMap::new();
    for request in &requests {
        let method = request["method"].as_str().unwrap();
        let url = request["url"].as_str().unwrap();
        state.sub_requests.push(Logged {
            method: method.to_owned(),
            target: url.to_owned(),
        });
        let prefer = request["headers"]["Prefer"].as_str().unwrap_or("");
        if !prefer.contains("IdType=\"ImmutableId\"") {
            state.violations.push(format!(
                "batched {method} {url} lacks the stable-id preference"
            ));
        }
        if request.get("body").is_some() && request["headers"]["Content-Type"].is_null() {
            state.violations.push(format!(
                "batched {method} {url} has a body but no Content-Type"
            ));
        }
        let id = request["id"].clone();
        let key = id.as_str().unwrap().to_owned();
        if let Some(seconds) = state.throttle_batched {
            statuses.insert(key, 429);
            responses.push(json!({
                "id": id, "status": 429,
                "headers": {"Retry-After": seconds.to_string()},
                "body": {"error": {"code": "TooManyRequests", "message": "slow down"}}
            }));
            continue;
        }
        let mut blocked = false;
        for dependency in request["dependsOn"].as_array().into_iter().flatten() {
            match statuses.get(dependency.as_str().unwrap()) {
                Some(status) => blocked |= !(200..300).contains(status),
                None => {
                    state.violations.push(format!(
                        "batched {method} {url} waits for {dependency}, which did not come before it"
                    ));
                    blocked = true;
                }
            }
        }
        if blocked {
            statuses.insert(key, 424);
            responses.push(json!({
                "id": id, "status": 424,
                "body": {"error": {"code": "FailedDependency", "message": "a request it depends on failed"}}
            }));
            continue;
        }
        let fault = state
            .batch_faults
            .iter()
            .position(|fault| fault.method == method && url.contains(&fault.needle))
            .map(|at| state.batch_faults.remove(at));
        if let Some(fault) = fault.as_ref().filter(|fault| !fault.committed) {
            statuses.insert(key, fault.status);
            responses.push(fault_answer(&id, fault));
            continue;
        }
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let (status, response) = route(
            state,
            method,
            path,
            &parse_query(query),
            prefer,
            "application/json",
            &serde_json::to_vec(&request["body"]).unwrap(),
        );
        if let Some(fault) = fault {
            statuses.insert(key, fault.status);
            responses.push(fault_answer(&id, &fault));
            continue;
        }
        if path.ends_with("/copy")
            && (200..300).contains(&status)
            && std::mem::take(&mut state.omit_copy_answer)
        {
            continue;
        }
        statuses.insert(key, status);
        let body = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
        responses.push(json!({"id": id, "status": status, "body": body}));
    }
    let mut answer = Response::json(200, &json!({ "responses": responses }));
    if let Some((needle, times)) = &mut state.garbling
        && *times > 0
        && requests
            .iter()
            .any(|request| request["url"].as_str().unwrap().contains(needle.as_str()))
    {
        *times -= 1;
        answer.body =
            br#"{"responses":[{"id":"0","status":503,"body":<html>Unavailable</html>}]}"#.to_vec();
    }
    answer
}

/// The answer of a request that `fault` fails.
fn fault_answer(id: &Value, fault: &BatchFault) -> Value {
    let mut answer = json!({
        "id": id, "status": fault.status,
        "body": {"error": {"code": "Scripted", "message": "a scripted failure"}}
    });
    if let Some(seconds) = fault.retry_after {
        answer["headers"] = json!({"Retry-After": seconds.to_string()});
    }
    answer
}

fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                percent_decode_str(key).decode_utf8_lossy().into_owned(),
                percent_decode_str(value).decode_utf8_lossy().into_owned(),
            )
        })
        .collect()
}

/// Splits a path into decoded segments, turning `users('u')` into `me` and
/// `mailFolders('f')` into `mailFolders`, `f`.
fn segments(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in path.split('/').filter(|s| !s.is_empty()) {
        let raw = percent_decode_str(raw).decode_utf8_lossy().into_owned();
        if raw.starts_with("users(") {
            out.push("me".to_owned());
        } else if let Some((collection, rest)) = raw.split_once("('") {
            out.push(collection.to_owned());
            out.push(rest.trim_end_matches("')").to_owned());
        } else {
            out.push(raw);
        }
    }
    out
}

fn route(
    state: &mut State,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    prefer: &str,
    content_type: &str,
    body: &[u8],
) -> (u16, Response) {
    let segments = segments(path);
    let mut segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    // A shared mailbox is the same tree under `/users/{address}`; one the
    // signed-in person was not given access to is refused.
    if let ["users", address, rest @ ..] = segments.as_slice() {
        if !state.shared.iter().any(|shared| shared == address) {
            let response = Response::error(
                403,
                "ErrorAccessDenied",
                "Access is denied. Check credentials and try again.",
            );
            return (response.status, response);
        }
        let mut own = vec!["me"];
        own.extend_from_slice(rest);
        segments = own;
    }
    let json_body = || serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    if let Some(response) =
        contacts::route(state, method, &segments, query, prefer, content_type, body)
    {
        return (response.status, response);
    }
    let response = match (method, segments.as_slice()) {
        ("GET", ["me"]) => match state.profile.clone() {
            Some(profile) => Response::json(200, &select(profile, query)),
            None => Response::error(403, "ErrorAccessDenied", "Access is denied."),
        },
        ("GET", ["me", "outlook", "masterCategories"]) => {
            Response::json(200, &json!({ "value": state.categories }))
        }
        ("POST", ["me", "outlook", "masterCategories"]) => create_category(state, &json_body()),
        ("PATCH", ["me", "outlook", "masterCategories", id]) => {
            patch_category(state, id, &json_body())
        }
        ("GET", ["me", "mailFolders", "delta"]) => folder_delta(state, query, prefer),
        ("POST", ["me", "mailFolders"]) => create_folder(state, ROOT, &json_body()),
        ("GET", ["me", "mailFolders", id]) => match state.resolve_folder(id) {
            Some(folder) => Response::json(200, &folder_json(state, folder, query)),
            None => Response::not_found(),
        },
        ("PATCH", ["me", "mailFolders", id]) => patch_folder(state, id, &json_body()),
        ("POST", ["me", "mailFolders", id, "childFolders"]) => {
            create_folder(state, id, &json_body())
        }
        ("POST", ["me", "mailFolders", id, "move"]) => move_folder(state, id, &json_body()),
        ("POST", ["me", "mailFolders", id, "permanentDelete"]) => delete_folder(state, id),
        ("GET", ["me", "mailFolders", id, "messages"]) => {
            if *id == "outbox" {
                state.ensure_outbox();
            }
            message_list(state, Some(id), query, path)
        }
        ("POST", ["me", "mailFolders", id, "messages"]) => {
            create_message(state, id, content_type, body)
        }
        ("GET", ["me", "mailFolders", id, "messages", "delta"]) => delta(state, id, query, prefer),
        ("GET", ["me", "messages"]) => message_list(state, None, query, path),
        ("GET", ["me", "messages", id]) => match state.messages.iter().find(|m| m.id == *id) {
            Some(message) => Response::json(200, &message_json(message, query)),
            None => Response::not_found(),
        },
        ("PATCH", ["me", "messages", id]) => patch_message(state, id, &json_body()),
        ("GET", ["me", "messages", id, "$value"]) => {
            match state.messages.iter().find(|m| m.id == *id) {
                Some(message) => Response::bytes(message.raw.clone()),
                None => Response::not_found(),
            }
        }
        ("POST", ["me", "messages", id, "move"]) => move_message(state, id, &json_body()),
        ("POST", ["me", "messages", id, "copy"]) => copy_message(state, id, &json_body()),
        ("POST", ["me", "messages", id, "permanentDelete"]) => delete_message(state, id),
        (
            "POST",
            [
                "me",
                "mailFolders",
                folder,
                "messages",
                id,
                "permanentDelete",
            ],
        ) => delete_from_folder(state, folder, id),
        ("GET", ["me", "messages", _, "attachments"])
            if query
                .get("$select")
                .is_some_and(|select| select.split(',').any(|name| name == "contentId")) =>
        {
            Response::error(
                400,
                "BadRequest",
                "Parsing OData Select and Expand failed: Could not find a property named 'contentId' on type 'microsoft.graph.attachment'.",
            )
        }
        ("GET", ["me", "messages", id, "attachments"]) => {
            match state.messages.iter().find(|m| m.id == *id) {
                Some(message) => {
                    let items = attachment_items(message);
                    Response::json(200, &paged(items, query, path, state))
                }
                None => Response::not_found(),
            }
        }
        ("GET", ["me", "messages", id, "attachments", part, "$value"]) => {
            attachment(state, id, part)
        }
        ("POST", ["me", "sendMail"]) => send_mail(state, content_type, body),
        ("POST", ["me", "messages"]) => create_message(state, DRAFTS, content_type, body),
        ("POST", ["me", "messages", id, "attachments"]) => add_attachment(state, id, &json_body()),
        ("POST", ["me", "messages", id, "attachments", "createUploadSession"]) => {
            create_upload_session(state, id, &json_body())
        }
        ("POST", ["me", "messages", id, "send"]) => send_draft(state, id),
        ("GET", ["me", "mailFolders", folder, "messageRules"]) => {
            list_rules(state, folder, query, path)
        }
        ("POST", ["me", "mailFolders", folder, "messageRules"]) => {
            create_rule(state, folder, &json_body())
        }
        ("PATCH", ["me", "mailFolders", folder, "messageRules", id]) => {
            patch_rule(state, folder, id, &json_body())
        }
        ("DELETE", ["me", "mailFolders", folder, "messageRules", id]) => {
            delete_rule(state, folder, id)
        }
        ("GET", ["me", "mailboxSettings", "automaticRepliesSetting"]) => {
            Response::json(200, &automatic_replies_json(state))
        }
        ("PATCH", ["me", "mailboxSettings"]) => patch_mailbox_settings(state, &json_body()),
        _ => Response::error(400, "BadRequest", &format!("no route for {method} {path}")),
    };
    (response.status, response)
}

fn folder_json(state: &State, folder: &Folder, query: &HashMap<String, String>) -> Value {
    let total = state
        .messages
        .iter()
        .filter(|m| m.folder == folder.id)
        .count();
    let unread = state
        .messages
        .iter()
        .filter(|m| m.folder == folder.id && !m.read)
        .count();
    let children = state
        .folders
        .iter()
        .filter(|f| f.parent == folder.id && !f.hidden)
        .count();
    let all = json!({
        "id": folder.id, "displayName": folder.name, "parentFolderId": folder.parent,
        "childFolderCount": children, "totalItemCount": total, "unreadItemCount": unread,
        "isHidden": folder.hidden,
    });
    select(all, query)
}

/// Keeps `id` and the properties `$select` names.
fn select(all: Value, query: &HashMap<String, String>) -> Value {
    let Some(select) = query.get("$select") else {
        return all;
    };
    let wanted: Vec<&str> = select.split(',').collect();
    let Value::Object(all) = all else { return all };
    let kept: Map<String, Value> = all
        .into_iter()
        .filter(|(key, _)| key == "id" || wanted.contains(&key.as_str()))
        .collect();
    Value::Object(kept)
}

fn paged(items: Vec<Value>, query: &HashMap<String, String>, path: &str, state: &State) -> Value {
    let top = query
        .get("$top")
        .and_then(|top| top.parse().ok())
        .unwrap_or(10)
        .min(state.page_cap);
    let start: usize = query
        .get("$skiptoken")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let end = (start + top).min(items.len());
    let page: Vec<Value> = items[start.min(end)..end].to_vec();
    let mut out = json!({ "value": page });
    if end < items.len() {
        let mut next: Vec<String> = query
            .iter()
            .filter(|(key, _)| key.as_str() != "$skiptoken")
            .map(|(key, value)| format!("{key}={}", encode(value)))
            .collect();
        next.sort();
        next.push(format!("$skiptoken={end}"));
        out["@odata.nextLink"] = json!(format!("{}/v1.0{path}?{}", state.origin, next.join("&")));
    }
    out
}

fn encode(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn create_folder(state: &mut State, parent: &str, body: &Value) -> Response {
    let name = body["displayName"].as_str().unwrap().to_owned();
    if state
        .folders
        .iter()
        .any(|f| f.parent == parent && f.name.eq_ignore_ascii_case(&name))
    {
        return Response::error(
            409,
            "ErrorFolderExists",
            "A folder with the specified name already exists.",
        );
    }
    state.counter += 1;
    let id = format!("f{}", state.counter);
    state.folder(&id, &name, parent);
    state.folder_changed(&id);
    let folder = state.folders.last().unwrap();
    Response::json(201, &folder_json(state, folder, &HashMap::new()))
}

fn patch_folder(state: &mut State, id: &str, body: &Value) -> Response {
    match state.folders.iter_mut().find(|f| f.id == id) {
        Some(folder) => {
            if let Some(name) = body["displayName"].as_str() {
                folder.name = name.to_owned();
            }
            state.folder_changed(id);
            Response::json(200, &json!({"id": id}))
        }
        None => Response::not_found(),
    }
}

fn move_folder(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(target) = destination(state, body) else {
        return Response::error(404, "ErrorFolderNotFound", "no such folder");
    };
    match state.folders.iter_mut().find(|f| f.id == id) {
        Some(folder) => {
            folder.parent = target;
            state.folder_changed(id);
            Response::json(201, &json!({"id": id}))
        }
        None => Response::not_found(),
    }
}

fn delete_folder(state: &mut State, id: &str) -> Response {
    if state.folders.iter().all(|f| f.id != id) {
        return Response::not_found();
    }
    // The folder, its subfolders and their messages go.
    let mut doomed = vec![id.to_owned()];
    let mut next = 0;
    while let Some(parent) = doomed.get(next).cloned() {
        doomed.extend(
            state
                .folders
                .iter()
                .filter(|f| f.parent == parent)
                .map(|f| f.id.clone()),
        );
        next += 1;
    }
    state.folders.retain(|f| !doomed.contains(&f.id));
    for folder in &doomed {
        state.folder_changed(folder);
    }
    let gone: Vec<String> = state
        .messages
        .iter()
        .filter(|m| doomed.contains(&m.folder))
        .map(|m| m.id.clone())
        .collect();
    for message in gone {
        state.remove(&message);
    }
    Response::empty(204)
}

fn message_json(m: &Msg, query: &HashMap<String, String>) -> Value {
    let address = |text: &String| json!({"emailAddress": {"name": "", "address": text}});
    let all = json!({
        "id": m.id,
        "conversationId": m.conversation,
        "internetMessageId": m.message_id,
        "subject": m.subject,
        "bodyPreview": m.preview,
        "from": {"emailAddress": {"name": m.from.0, "address": m.from.1}},
        "toRecipients": m.to.iter().map(address).collect::<Vec<_>>(),
        "ccRecipients": m.cc.iter().map(address).collect::<Vec<_>>(),
        "receivedDateTime": stamp::format(m.received),
        "sentDateTime": stamp::format(m.sent),
        "createdDateTime": stamp::format(m.created),
        "lastModifiedDateTime": stamp::format(m.modified),
        "isRead": m.read,
        "isDraft": m.draft,
        "hasAttachments": !m.attachments.is_empty(),
        "flag": flag_json(m),
        "importance": m.importance.as_deref().unwrap_or("normal"),
        "categories": m.categories,
        "parentFolderId": m.folder,
        "inferenceClassification": m.classification,
        "body": match &m.html {
            Some(html) => json!({"contentType": "html", "content": html}),
            None => json!({"contentType": "text", "content": m.preview}),
        },
    });
    let mut out = select(all, query);
    if let Some(kind) = m.event {
        out["@odata.type"] = json!(format!("#microsoft.graph.{kind}"));
    }
    if let Some(expand) = query
        .get("$expand")
        .filter(|expand| expand.contains("singleValueExtendedProperties"))
    {
        let mut properties = vec![json!({"id": "Integer 0x0E08", "value": m.size.to_string()})];
        if let Some(time) = &m.deferred {
            properties.push(json!({"id": "SystemTime 0x3FEF", "value": time}));
        }
        if let Some(verb) = m.verb {
            properties.push(json!({"id": "Integer 0x1081", "value": verb.to_string()}));
        }
        if let Some(parent) = &m.in_reply_to {
            properties.push(json!({"id": "String 0x1042", "value": parent}));
        }
        if let Some(references) = &m.references {
            properties.push(json!({"id": "String 0x1039", "value": references}));
        }
        if expand.contains("$filter") {
            properties.retain(|property| expand.contains(property["id"].as_str().unwrap()));
        }
        // Graph leaves the collection out when there is nothing in it.
        if !properties.is_empty() {
            out["singleValueExtendedProperties"] = json!(properties);
        }
    }
    out
}

/// The attachments of `m` as a listing gives them; the id is the name.
fn attachment_items(m: &Msg) -> Vec<Value> {
    let item = |name: &str, bytes: &[u8], content_id: Option<&str>| {
        json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "id": name,
            "name": name,
            "contentType": "application/octet-stream",
            // Exchange counts the properties it keeps with the file too.
            "size": bytes.len() + 200,
            "isInline": content_id.is_some(),
            "contentId": content_id,
        })
    };
    let files = m.attachments.iter();
    files
        .map(|(name, bytes)| item(name, bytes, None))
        .chain(m.inline.iter().map(|(id, bytes)| item(id, bytes, Some(id))))
        .collect()
}

/// Evaluates the `$filter`s the client sends: clauses joined by ` and `.
fn passes(m: &Msg, filter: &str) -> bool {
    filter.split(" and ").all(|clause| {
        if let Some(time) = clause.strip_prefix("receivedDateTime ge ") {
            m.received >= stamp::parse(time).unwrap()
        } else if let Some(time) = clause.strip_prefix("receivedDateTime lt ") {
            m.received_millis() < stamp::parse(time).unwrap() * 1000
        } else if let Some(value) = clause.strip_prefix("isRead eq ") {
            m.read == (value == "true")
        } else if let Some(value) = clause.strip_prefix("hasAttachments eq ") {
            !m.attachments.is_empty() == (value == "true")
        } else if let Some(wanted) = clause
            .strip_prefix("internetMessageId eq '")
            .and_then(|rest| rest.strip_suffix('\''))
        {
            m.message_id == wanted.replace("''", "'")
        } else if clause == "flag/flagStatus eq 'flagged'" {
            m.flagged
        } else if clause == "flag/flagStatus ne 'flagged'" {
            !m.flagged
        } else if let Some(wanted) = clause
            .strip_prefix("conversationId eq '")
            .and_then(|rest| rest.strip_suffix('\''))
        {
            m.conversation == wanted.replace("''", "'")
        } else if let Some(rest) = clause.strip_prefix("categories/any(c:c eq '") {
            m.categories
                .iter()
                .any(|c| c == rest.trim_end_matches("')"))
        } else {
            panic!("the fake does not know the filter clause {clause:?}")
        }
    })
}

/// A KQL query as the client builds it: terms joined by ` AND `.
fn found(m: &Msg, kql: &str) -> bool {
    let text = String::from_utf8_lossy(&m.raw).to_lowercase();
    let people = |people: &[String]| people.join(" ").to_lowercase();
    kql.split(" AND ").all(|term| {
        if let Some(group) = term.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
            return group.split(" OR ").any(|term| found(m, term));
        }
        if let Some(day) = term.strip_prefix("received>=") {
            return m.received >= stamp::parse(&format!("{day}T00:00:00Z")).unwrap();
        }
        if let Some(day) = term.strip_prefix("received<=") {
            return m.received < stamp::parse(&format!("{day}T00:00:00Z")).unwrap() + 86_400;
        }
        if let Some(wanted) = term.strip_prefix("hasAttachments:") {
            return !m.attachments.is_empty() == (wanted == "true");
        }
        let (field, wanted) = term.split_once(':').unwrap();
        let words: Vec<String> = wanted
            .trim_matches(['(', ')'])
            .split(' ')
            .map(str::to_lowercase)
            .collect();
        let haystack = match field {
            "subject" => m.subject.to_lowercase(),
            "body" => text.clone(),
            "from" => format!("{} {}", m.from.0, m.from.1).to_lowercase(),
            "recipients" => people(&[m.to.clone(), m.cc.clone()].concat()),
            "participants" => format!(
                "{} {}",
                m.from.1,
                people(&[m.to.clone(), m.cc.clone()].concat())
            )
            .to_lowercase(),
            other => panic!("the fake does not know the search field {other:?}"),
        };
        words.iter().all(|word| haystack.contains(word))
    })
}

fn message_list(
    state: &State,
    folder: Option<&str>,
    query: &HashMap<String, String>,
    path: &str,
) -> Response {
    if let Some(folder) = folder
        && state.resolve_folder(folder).is_none()
    {
        return Response::not_found();
    }
    let folder = folder.map(|f| state.resolve_folder(f).unwrap().id.clone());
    let mut messages: Vec<&Msg> = state
        .messages
        .iter()
        .filter(|m| folder.as_ref().is_none_or(|f| m.folder == *f))
        .filter(|m| query.get("$filter").is_none_or(|filter| passes(m, filter)))
        .filter(|m| {
            query
                .get("$search")
                .is_none_or(|search| found(m, search.trim_matches('"')))
        })
        .collect();
    if query.contains_key("$search")
        && (query.contains_key("$filter") || query.contains_key("$orderby"))
    {
        return Response::error(
            400,
            "BadRequest",
            "$search cannot be combined with $filter or $orderby",
        );
    }
    messages.sort_by_key(|m| std::cmp::Reverse(m.received_millis()));
    let items = messages
        .into_iter()
        .map(|m| message_json(m, query))
        .collect();
    Response::json(200, &paged(items, query, path, state))
}

/// The most base64 text Graph takes as a MIME message.
const MIME_CAP: usize = 4_000_000;

fn decode_mime(content_type: &str, body: &[u8]) -> Result<Vec<u8>, Response> {
    if !content_type.starts_with("text/plain") {
        return Err(Response::error(400, "BadRequest", "MIME needs text/plain"));
    }
    if body.len() > MIME_CAP {
        return Err(Response::error(
            413,
            "ErrorMessageSizeExceeded",
            "The request is larger than 4 MB.",
        ));
    }
    STANDARD.decode(body).map_err(|_| {
        Response::error(
            400,
            "ErrorMimeContentInvalidBase64String",
            "Invalid base64 string for MIME content.",
        )
    })
}

fn subject_of(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .lines()
        .find_map(|line| line.strip_prefix("Subject: "))
        .unwrap_or("")
        .to_owned()
}

fn create_message(state: &mut State, folder: &str, content_type: &str, body: &[u8]) -> Response {
    let raw = match decode_mime(content_type, body) {
        Ok(raw) => raw,
        Err(response) => return response,
    };
    let Some(folder) = state.resolve_folder(folder).map(|f| f.id.clone()) else {
        return Response::not_found();
    };
    let subject = subject_of(&raw);
    let id = state.message(&folder, &subject, 1_700_000_000);
    let message = state.messages.iter_mut().find(|m| m.id == id).unwrap();
    if let Some(id) = message_id_of(&raw) {
        message.message_id = id;
    }
    message.raw = raw;
    // Graph files an uploaded message as a draft, and a draft counts as read.
    message.draft = true;
    message.read = true;
    Response::json(201, &message_json(message, &HashMap::new()))
}

fn create_category(state: &mut State, body: &Value) -> Response {
    state.counter += 1;
    let category = json!({
        "id": format!("cat{}", state.counter),
        "displayName": body["displayName"],
        "color": body["color"],
    });
    state.categories.push(category.clone());
    Response::json(201, &category)
}

fn patch_category(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(category) = state.categories.iter_mut().find(|c| c["id"] == id) else {
        return Response::not_found();
    };
    category["color"] = body["color"].clone();
    Response::json(200, category)
}

fn flag_json(m: &Msg) -> Value {
    let mut flag = json!({"flagStatus": if m.flagged { "flagged" } else { "notFlagged" }});
    for (key, moment) in [
        ("dueDateTime", &m.flag_due),
        ("completedDateTime", &m.flag_completed),
    ] {
        if let Some((date_time, time_zone)) = moment {
            flag[key] = json!({"dateTime": date_time, "timeZone": time_zone});
        }
    }
    flag
}

/// The `Message-ID` of a MIME message: what Graph reports as the message's
/// `internetMessageId`, with the angle brackets.
fn message_id_of(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    text.lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("Message-ID: "))
        .map(|id| id.trim().to_owned())
}

fn send_mail(state: &mut State, content_type: &str, body: &[u8]) -> Response {
    let raw = match decode_mime(content_type, body) {
        Ok(raw) => raw,
        Err(response) => return response,
    };
    let subject = subject_of(&raw);
    state.sent_mail.push(raw.clone());
    let id = state.message(SENT, &subject, 1_700_000_100);
    state.messages.iter_mut().find(|m| m.id == id).unwrap().raw = raw;
    Response::empty(202)
}

fn patch_message(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(message) = state.messages.iter_mut().find(|m| m.id == id) else {
        return Response::not_found();
    };
    message.modified += 1;
    if let Some(read) = body["isRead"].as_bool() {
        message.read = read;
    }
    if let Some(status) = body["flag"]["flagStatus"].as_str() {
        message.flagged = status == "flagged";
        message.flag_completed = None;
    }
    if let Some(class) = body["inferenceClassification"].as_str() {
        if !["focused", "other"].contains(&class) {
            return Response::error(400, "ErrorInvalidRequest", "not a classification");
        }
        message.classification = Some(class.to_owned());
    }
    if let Some(categories) = body["categories"].as_array() {
        message.categories = categories
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect();
    }
    if let Some(properties) = body["singleValueExtendedProperties"].as_array() {
        for property in properties {
            let value = property["value"].as_str().unwrap();
            match property["id"].as_str().unwrap() {
                "Integer 0x1081" => message.verb = value.parse().ok(),
                "SystemTime 0x3FEF" => message.deferred = Some(value.to_owned()),
                "SystemTime 0x0E06" => message.received = stamp::parse(value).unwrap(),
                "SystemTime 0x0039" => message.sent = stamp::parse(value).unwrap(),
                other => panic!("the fake does not know the property {other:?}"),
            }
        }
    }
    let folder = message.folder.clone();
    let reply = message_json(message, &HashMap::new());
    state.record(&folder, id, Event::Upsert);
    Response::json(200, &reply)
}

fn destination(state: &State, body: &Value) -> Option<String> {
    let name = body["destinationId"].as_str()?;
    state.resolve_folder(name).map(|f| f.id.clone())
}

fn move_message(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(target) = destination(state, body) else {
        return Response::error(404, "ErrorFolderNotFound", "no such folder");
    };
    let Some(at) = state.messages.iter().position(|m| m.id == id) else {
        return Response::not_found();
    };
    let old_folder = state.messages[at].folder.clone();
    state.record(&old_folder, id, Event::Removed);
    let mut new_id = id.to_owned();
    if state.renumber_on_move {
        state.counter += 1;
        new_id = format!("{id}-moved{}", state.counter);
    }
    let message = &mut state.messages[at];
    message.folder = target.clone();
    message.id = new_id.clone();
    let reply = message_json(message, &HashMap::new());
    state.record(&target, &new_id, Event::Upsert);
    Response::json(201, &reply)
}

fn copy_message(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(target) = destination(state, body) else {
        return Response::error(404, "ErrorFolderNotFound", "no such folder");
    };
    let Some(original) = state.messages.iter().find(|m| m.id == id).cloned() else {
        return Response::not_found();
    };
    state.counter += 1;
    let mut copy = original;
    copy.id = format!("copy{}", state.counter);
    copy.folder = target.clone();
    let reply = message_json(&copy, &HashMap::new());
    state.record(&target, &copy.id.clone(), Event::Upsert);
    state.messages.push(copy);
    Response::json(201, &reply)
}

/// Graph does not document what it does with a message of another folder, so
/// nothing may depend on it: that is a violation.
fn delete_from_folder(state: &mut State, folder: &str, id: &str) -> Response {
    if let Some(to) = state.moved_meanwhile.take() {
        move_message(state, id, &json!({ "destinationId": to }));
        return Response::not_found();
    }
    if state
        .messages
        .iter()
        .any(|m| m.id == id && m.folder != folder)
    {
        state.violations.push(format!(
            "deleted {id} from {folder}, which does not hold it"
        ));
    }
    delete_message(state, id)
}

fn delete_message(state: &mut State, id: &str) -> Response {
    if state.messages.iter().all(|m| m.id != id) {
        return Response::not_found();
    }
    state.remove(id);
    Response::empty(204)
}

fn attachment(state: &State, id: &str, part: &str) -> Response {
    let Some(message) = state.messages.iter().find(|m| m.id == id) else {
        return Response::not_found();
    };
    if part == "malformed" {
        return Response::error(400, "ErrorInvalidIdMalformed", "Id is malformed.");
    }
    match message.attachments.iter().find(|(name, _)| name == part) {
        Some((_, bytes)) => Response::bytes(bytes.clone()),
        None => Response::not_found(),
    }
}

/// The smallest file an upload session takes, and the largest a plain
/// attachment request does.
const UPLOAD_MIN: usize = 3 * 1024 * 1024;

fn add_attachment(state: &mut State, id: &str, body: &Value) -> Response {
    let Some(message) = state.messages.iter_mut().find(|m| m.id == id) else {
        return Response::not_found();
    };
    if body["@odata.type"] != "#microsoft.graph.fileAttachment" {
        return Response::error(400, "BadRequest", "a file attachment needs its type");
    }
    let (Some(name), Some(bytes)) = (body["name"].as_str(), body["contentBytes"].as_str()) else {
        return Response::error(
            400,
            "BadRequest",
            "a file attachment needs a name and bytes",
        );
    };
    let Ok(bytes) = STANDARD.decode(bytes) else {
        return Response::error(400, "BadRequest", "contentBytes is not base64");
    };
    if bytes.len() >= UPLOAD_MIN {
        return Response::error(
            413,
            "ErrorAttachmentSizeLimitExceeded",
            "Use an upload session for a file of 3 MB or more.",
        );
    }
    message.attachments.push((name.to_owned(), bytes));
    message.modified += 120;
    Response::json(
        201,
        &json!({"id": format!("att{}", message.attachments.len()), "name": name}),
    )
}

fn create_upload_session(state: &mut State, id: &str, body: &Value) -> Response {
    if state.messages.iter().all(|m| m.id != id) {
        return Response::not_found();
    }
    let item = &body["AttachmentItem"];
    let size = item["size"]
        .as_u64()
        .and_then(|size| usize::try_from(size).ok());
    let (Some(name), Some(size)) = (item["name"].as_str(), size) else {
        return Response::error(
            400,
            "BadRequest",
            "an upload session needs a name and a size",
        );
    };
    if item["attachmentType"] != "file" {
        return Response::error(400, "BadRequest", "an upload session is for a file");
    }
    if size < UPLOAD_MIN {
        return Response::error(
            400,
            "ErrorAttachmentSizeShouldNotBeLessThanMinimumSize",
            "The attachment is smaller than 3 MB.",
        );
    }
    state.uploads.push(Upload {
        message: id.to_owned(),
        name: name.to_owned(),
        size,
        received: Vec::new(),
        done: false,
        puts: Vec::new(),
    });
    let number = state.uploads.len();
    Response::json(
        201,
        &json!({
            "uploadUrl": format!("{}/upload/{number}", state.origin),
            "expirationDateTime": "2030-01-01T00:00:00Z",
            "nextExpectedRanges": ["0-"],
        }),
    )
}

/// The upload URL carries its own authorization: a request with the access
/// token is the client leaking it.
fn upload(state: &mut State, request: &Request) -> Response {
    if request.headers.contains_key("authorization") {
        state.violations.push(format!(
            "{} {} carries the access token to an upload URL",
            request.method, request.target
        ));
    }
    let number: usize = request
        .target
        .strip_prefix("/upload/")
        .and_then(|number| number.parse().ok())
        .unwrap_or(0);
    let Some(at) = number.checked_sub(1).filter(|at| *at < state.uploads.len()) else {
        return Response::not_found();
    };
    if state.uploads[at].done {
        return Response::not_found();
    }
    let ranges = |upload: &Upload| {
        json!({
            "expirationDateTime": "2030-01-01T00:00:00Z",
            "nextExpectedRanges": [format!("{}-", upload.received.len())],
        })
    };
    if request.method == "GET" {
        return Response::json(200, &ranges(&state.uploads[at]));
    }
    if request.method != "PUT" {
        return Response::error(400, "BadRequest", "an upload session takes PUT and GET");
    }
    if request.headers.get("content-type").map(String::as_str) != Some("application/octet-stream") {
        state
            .violations
            .push("an upload range is not application/octet-stream".to_owned());
    }
    if request.body.len() >= 4_000_000 {
        state
            .violations
            .push(format!("an upload range of {} bytes", request.body.len()));
    }
    // `bytes {start}-{end}/{total}`
    let parsed = request
        .headers
        .get("content-range")
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('/'))
        .and_then(|(range, total)| {
            let (start, end) = range.split_once('-')?;
            Some((
                start.parse::<usize>().ok()?,
                end.parse::<usize>().ok()?,
                total.parse::<usize>().ok()?,
            ))
        });
    let Some((start, end, total)) = parsed else {
        return Response::error(400, "BadRequest", "Content-Range is missing or malformed");
    };
    let length = request.body.len();
    state.uploads[at].puts.push((start, length));
    if end + 1 != start + length || total != state.uploads[at].size {
        return Response::error(
            400,
            "BadRequest",
            "Content-Range does not match the request",
        );
    }
    if let Some(fault) = (!state.put_faults.is_empty()).then(|| state.put_faults.remove(0)) {
        if fault.kept && start == state.uploads[at].received.len() {
            state.uploads[at].received.extend_from_slice(&request.body);
        }
        let mut response = Response::error(fault.status, "ServiceUnavailable", "try again");
        if let Some(seconds) = fault.retry_after {
            response
                .headers
                .push(("Retry-After".into(), seconds.to_string()));
        }
        return response;
    }
    if start != state.uploads[at].received.len() {
        return Response::error(416, "InvalidContentRange", "the range is not the next one");
    }
    state.uploads[at].received.extend_from_slice(&request.body);
    if state.uploads[at].received.len() < total {
        return Response::json(200, &ranges(&state.uploads[at]));
    }
    let upload = &mut state.uploads[at];
    upload.done = true;
    let (message, name, bytes) = (
        upload.message.clone(),
        upload.name.clone(),
        upload.received.clone(),
    );
    if let Some(message) = state.messages.iter_mut().find(|m| m.id == message) {
        message.attachments.push((name.clone(), bytes));
        message.modified += 120;
    }
    Response::json(201, &json!({"id": "uploaded", "name": name}))
}

/// Sends a draft: the message moves to Sent Items and stops being a draft.
/// One with a deferred send time waits in the Outbox instead, until a test
/// calls [`State::deliver_outbox`] (the fake has no clock).
fn send_draft(state: &mut State, id: &str) -> Response {
    let Some(at) = state.messages.iter().position(|m| m.id == id) else {
        return Response::not_found();
    };
    if !state.messages[at].draft {
        return Response::error(400, "ErrorInvalidRequest", "only a draft can be sent");
    }
    if state.send_lags {
        state.ensure_outbox();
        return Response::empty(202);
    }
    let old_folder = state.messages[at].folder.clone();
    state.record(&old_folder, id, Event::Removed);
    let target = if state.messages[at].deferred.is_some() {
        state.ensure_outbox();
        OUTBOX
    } else {
        SENT
    };
    let message = &mut state.messages[at];
    message.folder = target.to_owned();
    message.draft = false;
    let raw = message.raw.clone();
    state.sent_mail.push(raw);
    state.record(target, id, Event::Upsert);
    Response::empty(202)
}

/// Folder delta tokens: `{epoch}.{seq}.{offset}.{hex select}`; `seq` is how
/// much of the folder log the round starts from, `-` while the first round
/// pages.
fn folder_delta(state: &mut State, query: &HashMap<String, String>, prefer: &str) -> Response {
    let page: usize = prefer
        .split(',')
        .find_map(|part| part.trim().strip_prefix("odata.maxpagesize="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(10)
        .min(state.page_cap);
    let decode = |text: &str| -> Option<(u32, Option<usize>, usize, String)> {
        let mut parts = text.split('.');
        let epoch = parts.next()?.parse().ok()?;
        let seq = match parts.next()? {
            "-" => None,
            seq => Some(seq.parse().ok()?),
        };
        let offset = parts.next()?.parse().ok()?;
        let bytes: Vec<u8> = parts
            .next()?
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        Some((epoch, seq, offset, String::from_utf8(bytes).ok()?))
    };
    let (_, seq, offset, select) =
        match query.get("$skiptoken").or_else(|| query.get("$deltatoken")) {
            Some(text) => {
                let Some(token) = decode(text) else {
                    return Response::error(400, "BadRequest", "bad token");
                };
                if token.0 != state.epoch {
                    return Response::error(410, "syncStateNotFound", "The sync state is gone");
                }
                token
            }
            None => (
                state.epoch,
                None,
                0,
                query.get("$select").cloned().unwrap_or_default(),
            ),
        };
    let mut options = HashMap::new();
    options.insert("$select".to_owned(), select.clone());

    // (folder id, still there?) in the order they are reported.
    let mut entries: Vec<(String, bool)> = Vec::new();
    match seq {
        None => entries.extend(
            state
                .folders
                .iter()
                .filter(|f| f.id != ROOT)
                .map(|f| (f.id.clone(), true)),
        ),
        Some(seq) => {
            let mut last: Vec<String> = Vec::new();
            for (id, _) in state.folder_log.iter().skip(seq) {
                last.retain(|seen| seen != id);
                last.push(id.clone());
            }
            for id in last {
                if id == ROOT {
                    continue;
                }
                let there = state.folders.iter().any(|f| f.id == id);
                entries.push((id, there));
            }
        }
    }

    let end = (offset + page).min(entries.len());
    let start = offset.min(end);
    let value: Vec<Value> = entries[start..end]
        .iter()
        .map(
            |(id, there)| match state.folders.iter().find(|f| f.id == *id) {
                Some(folder) if *there => folder_json(state, folder, &options),
                _ => json!({"id": id, "@removed": {"reason": "deleted"}}),
            },
        )
        .collect();
    let mut out = json!({ "value": value });
    let hex: String = select.bytes().map(|b| format!("{b:02x}")).collect();
    let link = |seq: String, offset: usize, key: &str| {
        format!(
            "{}/v1.0/users('u1')/mailFolders/delta?{key}={}.{seq}.{offset}.{hex}",
            state.origin, state.epoch
        )
    };
    if end < entries.len() {
        let seq = seq.map_or("-".to_owned(), |seq| seq.to_string());
        out["@odata.nextLink"] = json!(link(seq, end, "$skiptoken"));
    } else {
        // The round is over: the next one starts from here.
        out["@odata.deltaLink"] = json!(link(state.folder_log.len().to_string(), 0, "$deltatoken"));
    }
    Response::json(200, &out)
}

/// Delta tokens: `{mode}.{epoch}.{seq}.{offset}.{cutoff}.{hex select}`.
/// `mode` is `i` while the first round pages, `d` for later rounds; `seq` is
/// how much of the change log the round starts from; `cutoff` is the
/// `receivedDateTime ge` filter (0: none); the select of the first request
/// rides along, as it does in Graph's links.
struct Token {
    mode: char,
    epoch: u32,
    seq: usize,
    offset: usize,
    cutoff: i64,
    select: String,
}

impl Token {
    fn encode(&self) -> String {
        let select: String = self.select.bytes().map(|b| format!("{b:02x}")).collect();
        format!(
            "{}.{}.{}.{}.{}.{}",
            self.mode, self.epoch, self.seq, self.offset, self.cutoff, select
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mode = parts.next()?.chars().next()?;
        let epoch = parts.next()?.parse().ok()?;
        let seq = parts.next()?.parse().ok()?;
        let offset = parts.next()?.parse().ok()?;
        let cutoff = parts.next()?.parse().ok()?;
        let hex = parts.next()?;
        let bytes: Vec<u8> = hex
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        Some(Self {
            mode,
            epoch,
            seq,
            offset,
            cutoff,
            select: String::from_utf8(bytes).unwrap(),
        })
    }
}

fn delta(
    state: &mut State,
    folder: &str,
    query: &HashMap<String, String>,
    prefer: &str,
) -> Response {
    let Some(folder) = state.resolve_folder(folder).map(|f| f.id.clone()) else {
        return Response::not_found();
    };
    if query
        .get("$expand")
        .is_some_and(|expand| expand.contains("singleValueExtendedProperties"))
    {
        return Response::error(
            400,
            "BadRequest",
            "Parsing OData Select and Expand failed: Value cannot be null. (Parameter 'initialState')",
        );
    }
    let page: usize = prefer
        .split(',')
        .find_map(|part| part.trim().strip_prefix("odata.maxpagesize="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(10)
        .min(state.page_cap);

    let mut token = match query.get("$skiptoken").or_else(|| query.get("$deltatoken")) {
        Some(text) => {
            let Some(token) = Token::decode(text) else {
                return Response::error(400, "BadRequest", "bad token");
            };
            if token.epoch != state.epoch {
                return Response::error(410, "syncStateNotFound", "The sync state is gone");
            }
            token
        }
        None => Token {
            mode: 'i',
            epoch: state.epoch,
            seq: state.log.len(),
            offset: 0,
            cutoff: query
                .get("$filter")
                .map(|filter| {
                    let time = filter.strip_prefix("receivedDateTime ge ").unwrap();
                    stamp::parse(time).unwrap()
                })
                .unwrap_or(0),
            select: query.get("$select").cloned().unwrap_or_default(),
        },
    };
    // The first request's options live in the token, not in later requests.
    let options = HashMap::from([("$select".to_owned(), token.select.clone())]);

    // (message id, upsert?) in the order they are reported.
    let mut entries: Vec<(String, bool)> = Vec::new();
    if token.mode == 'i' {
        let mut present: Vec<&Msg> = state
            .messages
            .iter()
            .filter(|m| m.folder == folder && m.received >= token.cutoff)
            .collect();
        present.sort_by_key(|m| std::cmp::Reverse(m.received_millis()));
        if query.contains_key("$filter") || token.cutoff != 0 {
            present.truncate(5_000);
        }
        entries.extend(present.into_iter().map(|m| (m.id.clone(), true)));
    } else {
        let mut last: Vec<(String, Event)> = Vec::new();
        for change in state
            .log
            .iter()
            .skip(token.seq)
            .filter(|c| c.folder == folder)
        {
            last.retain(|(id, _)| *id != change.id);
            last.push((change.id.clone(), change.event));
        }
        for (id, _) in last {
            let there = state
                .messages
                .iter()
                .find(|m| m.id == id)
                .filter(|m| m.folder == folder);
            match there {
                Some(m) if m.received >= token.cutoff => entries.push((id, true)),
                Some(_) => {}
                None => entries.push((id, false)),
            }
        }
    }

    let end = (token.offset + page).min(entries.len());
    let start = token.offset.min(end);
    let value: Vec<Value> = entries[start..end]
        .iter()
        .map(|(id, upsert)| {
            if *upsert {
                message_json(
                    state.messages.iter().find(|m| m.id == *id).unwrap(),
                    &options,
                )
            } else {
                json!({"id": id, "@removed": {"reason": "deleted"}})
            }
        })
        .collect();
    let mut out = json!({ "value": state.delta_value.take().unwrap_or(value) });
    let link = |token: &Token, key: &str| {
        format!(
            "{}/v1.0/users('u1')/mailFolders('{folder}')/messages/delta?{key}={}",
            state.origin,
            token.encode()
        )
    };
    if end < entries.len() {
        token.offset = end;
        out["@odata.nextLink"] = json!(link(&token, "$skiptoken"));
    } else {
        if token.mode == 'd' {
            // The round is over: the next one starts from here.
            token.seq = state.log.len();
        }
        token.mode = 'd';
        token.offset = 0;
        out["@odata.deltaLink"] = json!(link(&token, "$deltatoken"));
    }
    Response::json(200, &out)
}

impl State {
    /// Adds a rule the way another client would: `rule` holds what the
    /// server would store (`displayName`, `sequence`, `conditions`,
    /// `exceptions`, `actions`, and `isReadOnly` when it is). Returns its id.
    pub(crate) fn add_rule(&mut self, rule: Value) -> String {
        self.counter += 1;
        let id = format!("rule{}", self.counter);
        let Value::Object(mut stored) = rule else {
            panic!("a rule is an object");
        };
        stored.insert("id".to_owned(), json!(id));
        stored.entry("isEnabled").or_insert(json!(true));
        stored.entry("hasError").or_insert(json!(false));
        stored.entry("isReadOnly").or_insert(json!(false));
        stored.entry("conditions").or_insert(json!({}));
        stored.entry("exceptions").or_insert(json!({}));
        self.rules.push(Value::Object(stored));
        id
    }

    /// The ids of the stored rules, in the order they were made.
    pub(crate) fn rule_ids(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter_map(|rule| rule["id"].as_str().map(str::to_owned))
            .collect()
    }

    /// `METHOD target` of every request since the first `skip`, for the
    /// ones that change rules or settings.
    pub(crate) fn writes_since(&self, skip: usize) -> Vec<String> {
        self.requests
            .iter()
            .skip(skip)
            .filter(|request| request.method != "GET")
            .map(|request| format!("{} {}", request.method, request.target))
            .collect()
    }
}

/// The properties of `messageRulePredicates`, as the resource page names
/// them; the server refuses any other.
const PREDICATES: &[&str] = &[
    "bodyContains",
    "bodyOrSubjectContains",
    "categories",
    "fromAddresses",
    "hasAttachments",
    "headerContains",
    "importance",
    "isApprovalRequest",
    "isAutomaticForward",
    "isAutomaticReply",
    "isEncrypted",
    "isMeetingRequest",
    "isMeetingResponse",
    "isNonDeliveryReport",
    "isPermissionControlled",
    "isReadReceipt",
    "isSigned",
    "isVoicemail",
    "messageActionFlag",
    "notSentToMe",
    "recipientContains",
    "senderContains",
    "sensitivity",
    "sentCcMe",
    "sentOnlyToMe",
    "sentToAddresses",
    "sentToMe",
    "sentToOrCcMe",
    "subjectContains",
    "withinSizeRange",
];

/// The properties of `messageRuleActions`.
const ACTIONS: &[&str] = &[
    "assignCategories",
    "copyToFolder",
    "delete",
    "forwardAsAttachmentTo",
    "forwardTo",
    "markAsRead",
    "markImportance",
    "moveToFolder",
    "permanentDelete",
    "redirectTo",
    "stopProcessingRules",
];

fn invalid(message: &str) -> Response {
    Response::error(400, "ErrorInvalidRequest", message)
}

/// Rules live in the Inbox alone.
fn in_inbox(state: &State, folder: &str) -> bool {
    state
        .resolve_folder(folder)
        .is_some_and(|folder| folder.id == INBOX)
}

/// Whether `value` is a list of `recipient` objects with an address.
fn recipients(value: &Value) -> bool {
    value.as_array().is_some_and(|list| {
        list.iter().all(|item| {
            item["emailAddress"]["address"]
                .as_str()
                .is_some_and(|address| !address.is_empty())
        })
    })
}

/// Checks one `messageRulePredicates` or `messageRuleActions` object as the
/// schema does: only known properties, each of its type. A folder must
/// exist.
fn check_properties(state: &State, value: &Value, known: &[&str]) -> Result<(), Response> {
    let Some(object) = value.as_object() else {
        return Err(invalid("a rule part is not an object"));
    };
    for (key, value) in object {
        if !known.contains(&key.as_str()) {
            return Err(invalid(&format!("there is no rule property {key}")));
        }
        let fits = match key.as_str() {
            "bodyContains"
            | "bodyOrSubjectContains"
            | "categories"
            | "headerContains"
            | "recipientContains"
            | "senderContains"
            | "subjectContains"
            | "assignCategories" => value.as_array().is_some_and(|list| {
                list.iter()
                    .all(|text| text.as_str().is_some_and(|text| !text.is_empty()))
            }),
            "fromAddresses"
            | "sentToAddresses"
            | "forwardAsAttachmentTo"
            | "forwardTo"
            | "redirectTo" => recipients(value),
            "withinSizeRange" => value.as_object().is_some_and(|range| {
                range.iter().all(|(key, size)| {
                    matches!(key.as_str(), "minimumSize" | "maximumSize")
                        && size.as_i64().is_some_and(|size| size >= 0)
                })
            }),
            "importance" | "markImportance" | "sensitivity" | "messageActionFlag" => {
                value.is_string()
            }
            "moveToFolder" | "copyToFolder" => {
                let Some(id) = value.as_str() else {
                    return Err(invalid("a folder is named by its id"));
                };
                if state.folders.iter().all(|folder| folder.id != id) {
                    return Err(Response::error(
                        404,
                        "ErrorFolderNotFound",
                        "The specified folder could not be found in the store.",
                    ));
                }
                true
            }
            _ => value.is_boolean(),
        };
        if !fits {
            return Err(invalid(&format!(
                "the rule property {key} has the wrong type"
            )));
        }
    }
    Ok(())
}

/// Whether an `actions` object asks for something.
fn acts(actions: &Value) -> bool {
    actions.as_object().is_some_and(|actions| {
        actions.iter().any(|(_, value)| match value {
            Value::Bool(set) => *set,
            Value::Array(list) => !list.is_empty(),
            Value::Null => false,
            _ => true,
        })
    })
}

/// Checks a `messageRule` request body. `create`: the required properties
/// must be there.
fn check_rule(state: &State, body: &Value, create: bool) -> Result<(), Response> {
    let Some(object) = body.as_object() else {
        return Err(invalid("the body is not an object"));
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "displayName" | "sequence" | "isEnabled" | "conditions" | "exceptions" | "actions"
        ) {
            return Err(invalid(&format!("there is no rule property {key}")));
        }
    }
    if create && (!object.contains_key("displayName") || !object.contains_key("sequence")) {
        return Err(invalid("a rule needs a displayName and a sequence"));
    }
    if object
        .get("displayName")
        .is_some_and(|name| name.as_str().is_none_or(str::is_empty))
    {
        return Err(invalid("a rule needs a name"));
    }
    if object.get("sequence").is_some_and(|sequence| {
        sequence
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .is_none()
    }) {
        return Err(invalid("the sequence is not an Int32"));
    }
    if object
        .get("isEnabled")
        .is_some_and(|enabled| !enabled.is_boolean())
    {
        return Err(invalid("isEnabled is not a boolean"));
    }
    for (key, known) in [
        ("conditions", PREDICATES),
        ("exceptions", PREDICATES),
        ("actions", ACTIONS),
    ] {
        if let Some(part) = object.get(key) {
            check_properties(state, part, known)?;
        }
    }
    if (create || object.contains_key("actions")) && !object.get("actions").is_some_and(acts) {
        return Err(invalid("a rule needs an action"));
    }
    Ok(())
}

fn list_rules(
    state: &State,
    folder: &str,
    query: &HashMap<String, String>,
    path: &str,
) -> Response {
    if !in_inbox(state, folder) {
        return Response::not_found();
    }
    Response::json(200, &paged(state.rules.clone(), query, path, state))
}

fn create_rule(state: &mut State, folder: &str, body: &Value) -> Response {
    if !in_inbox(state, folder) {
        return Response::not_found();
    }
    if let Err(response) = check_rule(state, body, true) {
        return response;
    }
    let id = state.add_rule(body.clone());
    let rule = state.rules.last().cloned().unwrap_or(Value::Null);
    debug_assert_eq!(rule["id"], id);
    Response::json(201, &rule)
}

fn patch_rule(state: &mut State, folder: &str, id: &str, body: &Value) -> Response {
    if !in_inbox(state, folder) {
        return Response::not_found();
    }
    let Some(at) = state.rules.iter().position(|rule| rule["id"] == id) else {
        return Response::not_found();
    };
    if state.rules[at]["isReadOnly"] == true {
        return Response::error(403, "ErrorAccessDenied", "The rule is read-only.");
    }
    if let Err(response) = check_rule(state, body, false) {
        return response;
    }
    // A part sent again replaces the whole part: forwarding that a rule
    // had is gone when `actions` names something else.
    if let (Some(rule), Some(update)) = (state.rules[at].as_object_mut(), body.as_object()) {
        for (key, value) in update {
            rule.insert(key.clone(), value.clone());
        }
    }
    Response::json(200, &state.rules[at])
}

fn delete_rule(state: &mut State, folder: &str, id: &str) -> Response {
    if !in_inbox(state, folder) {
        return Response::not_found();
    }
    let Some(at) = state.rules.iter().position(|rule| rule["id"] == id) else {
        return Response::not_found();
    };
    if state.rules[at]["isReadOnly"] == true {
        return Response::error(403, "ErrorAccessDenied", "The rule is read-only.");
    }
    state.rules.remove(at);
    Response::empty(204)
}

fn automatic_replies_json(state: &State) -> Value {
    let mut out = state.automatic_replies.clone();
    out["@odata.context"] = json!(
        "https://graph.microsoft.com/v1.0/$metadata#Me/mailboxSettings/automaticRepliesSetting"
    );
    out
}

/// Seconds since the epoch of a `dateTimeTimeZone` in UTC, when it is one:
/// `dateTime` carries no zone designator (the zone is its own property).
fn moment(value: &Value) -> Option<i64> {
    if value["timeZone"] != "UTC" {
        return None;
    }
    let text = value["dateTime"].as_str()?;
    if text.ends_with(['Z', 'z']) {
        return None;
    }
    stamp::parse(&format!("{text}Z"))
}

fn patch_mailbox_settings(state: &mut State, body: &Value) -> Response {
    let Some(object) = body.as_object() else {
        return invalid("the body is not an object");
    };
    for key in object.keys() {
        if key != "automaticRepliesSetting" {
            return invalid(&format!("the fake does not know the setting {key}"));
        }
    }
    let Some(update) = object
        .get("automaticRepliesSetting")
        .and_then(Value::as_object)
    else {
        return invalid("automaticRepliesSetting is not an object");
    };
    let mut merged = state.automatic_replies.clone();
    for (key, value) in update {
        let canonical = |names: &[&'static str]| {
            value
                .as_str()
                .and_then(|text| names.iter().find(|name| name.eq_ignore_ascii_case(text)))
                .map(|name| json!(name))
        };
        let accepted = match key.as_str() {
            "status" => canonical(&["disabled", "alwaysEnabled", "scheduled"]),
            "externalAudience" => canonical(&["none", "contactsOnly", "all"]),
            "internalReplyMessage" | "externalReplyMessage" => {
                value.is_string().then(|| value.clone())
            }
            "scheduledStartDateTime" | "scheduledEndDateTime" => {
                moment(value).map(|_| value.clone())
            }
            _ => return invalid(&format!("there is no automatic reply property {key}")),
        };
        let Some(accepted) = accepted else {
            return invalid(&format!("the automatic reply property {key} is not valid"));
        };
        merged[key] = accepted;
    }
    if merged["status"] == "scheduled" {
        let (start, end) = (
            moment(&merged["scheduledStartDateTime"]),
            moment(&merged["scheduledEndDateTime"]),
        );
        match (start, end) {
            (Some(start), Some(end)) if start < end => {}
            _ => {
                return Response::error(
                    400,
                    "ErrorInvalidRequest",
                    "The scheduled start time must be before the end time.",
                );
            }
        }
    }
    state.automatic_replies = merged;
    Response::json(
        200,
        &json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#Me/mailboxSettings",
            "automaticRepliesSetting": state.automatic_replies,
        }),
    )
}
