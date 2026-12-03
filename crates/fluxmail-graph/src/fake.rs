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

/// The only access token the server accepts.
pub(crate) const TOKEN: &str = "test-token";

pub(crate) const ROOT: &str = "root-id";
pub(crate) const INBOX: &str = "inbox-id";
pub(crate) const DRAFTS: &str = "drafts-id";
pub(crate) const SENT: &str = "sent-id";
pub(crate) const TRASH: &str = "trash-id";
pub(crate) const JUNK: &str = "junk-id";

pub(crate) struct Folder {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) parent: String,
    pub(crate) hidden: bool,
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
    pub(crate) sent: i64,
    pub(crate) read: bool,
    pub(crate) flagged: bool,
    pub(crate) draft: bool,
    pub(crate) categories: Vec<String>,
    pub(crate) verb: Option<i64>,
    pub(crate) size: i64,
    pub(crate) message_id: String,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) references: Option<String>,
    pub(crate) preview: String,
    pub(crate) attachments: Vec<(String, Vec<u8>)>,
    pub(crate) raw: Vec<u8>,
    pub(crate) conversation: String,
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
    /// Apply the next copy normally, then omit its subresponse.
    pub(crate) omit_copy_answer: bool,
    /// A move gives the message a new id, as Graph does without the
    /// stable-id preference.
    pub(crate) renumber_on_move: bool,
    /// The next request waits at this gate.
    pub(crate) hold: Option<Arc<Gate>>,
    /// The most items Graph puts on a page, whatever `$top` asks.
    pub(crate) page_cap: usize,
    /// The MIME messages `sendMail` received.
    pub(crate) sent_mail: Vec<Vec<u8>>,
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
            omit_copy_answer: false,
            renumber_on_move: false,
            hold: None,
            sent_mail: Vec::new(),
            page_cap: usize::MAX,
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
            sent: received - 5,
            read: false,
            flagged: false,
            draft: false,
            categories: Vec::new(),
            verb: None,
            size: 2048,
            message_id: format!("<{id}@example.com>"),
            in_reply_to: None,
            references: None,
            preview: format!("preview of {subject}"),
            attachments: Vec::new(),
            raw: format!("Subject: {subject}\r\n\r\nbody of {id}\r\n").into_bytes(),
            conversation: format!("conv-{id}"),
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

    /// How many HTTP requests (a batch is one) went to `needle`-matching
    /// targets.
    pub(crate) fn count(&self, needle: &str) -> usize {
        self.requests
            .iter()
            .filter(|r| r.target.contains(needle))
            .count()
    }

    fn record(&mut self, folder: &str, id: &str, event: Event) {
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
        410 => "Gone",
        429 => "Too Many Requests",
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
    if let Some((remaining, seconds)) = state.throttle {
        state.throttle = (remaining > 1).then_some((remaining - 1, seconds));
        let mut response = Response::error(429, "TooManyRequests", "slow down");
        response
            .headers
            .push(("Retry-After".into(), seconds.to_string()));
        return response;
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
    let (_, response) = route(
        &mut state,
        &request.method,
        &path,
        &query,
        &prefer,
        &content_type,
        &request.body,
    );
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
    let mut responses = Vec::new();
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
        if let Some(seconds) = state.throttle_batched {
            responses.push(json!({
                "id": id, "status": 429,
                "headers": {"Retry-After": seconds.to_string()},
                "body": {"error": {"code": "TooManyRequests", "message": "slow down"}}
            }));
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
        if path.ends_with("/copy")
            && (200..300).contains(&status)
            && std::mem::take(&mut state.omit_copy_answer)
        {
            continue;
        }
        let body = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
        responses.push(json!({"id": id, "status": status, "body": body}));
    }
    Response::json(200, &json!({ "responses": responses }))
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
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let json_body = || serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let response = match (method, segments.as_slice()) {
        ("GET", ["me", "mailFolders"]) => folder_list(state, ROOT, query, path),
        ("POST", ["me", "mailFolders"]) => create_folder(state, ROOT, &json_body()),
        ("GET", ["me", "mailFolders", id]) => match state.resolve_folder(id) {
            Some(folder) => Response::json(200, &folder_json(state, folder, query)),
            None => Response::not_found(),
        },
        ("PATCH", ["me", "mailFolders", id]) => patch_folder(state, id, &json_body()),
        ("GET", ["me", "mailFolders", id, "childFolders"]) => folder_list(state, id, query, path),
        ("POST", ["me", "mailFolders", id, "childFolders"]) => {
            create_folder(state, id, &json_body())
        }
        ("POST", ["me", "mailFolders", id, "move"]) => move_folder(state, id, &json_body()),
        ("POST", ["me", "mailFolders", id, "permanentDelete"]) => delete_folder(state, id),
        ("GET", ["me", "mailFolders", id, "messages"]) => {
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
        ("GET", ["me", "messages", id, "attachments", part, "$value"]) => {
            attachment(state, id, part)
        }
        ("POST", ["me", "sendMail"]) => send_mail(state, content_type, body),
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

fn folder_list(
    state: &State,
    parent: &str,
    query: &HashMap<String, String>,
    path: &str,
) -> Response {
    let hidden = query
        .get("includeHiddenFolders")
        .is_some_and(|v| v == "true");
    let items: Vec<Value> = state
        .folders
        .iter()
        .filter(|f| f.parent == parent && (hidden || !f.hidden))
        .map(|f| folder_json(state, f, query))
        .collect();
    Response::json(200, &paged(items, query, path, state))
}

fn create_folder(state: &mut State, parent: &str, body: &Value) -> Response {
    state.counter += 1;
    let id = format!("f{}", state.counter);
    let name = body["displayName"].as_str().unwrap().to_owned();
    state.folder(&id, &name, parent);
    let folder = state.folders.last().unwrap();
    Response::json(201, &folder_json(state, folder, &HashMap::new()))
}

fn patch_folder(state: &mut State, id: &str, body: &Value) -> Response {
    match state.folders.iter_mut().find(|f| f.id == id) {
        Some(folder) => {
            if let Some(name) = body["displayName"].as_str() {
                folder.name = name.to_owned();
            }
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
        "isRead": m.read,
        "isDraft": m.draft,
        "hasAttachments": !m.attachments.is_empty(),
        "flag": {"flagStatus": if m.flagged { "flagged" } else { "notFlagged" }},
        "categories": m.categories,
        "parentFolderId": m.folder,
    });
    let mut out = select(all, query);
    if query
        .get("$expand")
        .is_some_and(|expand| expand.contains("singleValueExtendedProperties"))
    {
        let mut properties = vec![json!({"id": "Integer 0x0E08", "value": m.size.to_string()})];
        if let Some(verb) = m.verb {
            properties.push(json!({"id": "Integer 0x1081", "value": verb.to_string()}));
        }
        if let Some(parent) = &m.in_reply_to {
            properties.push(json!({"id": "String 0x1042", "value": parent}));
        }
        if let Some(references) = &m.references {
            properties.push(json!({"id": "String 0x1039", "value": references}));
        }
        out["singleValueExtendedProperties"] = json!(properties);
    }
    out
}

/// Evaluates the `$filter`s the client sends: clauses joined by ` and `.
fn passes(m: &Msg, filter: &str) -> bool {
    filter.split(" and ").all(|clause| {
        if let Some(time) = clause.strip_prefix("receivedDateTime ge ") {
            m.received >= stamp::parse(time).unwrap()
        } else if let Some(time) = clause.strip_prefix("receivedDateTime lt ") {
            m.received < stamp::parse(time).unwrap()
        } else if let Some(value) = clause.strip_prefix("isRead eq ") {
            m.read == (value == "true")
        } else if let Some(value) = clause.strip_prefix("hasAttachments eq ") {
            !m.attachments.is_empty() == (value == "true")
        } else if clause == "flag/flagStatus eq 'flagged'" {
            m.flagged
        } else if clause == "flag/flagStatus ne 'flagged'" {
            !m.flagged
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
    messages.sort_by_key(|m| std::cmp::Reverse(m.received));
    let items = messages
        .into_iter()
        .map(|m| message_json(m, query))
        .collect();
    Response::json(200, &paged(items, query, path, state))
}

fn decode_mime(content_type: &str, body: &[u8]) -> Result<Vec<u8>, Response> {
    if !content_type.starts_with("text/plain") {
        return Err(Response::error(400, "BadRequest", "MIME needs text/plain"));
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
    message.raw = raw;
    // Graph files an uploaded message as a draft, and a draft counts as read.
    message.draft = true;
    message.read = true;
    Response::json(201, &message_json(message, &HashMap::new()))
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
    if let Some(read) = body["isRead"].as_bool() {
        message.read = read;
    }
    if let Some(status) = body["flag"]["flagStatus"].as_str() {
        message.flagged = status == "flagged";
    }
    if let Some(categories) = body["categories"].as_array() {
        message.categories = categories
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect();
    }
    if let Some(properties) = body["singleValueExtendedProperties"].as_array() {
        for property in properties {
            assert_eq!(property["id"], "Integer 0x1081");
            message.verb = property["value"].as_str().unwrap().parse().ok();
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

/// Delta tokens: `{mode}.{epoch}.{seq}.{offset}.{cutoff}.{expand}.{hex select}`.
/// `mode` is `i` while the first round pages, `d` for later rounds; `seq` is
/// how much of the change log the round starts from; `cutoff` is the
/// `receivedDateTime ge` filter (0: none); the select and expand of the
/// first request ride along, as they do in Graph's links.
struct Token {
    mode: char,
    epoch: u32,
    seq: usize,
    offset: usize,
    cutoff: i64,
    expand: bool,
    select: String,
}

impl Token {
    fn encode(&self) -> String {
        let select: String = self.select.bytes().map(|b| format!("{b:02x}")).collect();
        format!(
            "{}.{}.{}.{}.{}.{}.{}",
            self.mode,
            self.epoch,
            self.seq,
            self.offset,
            self.cutoff,
            u8::from(self.expand),
            select
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mode = parts.next()?.chars().next()?;
        let epoch = parts.next()?.parse().ok()?;
        let seq = parts.next()?.parse().ok()?;
        let offset = parts.next()?.parse().ok()?;
        let cutoff = parts.next()?.parse().ok()?;
        let expand = parts.next()? == "1";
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
            expand,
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
            expand: query
                .get("$expand")
                .is_some_and(|e| e.contains("singleValueExtendedProperties")),
            select: query.get("$select").cloned().unwrap_or_default(),
        },
    };
    // The first request's options live in the token, not in later requests.
    let mut options = HashMap::new();
    options.insert("$select".to_owned(), token.select.clone());
    if token.expand {
        options.insert(
            "$expand".to_owned(),
            "singleValueExtendedProperties".to_owned(),
        );
    }

    // (message id, upsert?) in the order they are reported.
    let mut entries: Vec<(String, bool)> = Vec::new();
    if token.mode == 'i' {
        let mut present: Vec<&Msg> = state
            .messages
            .iter()
            .filter(|m| m.folder == folder && m.received >= token.cutoff)
            .collect();
        present.sort_by_key(|m| std::cmp::Reverse(m.received));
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
    let mut out = json!({ "value": value });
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
