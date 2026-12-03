//! A CardDAV server on loopback HTTP for the tests. One address book, found
//! the way a real server is: through `/.well-known/carddav`, a principal and
//! an address book home. It versions every change like a server with
//! `sync-collection` does, or, switched off, like one that has a change tag
//! only, and it holds the `If-Match` and `If-None-Match` of a write to the
//! entity tag.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

pub(crate) const HOME: &str = "/dav/books/ada/";
pub(crate) const BOOK: &str = "/dav/books/ada/main/";

struct Card {
    etag: String,
    vcard: String,
    revision: u64,
}

struct State {
    cards: BTreeMap<String, Card>,
    /// The cards removed, and the revision that removed each.
    removed: Vec<(String, u64)>,
    revision: u64,
    sync_collection: bool,
    multiget: bool,
    /// How many changes a `sync-collection` answer holds at most.
    page: Option<usize>,
    /// The `Authorization` header every request must carry.
    authorization: Option<String>,
    /// Leaves the entity tag out of the answer to a write.
    silent_puts: bool,
    /// `METHOD path` of every request.
    log: Vec<String>,
}

struct Request {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn reply(status: u16, body: String) -> Reply {
    Reply {
        status,
        headers: vec![("Content-Type".to_owned(), "application/xml".to_owned())],
        body,
    }
}

fn plain(status: u16) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: String::new(),
    }
}

pub(crate) struct Dav {
    pub(crate) url: String,
    address: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

fn locked(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Dav {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(State {
            cards: BTreeMap::new(),
            removed: Vec::new(),
            revision: 0,
            sync_collection: true,
            multiget: true,
            page: None,
            authorization: None,
            silent_puts: false,
            log: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let state = Arc::clone(&state);
                    thread::spawn(move || {
                        // A client that left mid-request is nothing to report.
                        drop(serve(stream, &state));
                    });
                }
            });
        }
        Self {
            url: format!("http://{address}"),
            address,
            state,
            stop,
        }
    }

    /// The URL of the address book.
    pub(crate) fn book(&self) -> String {
        format!("{}{BOOK}", self.url)
    }

    /// The URL of the card called `name` in the address book.
    pub(crate) fn card_url(&self, name: &str) -> String {
        format!("{}{BOOK}{name}", self.url)
    }

    /// Somebody else writes the card; returns its entity tag.
    pub(crate) fn write(&self, name: &str, vcard: &str) -> String {
        let mut state = locked(&self.state);
        state.write(name, vcard)
    }

    /// Somebody else removes the card.
    pub(crate) fn remove(&self, name: &str) {
        let mut state = locked(&self.state);
        state.remove(name);
    }

    /// The entity tag and the text of the card.
    pub(crate) fn card(&self, name: &str) -> Option<(String, String)> {
        let state = locked(&self.state);
        let card = state.cards.get(name)?;
        Some((card.etag.clone(), card.vcard.clone()))
    }

    pub(crate) fn log(&self) -> Vec<String> {
        locked(&self.state).log.clone()
    }

    pub(crate) fn clear_log(&self) {
        locked(&self.state).log.clear();
    }

    /// Serves like a server without `sync-collection`.
    pub(crate) fn without_sync_collection(&self) {
        locked(&self.state).sync_collection = false;
    }

    /// Serves like a server without `addressbook-multiget`.
    pub(crate) fn without_multiget(&self) {
        locked(&self.state).multiget = false;
    }

    /// Cuts a `sync-collection` answer after `changes` changes.
    pub(crate) fn page_of(&self, changes: usize) {
        locked(&self.state).page = Some(changes);
    }

    /// Does not say the entity tag after a write.
    pub(crate) fn silent_puts(&self) {
        locked(&self.state).silent_puts = true;
    }

    /// Answers 401 unless the request has this `Authorization` header.
    pub(crate) fn require_authorization(&self, value: &str) {
        locked(&self.state).authorization = Some(value.to_owned());
    }
}

impl Drop for Dav {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accepting thread so that it sees the flag.
        drop(TcpStream::connect(&self.address));
    }
}

fn serve(stream: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let answer = route(&mut locked(state), &request);
    let reason = match answer.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        301 => "Moved Permanently",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        412 => "Precondition Failed",
        501 => "Not Implemented",
        _ => "Status",
    };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        answer.status,
        answer.body.len()
    );
    for (name, value) in &answer.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(&answer.body);
    let mut stream = stream;
    stream.write_all(out.as_bytes())?;
    stream.flush()
}

impl State {
    fn write(&mut self, name: &str, vcard: &str) -> String {
        self.revision += 1;
        let etag = format!("\"e{}\"", self.revision);
        self.removed.retain(|(removed, _)| removed != name);
        self.cards.insert(
            name.to_owned(),
            Card {
                etag: etag.clone(),
                vcard: vcard.to_owned(),
                revision: self.revision,
            },
        );
        etag
    }

    fn remove(&mut self, name: &str) {
        self.revision += 1;
        if self.cards.remove(name).is_some() {
            self.removed.push((name.to_owned(), self.revision));
        }
    }
}

fn multistatus(members: &str) -> Reply {
    reply(
        207,
        format!(
            r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{members}</d:multistatus>"#
        ),
    )
}

fn found(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = text.find(start)? + start.len();
    let rest = text.get(from..)?;
    let to = rest.find(end)?;
    rest.get(..to)
}

fn route(state: &mut State, request: &Request) -> Reply {
    state
        .log
        .push(format!("{} {}", request.method, request.path));
    if let Some(required) = &state.authorization
        && request.headers.get("authorization") != Some(required)
    {
        let mut answer = plain(401);
        answer.headers.push((
            "WWW-Authenticate".to_owned(),
            "Basic realm=\"dav\"".to_owned(),
        ));
        return answer;
    }
    let principal = "<d:current-user-principal><d:href>/dav/principals/ada/</d:href></d:current-user-principal>";
    match request.path.as_str() {
        "/.well-known/carddav" => {
            let mut answer = plain(301);
            answer
                .headers
                .push(("Location".to_owned(), "/dav/".to_owned()));
            answer
        }
        "/dav/" => multistatus(&found(
            "/dav/",
            &format!("<d:resourcetype><d:collection/></d:resourcetype>{principal}"),
        )),
        "/dav/principals/ada/" => multistatus(&found(
            "/dav/principals/ada/",
            &format!(
                "<c:addressbook-home-set><d:href>{HOME}</d:href></c:addressbook-home-set>{principal}"
            ),
        )),
        HOME if request
            .headers
            .get("depth")
            .is_none_or(|depth| depth == "0") =>
        {
            multistatus(&found(
                HOME,
                &format!(
                    "<d:resourcetype><d:collection/></d:resourcetype><d:displayname>Home</d:displayname>{principal}"
                ),
            ))
        }
        HOME => {
            let mut members = found(
                HOME,
                "<d:resourcetype><d:collection/></d:resourcetype><d:displayname>Home</d:displayname>",
            );
            members.push_str(&found(
                BOOK,
                "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype><d:displayname>Friends</d:displayname>",
            ));
            members.push_str(&found(
                "/dav/books/ada/inbox/",
                "<d:resourcetype><d:collection/></d:resourcetype><d:displayname>Inbox</d:displayname>",
            ));
            multistatus(&members)
        }
        BOOK => book(state, request),
        path => match path.strip_prefix(BOOK) {
            Some(name) if !name.is_empty() => card(state, request, name),
            _ => plain(404),
        },
    }
}

fn book(state: &mut State, request: &Request) -> Reply {
    match request.method.as_str() {
        "PROPFIND" => {
            let depth = request.headers.get("depth").map_or("0", String::as_str);
            if request.body.contains("getctag") {
                return multistatus(&found(
                    BOOK,
                    &format!(
                        "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype><d:displayname>Friends</d:displayname><cs:getctag>ctag-{}</cs:getctag>",
                        state.revision
                    ),
                ));
            }
            if depth == "1" {
                let mut members = found(BOOK, "<d:resourcetype><d:collection/></d:resourcetype>");
                for (name, card) in &state.cards {
                    members.push_str(&found(
                        &format!("{BOOK}{name}"),
                        &format!("<d:getetag>{}</d:getetag><d:resourcetype/>", card.etag),
                    ));
                }
                return multistatus(&members);
            }
            multistatus(&found(
                BOOK,
                "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype><d:displayname>Friends</d:displayname>",
            ))
        }
        "REPORT" if request.body.contains("sync-collection") => sync_collection(state, request),
        "REPORT" if request.body.contains("addressbook-multiget") => {
            if !state.multiget {
                return plain(501);
            }
            let mut members = String::new();
            let mut rest = request.body.as_str();
            while let Some(href) = between(rest, "<D:href>", "</D:href>") {
                let name = href.strip_prefix(BOOK).unwrap_or(href);
                match state.cards.get(name) {
                    Some(card) => members.push_str(&found(
                        href,
                        &format!(
                            "<d:getetag>{}</d:getetag><c:address-data><![CDATA[{}]]></c:address-data>",
                            card.etag, card.vcard
                        ),
                    )),
                    None => members.push_str(&format!(
                        "<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>"
                    )),
                }
                let skip = rest.find("</D:href>").map_or(rest.len(), |at| at + 9);
                rest = rest.get(skip..).unwrap_or_default();
            }
            multistatus(&members)
        }
        _ => plain(501),
    }
}

fn sync_collection(state: &State, request: &Request) -> Reply {
    if !state.sync_collection {
        return plain(501);
    }
    let token = between(&request.body, "<D:sync-token>", "</D:sync-token>").unwrap_or_default();
    let since = if token.is_empty() {
        0
    } else if let Some(revision) = token.strip_prefix("tok-").and_then(|n| n.parse().ok()) {
        revision
    } else {
        return reply(
            403,
            r#"<d:error xmlns:d="DAV:"><d:valid-sync-token/></d:error>"#.to_owned(),
        );
    };
    // Every change since, oldest first: `(revision, name, card)`.
    let mut changes: Vec<(u64, &str, Option<&Card>)> = state
        .cards
        .iter()
        .filter(|(_, card)| card.revision > since)
        .map(|(name, card)| (card.revision, name.as_str(), Some(card)))
        .collect();
    if since > 0 {
        changes.extend(
            state
                .removed
                .iter()
                .filter(|(_, revision)| *revision > since)
                .map(|(name, revision)| (*revision, name.as_str(), None)),
        );
    }
    changes.sort_by_key(|(revision, _, _)| *revision);
    let mut next = state.revision;
    let mut truncated = false;
    if let Some(page) = state.page
        && changes.len() > page
    {
        changes.truncate(page);
        next = changes.last().map_or(since, |(revision, _, _)| *revision);
        truncated = true;
    }
    let mut members = String::new();
    for (_, name, card) in changes {
        match card {
            Some(card) => members.push_str(&found(
                &format!("{BOOK}{name}"),
                &format!("<d:getetag>{}</d:getetag>", card.etag),
            )),
            None => members.push_str(&format!(
                "<d:response><d:href>{BOOK}{name}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>"
            )),
        }
    }
    if truncated {
        members.push_str(&format!(
            "<d:response><d:href>{BOOK}</d:href><d:status>HTTP/1.1 507 Insufficient Storage</d:status></d:response>"
        ));
    }
    members.push_str(&format!("<d:sync-token>tok-{next}</d:sync-token>"));
    multistatus(&members)
}

fn card(state: &mut State, request: &Request, name: &str) -> Reply {
    let held = state.cards.get(name).map(|card| card.etag.clone());
    match request.method.as_str() {
        "GET" => match state.cards.get(name) {
            Some(card) => {
                let mut answer = plain(200);
                answer.headers.push(("ETag".to_owned(), card.etag.clone()));
                answer
                    .headers
                    .push(("Content-Type".to_owned(), "text/vcard".to_owned()));
                answer.body.clone_from(&card.vcard);
                answer
            }
            None => plain(404),
        },
        "PUT" => {
            let if_match = request.headers.get("if-match");
            let if_none_match = request.headers.get("if-none-match");
            let holds = match (if_match, if_none_match, &held) {
                (Some(wanted), _, Some(held)) => wanted == "*" || wanted == held,
                (Some(_), _, None) => false,
                (None, Some(wanted), held) if wanted == "*" => held.is_none(),
                _ => true,
            };
            if !holds {
                return plain(412);
            }
            let etag = state.write(name, &request.body);
            let mut answer = plain(if held.is_some() { 204 } else { 201 });
            if !state.silent_puts {
                answer.headers.push(("ETag".to_owned(), etag));
            }
            answer
        }
        "DELETE" => {
            let Some(held) = held else {
                return plain(404);
            };
            if let Some(wanted) = request.headers.get("if-match")
                && wanted != "*"
                && *wanted != held
            {
                return plain(412);
            }
            state.remove(name);
            plain(204)
        }
        _ => plain(501),
    }
}
