//! A Gmail settings server on loopback HTTP for the tests: labels, filters
//! and the vacation responder in memory. It refuses what Gmail refuses (a
//! filter without criteria or action, a second user label, a label that does
//! not exist, an unverified forwarding address, a filter made twice, a
//! vacation reply that is empty or ends before it starts) and keeps a log of
//! every request, so a test can tell that a refused rule changed nothing.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fluxmail_net::Network;
use serde_json::{Value, json};

use crate::http::Http;

/// The only access token the server accepts.
pub(crate) const TOKEN: &str = "test-token";

const SYSTEM_LABELS: [&str; 9] = [
    "INBOX",
    "SPAM",
    "TRASH",
    "UNREAD",
    "STARRED",
    "IMPORTANT",
    "SENT",
    "DRAFT",
    "CHAT",
];

pub(crate) struct State {
    /// The user labels as `(id, name)`.
    pub(crate) labels: Vec<(String, String)>,
    pub(crate) filters: Vec<Value>,
    pub(crate) vacation: Value,
    /// The forwarding addresses the account has verified.
    pub(crate) verified: Vec<String>,
    /// `METHOD path` of every request, in order.
    pub(crate) requests: Vec<String>,
    counter: u32,
}

impl State {
    /// A filter made elsewhere (the web interface), with this id.
    pub(crate) fn add_filter(&mut self, id: &str, criteria: Value, action: Value) {
        self.filters
            .push(json!({"id": id, "criteria": criteria, "action": action}));
    }

    /// The requests that changed something.
    pub(crate) fn changes(&self) -> Vec<&str> {
        self.requests
            .iter()
            .map(String::as_str)
            .filter(|request| !request.starts_with("GET "))
            .collect()
    }

    /// The filter ids, in the order Gmail lists them.
    pub(crate) fn filter_ids(&self) -> Vec<&str> {
        self.filters
            .iter()
            .filter_map(|filter| filter["id"].as_str())
            .collect()
    }
}

pub(crate) struct FakeGmail {
    port: u16,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl FakeGmail {
    /// A server with the user labels `Label_1` (Work) and `Label_2`
    /// (Receipts), and `boss@example.com` verified for forwarding.
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            labels: vec![
                ("Label_1".to_owned(), "Work".to_owned()),
                ("Label_2".to_owned(), "Receipts".to_owned()),
            ],
            filters: Vec::new(),
            vacation: json!({"enableAutoReply": false}),
            verified: vec!["boss@example.com".to_owned()],
            requests: Vec::new(),
            counter: 0,
        }));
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

    /// A client of this server, signed in with [`TOKEN`].
    pub(crate) fn http(&self) -> Http {
        Http::new(
            &Network::new(),
            &format!("http://127.0.0.1:{}", self.port),
            TOKEN,
            false,
        )
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl Drop for FakeGmail {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop so that it sees the flag.
        drop(TcpStream::connect(("127.0.0.1", self.port)));
    }
}

fn serve(stream: TcpStream, state: &Mutex<State>) {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return;
    };
    let (method, path) = (method.to_owned(), path.to_owned());
    let mut length = 0;
    let mut authorized = false;
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorized = value.trim() == format!("Bearer {TOKEN}");
            }
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (status, reply) = if authorized {
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {path}"));
        route(&mut state, &method, &path, &body)
    } else {
        (401, error(401, "authError", "bad token"))
    };
    let payload = if status == 204 {
        String::new()
    } else {
        reply.to_string()
    };
    write!(
        writer,
        "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .ok();
}

fn error(status: u16, reason: &str, message: &str) -> Value {
    json!({"error": {"code": status, "message": message,
        "errors": [{"reason": reason, "message": message}]}})
}

fn bad_request(message: &str) -> (u16, Value) {
    (400, error(400, "invalidArgument", message))
}

fn route(state: &mut State, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    match (method, path) {
        ("GET", "/labels") => {
            let mut labels: Vec<Value> = SYSTEM_LABELS
                .iter()
                .map(|id| json!({"id": id, "name": id, "type": "system"}))
                .collect();
            labels.extend(
                state
                    .labels
                    .iter()
                    .map(|(id, name)| json!({"id": id, "name": name, "type": "user"})),
            );
            (200, json!({ "labels": labels }))
        }
        ("GET", "/settings/filters") if state.filters.is_empty() => (200, json!({})),
        ("GET", "/settings/filters") => (200, json!({"filter": state.filters})),
        ("POST", "/settings/filters") => create_filter(state, body),
        ("DELETE", path) if path.starts_with("/settings/filters/") => {
            let id = path.trim_start_matches("/settings/filters/");
            let before = state.filters.len();
            state.filters.retain(|filter| filter["id"] != id);
            if state.filters.len() == before {
                (404, error(404, "notFound", "Filter not found"))
            } else {
                (204, Value::Null)
            }
        }
        ("GET", "/settings/vacation") => (200, state.vacation.clone()),
        ("PUT", "/settings/vacation") => put_vacation(state, body),
        _ => (
            404,
            error(404, "notFound", &format!("no route for {method} {path}")),
        ),
    }
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn create_filter(state: &mut State, mut filter: Value) -> (u16, Value) {
    let has = |value: &Value, key: &str| match &value[key] {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => true,
    };
    let criteria = &filter["criteria"];
    let action = &filter["action"];
    if ![
        "from",
        "to",
        "subject",
        "query",
        "negatedQuery",
        "hasAttachment",
        "size",
    ]
    .iter()
    .any(|key| has(criteria, key))
    {
        return bad_request("Filter has empty criteria");
    }
    if !["addLabelIds", "removeLabelIds", "forward"]
        .iter()
        .any(|key| has(action, key))
    {
        return bad_request("Filter has empty action");
    }
    if has(criteria, "size") != has(criteria, "sizeComparison") {
        return bad_request("size and sizeComparison go together");
    }
    let known =
        |id: &str| SYSTEM_LABELS.contains(&id) || state.labels.iter().any(|(label, _)| label == id);
    let added = strings(&action["addLabelIds"]);
    let removed = strings(&action["removeLabelIds"]);
    if added.iter().chain(&removed).any(|id| !known(id)) {
        return bad_request("Invalid label");
    }
    let user_labels = added
        .iter()
        .filter(|id| state.labels.iter().any(|(label, _)| label == *id))
        .count();
    if user_labels > 1 {
        return bad_request("Only one user label is allowed per filter");
    }
    if let Some(address) = action["forward"].as_str()
        && !state.verified.iter().any(|verified| verified == address)
    {
        return (
            400,
            error(400, "failedPrecondition", "Invalid forwarding address"),
        );
    }
    if state.filters.iter().any(|existing| {
        existing["criteria"] == filter["criteria"] && existing["action"] == filter["action"]
    }) {
        return bad_request("Filter already exists");
    }
    state.counter += 1;
    filter["id"] = json!(format!("filter-{}", state.counter));
    state.filters.push(filter.clone());
    (200, filter)
}

fn put_vacation(state: &mut State, body: Value) -> (u16, Value) {
    let filled = |key: &str| body[key].as_str().is_some_and(|text| !text.is_empty());
    if body["enableAutoReply"] == true
        && !(filled("responseSubject")
            || filled("responseBodyPlainText")
            || filled("responseBodyHtml"))
    {
        return bad_request("Either the response subject or the response body must be set");
    }
    let millis = |key: &str| body[key].as_str().and_then(|text| text.parse::<i64>().ok());
    for key in ["startTime", "endTime"] {
        if !body[key].is_null() && millis(key).is_none() {
            return bad_request("Times are Unix milliseconds in a string");
        }
    }
    if let (Some(start), Some(end)) = (millis("startTime"), millis("endTime"))
        && start >= end
    {
        return bad_request("startTime must precede endTime");
    }
    state.vacation = body.clone();
    (200, body)
}
