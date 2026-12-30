//! A CardDAV server on loopback HTTP for the tests. One address book, found
//! the way a real server is: through `/.well-known/carddav`, a principal and
//! an address book home. It versions every change like a server with
//! `sync-collection` does, or, switched off, like one that has a change tag
//! only, and it holds the `If-Match` and `If-None-Match` of a write to the
//! entity tag.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use md4::{Digest as _, Md4};
use md5::Md5;
use sha2::Sha256;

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
    well_known_location: String,
    /// Leaves the entity tag out of the answer to a write.
    silent_puts: bool,
    /// `METHOD path` of every request.
    log: Vec<String>,
    /// Cards every answer about them fails for.
    broken: BTreeSet<String>,
    /// Cards `addressbook-multiget` fails for, and `GET` does not.
    broken_in_reports: BTreeSet<String>,
    /// Cards every request about them, or naming them, is answered with
    /// this status.
    failing: BTreeMap<String, u16>,
    /// What an unknown sync token is answered with.
    unknown_token: u16,
    /// A Digest login every request must carry.
    digest: Option<DigestRule>,
    /// An NTLM login every connection must complete.
    ntlm: Option<NtlmRule>,
    /// Keeps connections open after an answer, as NTLM needs.
    keep_alive: bool,
    /// The `Authorization` header of every request that had one.
    authorizations: Vec<String>,
}

struct DigestRule {
    /// `MD5` or `SHA-256`.
    algorithm: &'static str,
    nonce: String,
    /// The nonce counts that went by, to see them rise.
    counts: Vec<u32>,
}

struct NtlmRule {
    user: &'static str,
    domain: &'static str,
    password: &'static str,
}

/// What the server knows of one connection.
#[derive(Default)]
struct Conn {
    /// The NEGOTIATE and CHALLENGE messages of a login under way.
    pending: Option<(Vec<u8>, Vec<u8>)>,
    authenticated: bool,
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
            well_known_location: "/dav/".to_owned(),
            silent_puts: false,
            log: Vec::new(),
            broken: BTreeSet::new(),
            broken_in_reports: BTreeSet::new(),
            failing: BTreeMap::new(),
            unknown_token: 403,
            digest: None,
            ntlm: None,
            keep_alive: false,
            authorizations: Vec::new(),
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

    /// Every listing, report and `GET` fails for the card called `name`.
    pub(crate) fn break_card(&self, name: &str) {
        locked(&self.state).broken.insert(name.to_owned());
    }

    /// `addressbook-multiget` fails for the card called `name`.
    pub(crate) fn break_card_in_reports(&self, name: &str) {
        locked(&self.state)
            .broken_in_reports
            .insert(name.to_owned());
    }

    /// Answers `status` to the whole `addressbook-multiget` naming the card
    /// called `name`, and to its `GET`, `PUT` and `DELETE`: sabre/dav and a
    /// stored card it cannot convert.
    pub(crate) fn fail_card(&self, name: &str, status: u16) {
        locked(&self.state).failing.insert(name.to_owned(), status);
    }

    /// Refuses an unknown sync token as Xandikos does, with 412.
    pub(crate) fn like_xandikos(&self) {
        locked(&self.state).unknown_token = 412;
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

    /// Answers 401 with a Digest challenge (and a Basic one before it) unless
    /// the request is signed for `ada` with the app password.
    pub(crate) fn require_digest(&self, algorithm: &'static str) {
        locked(&self.state).digest = Some(DigestRule {
            algorithm,
            nonce: "nonce-1".to_owned(),
            counts: Vec::new(),
        });
    }

    /// The server forgets its Digest nonce: the next request, signed with
    /// the old one, is answered `stale=true` with a new one.
    pub(crate) fn expire_digest_nonce(&self) {
        if let Some(rule) = &mut locked(&self.state).digest {
            rule.nonce = "nonce-2".to_owned();
            rule.counts.clear();
        }
    }

    /// The nonce counts of the Digest requests that passed.
    pub(crate) fn digest_counts(&self) -> Vec<u32> {
        locked(&self.state)
            .digest
            .as_ref()
            .map(|rule| rule.counts.clone())
            .unwrap_or_default()
    }

    /// Answers 401 `NTLM` until a connection has completed an NTLMv2 login of
    /// `Domain\User` with the password `Password`.
    pub(crate) fn require_ntlm(&self) {
        let mut state = locked(&self.state);
        state.keep_alive = true;
        state.ntlm = Some(NtlmRule {
            user: "User",
            domain: "Domain",
            password: "Password",
        });
    }

    /// The `Authorization` scheme of every request that had one.
    pub(crate) fn schemes(&self) -> Vec<String> {
        locked(&self.state)
            .authorizations
            .iter()
            .map(|value| value.split(' ').next().unwrap_or_default().to_owned())
            .collect()
    }

    /// Answers 401 unless the request has this `Authorization` header.
    pub(crate) fn require_authorization(&self, value: &str) {
        locked(&self.state).authorization = Some(value.to_owned());
    }

    pub(crate) fn redirect_well_known_to(&self, location: String) {
        locked(&self.state).well_known_location = location;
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
    let mut conn = Conn::default();
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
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
        let (answer, keep_alive) = {
            let mut state = locked(state);
            let answer = route(&mut state, &mut conn, &request);
            (answer, state.keep_alive)
        };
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
            "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: {}\r\n",
            answer.status,
            answer.body.len(),
            if keep_alive { "keep-alive" } else { "close" },
        );
        for (name, value) in &answer.headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str("\r\n");
        out.push_str(&answer.body);
        stream.write_all(out.as_bytes())?;
        stream.flush()?;
        if !keep_alive {
            return Ok(());
        }
    }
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

/// The answer for a member the server cannot give.
fn failed(href: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 500 Internal Server Error</d:status></d:response>"
    )
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = text.find(start)? + start.len();
    let rest = text.get(from..)?;
    let to = rest.find(end)?;
    rest.get(..to)
}

fn route(state: &mut State, conn: &mut Conn, request: &Request) -> Reply {
    state
        .log
        .push(format!("{} {}", request.method, request.path));
    if let Some(header) = request.headers.get("authorization") {
        state.authorizations.push(header.clone());
    }
    if let Some(refusal) = authenticate(state, conn, request) {
        return refusal;
    }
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
                .push(("Location".to_owned(), state.well_known_location.clone()));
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
                    if state.broken.contains(name) {
                        members.push_str(&failed(&format!("{BOOK}{name}")));
                        continue;
                    }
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
            if let Some((_, &status)) = state.failing.iter().find(|(name, _)| {
                request
                    .body
                    .contains(&format!("<D:href>{BOOK}{name}</D:href>"))
            }) {
                return plain(status);
            }
            let mut members = String::new();
            let mut rest = request.body.as_str();
            while let Some(href) = between(rest, "<D:href>", "</D:href>") {
                let name = href.strip_prefix(BOOK).unwrap_or(href);
                match state.cards.get(name) {
                    Some(_)
                        if state.broken.contains(name)
                            || state.broken_in_reports.contains(name) =>
                    {
                        members.push_str(&failed(href));
                    }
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
            state.unknown_token,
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
        if card.is_some() && state.broken.contains(name) {
            members.push_str(&failed(&format!("{BOOK}{name}")));
            continue;
        }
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
    if let Some(&status) = state.failing.get(name) {
        return plain(status);
    }
    match request.method.as_str() {
        "GET" if state.broken.contains(name) => plain(500),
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

fn unauthorized(challenges: &[String]) -> Reply {
    let mut answer = plain(401);
    for challenge in challenges {
        answer
            .headers
            .push(("WWW-Authenticate".to_owned(), challenge.clone()));
    }
    answer
}

/// The `401` for a request that does not meet a Digest or NTLM requirement.
fn authenticate(state: &mut State, conn: &mut Conn, request: &Request) -> Option<Reply> {
    let header = request.headers.get("authorization");
    if let Some(rule) = &mut state.digest {
        let challenge = |stale: bool| {
            format!(
                "Digest realm=\"dav\", qop=\"auth, auth-int\", algorithm={}, nonce=\"{}\"{}",
                rule.algorithm,
                rule.nonce,
                if stale { ", stale=true" } else { "" }
            )
        };
        let challenges = |stale: bool| vec!["Basic realm=\"dav\"".to_owned(), challenge(stale)];
        let Some(value) = header.and_then(|value| value.strip_prefix("Digest ")) else {
            return Some(unauthorized(&challenges(false)));
        };
        let params: BTreeMap<&str, &str> = value
            .split(", ")
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (name, value.trim_matches('"')))
            .collect();
        let get = |name: &str| params.get(name).copied().unwrap_or_default();
        if get("nonce") != rule.nonce {
            return Some(unauthorized(&challenges(get("nonce").starts_with("nonce"))));
        }
        let hash = |data: String| -> String {
            let bytes = if rule.algorithm == "SHA-256" {
                Sha256::digest(&data).to_vec()
            } else {
                Md5::digest(&data).to_vec()
            };
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        let ha1 = hash(format!("ada:dav:{}", super::PASSWORD));
        let ha2 = hash(format!("{}:{}", request.method, get("uri")));
        let expected = hash(format!(
            "{ha1}:{}:{}:{}:auth:{ha2}",
            rule.nonce,
            get("nc"),
            get("cnonce")
        ));
        let count = u32::from_str_radix(get("nc"), 16).unwrap_or(0);
        let fresh = rule.counts.last().is_none_or(|last| *last < count);
        let fitting = get("username") == "ada"
            && get("realm") == "dav"
            && get("algorithm") == rule.algorithm
            && get("qop") == "auth"
            && get("uri") == request.path
            && get("response") == expected;
        if !(fitting && fresh) {
            return Some(unauthorized(&challenges(false)));
        }
        rule.counts.push(count);
        return None;
    }
    let rule = state.ntlm.as_ref()?;
    let message = header
        .and_then(|value| value.strip_prefix("NTLM "))
        .and_then(|token| STANDARD.decode(token).ok());
    let bare = vec!["Negotiate".to_owned(), "NTLM".to_owned()];
    match message {
        Some(message) if message.get(8) == Some(&1) => {
            conn.authenticated = false;
            let challenge = ntlm_challenge();
            let answer = unauthorized(&[format!("NTLM {}", STANDARD.encode(&challenge))]);
            conn.pending = Some((message, challenge));
            Some(answer)
        }
        Some(message) if message.get(8) == Some(&3) => {
            let verified = conn.pending.take().is_some_and(|(negotiate, challenge)| {
                verify_ntlm(rule, &negotiate, &challenge, &message)
            });
            conn.authenticated = verified;
            if verified {
                None
            } else {
                Some(unauthorized(&bare))
            }
        }
        _ if conn.authenticated => None,
        _ => Some(unauthorized(&bare)),
    }
}

const SERVER_CHALLENGE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
const SERVER_TIME: [u8; 8] = [9, 8, 7, 6, 5, 4, 3, 2];

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn av_pair(id: u16, value: &[u8]) -> Vec<u8> {
    let mut pair = id.to_le_bytes().to_vec();
    pair.extend_from_slice(&u16::try_from(value.len()).unwrap().to_le_bytes());
    pair.extend_from_slice(value);
    pair
}

/// A CHALLENGE message with a target info of two names and a timestamp.
fn ntlm_challenge() -> Vec<u8> {
    let mut info = av_pair(2, &utf16("Domain"));
    info.extend(av_pair(1, &utf16("Server")));
    info.extend(av_pair(7, &SERVER_TIME));
    info.extend(av_pair(0, &[]));
    let mut message = b"NTLMSSP\0\x02\0\0\0".to_vec();
    message.extend_from_slice(&[0, 0, 0, 0, 48, 0, 0, 0]);
    // Unicode, NTLM, target info, extended session security.
    message.extend_from_slice(&0x0088_8201u32.to_le_bytes());
    message.extend_from_slice(&SERVER_CHALLENGE);
    message.extend_from_slice(&[0; 8]);
    let length = u16::try_from(info.len()).unwrap().to_le_bytes();
    message.extend_from_slice(&length);
    message.extend_from_slice(&length);
    message.extend_from_slice(&48u32.to_le_bytes());
    message.extend_from_slice(&info);
    message
}

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = <Hmac<Md5> as Mac>::new_from_slice(key).unwrap();
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().to_vec()
}

/// The payload field of an AUTHENTICATE message whose descriptor is at `at`.
fn ntlm_field(message: &[u8], at: usize) -> Option<&[u8]> {
    let length = usize::from(u16::from_le_bytes(
        message.get(at..at + 2)?.try_into().ok()?,
    ));
    let offset = usize::try_from(u32::from_le_bytes(
        message.get(at + 4..at + 8)?.try_into().ok()?,
    ))
    .ok()?;
    message.get(offset..offset + length)
}

/// Whether `authenticate` is a good NTLMv2 answer to `challenge`, MIC
/// included (MS-NLMP 3.3.2 and 2.2.1.3).
fn verify_ntlm(rule: &NtlmRule, negotiate: &[u8], challenge: &[u8], authenticate: &[u8]) -> bool {
    let (Some(lm), Some(nt), Some(domain), Some(user)) = (
        ntlm_field(authenticate, 12),
        ntlm_field(authenticate, 20),
        ntlm_field(authenticate, 28),
        ntlm_field(authenticate, 36),
    ) else {
        return false;
    };
    // A server timestamp: no LM response.
    if lm != [0; 24] || domain != utf16(rule.domain) || user != utf16(rule.user) {
        return false;
    }
    let (Some(proof), Some(blob)) = (nt.get(..16), nt.get(16..)) else {
        return false;
    };
    let nt_hash = Md4::digest(utf16(rule.password));
    let key = hmac_md5(
        &nt_hash,
        &[&utf16(&format!(
            "{}{}",
            rule.user.to_uppercase(),
            rule.domain
        ))],
    );
    if proof != hmac_md5(&key, &[&SERVER_CHALLENGE, blob]) {
        return false;
    }
    // The blob carries the server's time and says that a MIC follows.
    let mut flagged = av_pair(6, &2u32.to_le_bytes());
    flagged.extend(av_pair(0, &[]));
    let carries = |part: &[u8]| blob.windows(part.len()).any(|window| window == part);
    if blob.get(8..16) != Some(&SERVER_TIME[..]) || !carries(&flagged) {
        return false;
    }
    let session_key = hmac_md5(&key, &[proof]);
    let mut zeroed = authenticate.to_vec();
    let Some(mic) = zeroed.get_mut(72..88) else {
        return false;
    };
    let sent = mic.to_vec();
    mic.fill(0);
    sent == hmac_md5(&session_key, &[negotiate, challenge, &zeroed])
}
