//! A JMAP server in memory, reached over loopback HTTP: enough of RFC 8620,
//! 8621 and 9425 to exercise deltas, push and submission the way a real
//! server answers them. Every email change is kept as a numbered state, so
//! `Email/changes` and `Email/queryChanges` are computed, not scripted.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::Role;
use tungstenite::{Bytes, Error, Message, WebSocket};

use super::server::{Handler, Request, Response, serve};
use crate::email::{format_utc, parse_date};

mod contacts;

pub(super) const ACCOUNT: &str = "A1";
pub(super) const USER: &str = "ada@example.com";

/// A server-side error: the JMAP error type and a description.
type Fault = (String, String);
type Outcome = Result<Vec<(String, Value)>, Fault>;

fn fault(kind: &str, description: &str) -> Fault {
    (kind.to_owned(), description.to_owned())
}

/// One email as the server keeps it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Email {
    pub(super) seq: u64,
    pub(super) blob: String,
    pub(super) thread: String,
    pub(super) mailboxes: BTreeSet<String>,
    pub(super) keywords: BTreeSet<String>,
    pub(super) message_id: String,
    pub(super) in_reply_to: Vec<String>,
    pub(super) references: Vec<String>,
    pub(super) subject: String,
    pub(super) from: (Option<String>, String),
    pub(super) to: Vec<String>,
    pub(super) cc: Vec<String>,
    pub(super) bcc: Vec<String>,
    pub(super) received: i64,
    pub(super) sent: Option<i64>,
    pub(super) size: u64,
    pub(super) attachment: bool,
    pub(super) body: String,
}

impl Email {
    fn json(&self, id: &str, properties: Option<&[String]>) -> Value {
        let address = |email: &str| json!({ "name": null, "email": email });
        let mut map = Map::new();
        map.insert("id".into(), json!(id));
        map.insert("blobId".into(), json!(self.blob));
        map.insert("threadId".into(), json!(self.thread));
        map.insert(
            "mailboxIds".into(),
            Value::Object(
                self.mailboxes
                    .iter()
                    .map(|m| (m.clone(), json!(true)))
                    .collect(),
            ),
        );
        map.insert(
            "keywords".into(),
            Value::Object(
                self.keywords
                    .iter()
                    .map(|k| (k.clone(), json!(true)))
                    .collect(),
            ),
        );
        map.insert("messageId".into(), json!([self.message_id]));
        map.insert(
            "inReplyTo".into(),
            if self.in_reply_to.is_empty() {
                Value::Null
            } else {
                json!(self.in_reply_to)
            },
        );
        map.insert(
            "references".into(),
            if self.references.is_empty() {
                Value::Null
            } else {
                json!(self.references)
            },
        );
        map.insert("subject".into(), json!(self.subject));
        map.insert(
            "from".into(),
            json!([{ "name": self.from.0, "email": self.from.1 }]),
        );
        map.insert(
            "to".into(),
            Value::Array(self.to.iter().map(|a| address(a)).collect()),
        );
        map.insert(
            "cc".into(),
            Value::Array(self.cc.iter().map(|a| address(a)).collect()),
        );
        map.insert(
            "bcc".into(),
            Value::Array(self.bcc.iter().map(|a| address(a)).collect()),
        );
        map.insert("receivedAt".into(), json!(format_utc(self.received)));
        map.insert(
            "sentAt".into(),
            self.sent.map_or(Value::Null, |t| json!(format_utc(t))),
        );
        map.insert("size".into(), json!(self.size));
        map.insert("hasAttachment".into(), json!(self.attachment));
        map.insert(
            "preview".into(),
            json!(self.body.chars().take(40).collect::<String>()),
        );
        if let Some(properties) = properties {
            map.retain(|key, _| key == "id" || properties.iter().any(|p| p == key));
        }
        Value::Object(map)
    }

    /// The message as RFC 5322 text.
    fn raw(&self) -> Vec<u8> {
        let mut text = String::new();
        let from = match &self.from.0 {
            Some(name) => format!("{name} <{}>", self.from.1),
            None => self.from.1.clone(),
        };
        text.push_str(&format!("From: {from}\r\n"));
        if !self.to.is_empty() {
            text.push_str(&format!("To: {}\r\n", self.to.join(", ")));
        }
        if !self.cc.is_empty() {
            text.push_str(&format!("Cc: {}\r\n", self.cc.join(", ")));
        }
        text.push_str(&format!("Subject: {}\r\n", self.subject));
        text.push_str(&format!(
            "Message-ID: <{}>\r\n\r\n{}",
            self.message_id, self.body
        ));
        text.into_bytes()
    }
}

/// A new email for [`Model::add_email`].
pub(super) struct Mail {
    subject: String,
    from: String,
    to: Vec<String>,
    cc: Vec<String>,
    body: String,
    received: Option<i64>,
    sent: Option<i64>,
    keywords: Vec<String>,
    attachment: bool,
    thread: Option<String>,
    in_reply_to: Vec<String>,
}

impl Mail {
    pub(super) fn new(subject: &str) -> Self {
        Self {
            subject: subject.to_owned(),
            from: "bob@example.org".to_owned(),
            to: vec![USER.to_owned()],
            cc: Vec::new(),
            body: format!("Body of {subject}"),
            received: None,
            sent: None,
            keywords: Vec::new(),
            attachment: false,
            thread: None,
            in_reply_to: Vec::new(),
        }
    }

    pub(super) fn from(mut self, address: &str) -> Self {
        address.clone_into(&mut self.from);
        self
    }

    pub(super) fn cc(mut self, address: &str) -> Self {
        self.cc.push(address.to_owned());
        self
    }

    pub(super) fn body(mut self, body: &str) -> Self {
        body.clone_into(&mut self.body);
        self
    }

    pub(super) fn at(mut self, received: i64) -> Self {
        self.received = Some(received);
        self
    }

    pub(super) fn sent_at(mut self, sent: i64) -> Self {
        self.sent = Some(sent);
        self
    }

    pub(super) fn keyword(mut self, keyword: &str) -> Self {
        self.keywords.push(keyword.to_owned());
        self
    }

    pub(super) fn seen(self) -> Self {
        self.keyword("$seen")
    }

    pub(super) fn attachment(mut self) -> Self {
        self.attachment = true;
        self
    }

    pub(super) fn reply_to(mut self, message_id: &str, thread: &str) -> Self {
        self.in_reply_to.push(message_id.to_owned());
        self.thread = Some(thread.to_owned());
        self
    }
}

/// A mailbox as the server keeps it.
#[derive(Clone, Debug)]
pub(super) struct Mailbox {
    pub(super) name: String,
    pub(super) parent: Option<String>,
    pub(super) role: Option<String>,
    pub(super) subscribed: bool,
    /// `sortOrder`.
    pub(super) sort_order: u32,
    /// `myRights`; `None` leaves it null.
    pub(super) rights: Option<Value>,
    /// `shareWith` (RFC 9670): the rights of each principal id.
    pub(super) share_with: BTreeMap<String, Value>,
}

/// What a message the server sent looked like.
#[derive(Clone, Debug)]
pub(super) struct Sent {
    pub(super) from: String,
    pub(super) recipients: Vec<String>,
    pub(super) raw: Vec<u8>,
    pub(super) email: String,
}

/// A read receipt the server sent (`MDN/send`).
#[derive(Clone, Debug)]
pub(super) struct SentReceipt {
    pub(super) identity: String,
    pub(super) email: String,
    pub(super) subject: String,
    pub(super) text: String,
    pub(super) reporting_ua: Option<String>,
}

/// An identity as the server keeps it.
#[derive(Clone, Debug)]
pub(super) struct Identity {
    pub(super) name: String,
    /// An address, or `*@domain` for every address of a domain.
    pub(super) email: String,
    pub(super) reply_to: Option<String>,
    pub(super) text_signature: String,
    pub(super) html_signature: String,
    pub(super) bcc: Option<String>,
    /// `mayDelete`: an identity the server keeps is `false`.
    pub(super) may_delete: bool,
}

impl Identity {
    fn json(&self, id: &str) -> Value {
        json!({
            "id": id, "name": self.name, "email": self.email,
            "replyTo": self.reply_to.as_ref().map(|address| json!([{ "name": null, "email": address }])),
            "bcc": self.bcc.as_ref().map(|address| json!([{ "name": null, "email": address }])),
            "textSignature": self.text_signature, "htmlSignature": self.html_signature,
            "mayDelete": self.may_delete,
        })
    }
}

/// A Sieve script as the server keeps it.
#[derive(Clone, Debug)]
pub(super) struct Script {
    pub(super) name: String,
    pub(super) blob: String,
    pub(super) active: bool,
}

/// A WebSocket the server accepted.
#[derive(Clone, Debug)]
pub(super) struct Socket {
    /// The sub-protocol the client asked for.
    pub(super) protocol: Option<String>,
    /// The text messages the client sent.
    pub(super) messages: Vec<String>,
}

/// News for push clients: the text an event stream carries and what a
/// WebSocket carries for the same news.
struct Pushed {
    event: String,
    socket: Option<Message>,
}

struct Submission {
    /// The email it sends (`emailId`).
    email: String,
    undo: Undo,
}

enum Undo {
    Pending(Sent),
    Final,
    Canceled,
}

impl Undo {
    fn status(&self) -> &'static str {
        match self {
            Self::Pending(_) => "pending",
            Self::Final => "final",
            Self::Canceled => "canceled",
        }
    }
}

/// How the server spoils its answer to a method it has run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Garble {
    /// The call has no response.
    Unanswered,
    /// The response names neither success nor failure of any object.
    Empty,
    /// The response does not have the shape the method promises.
    Malformed,
    /// The whole answer is cut short.
    Truncated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Created,
    Updated,
    Destroyed,
}

/// What changed in one kind of object, numbered: `Email/changes`,
/// `Mailbox/changes` and `Identity/changes` (RFC 8620 §5.2) are computed
/// from it.
#[derive(Default)]
struct History {
    state: u64,
    /// States older than this cannot be calculated from.
    oldest: u64,
    entries: Vec<(u64, String, Kind)>,
}

impl History {
    fn record(&mut self, id: &str, kind: Kind) {
        self.state += 1;
        self.entries.push((self.state, id.to_owned(), kind));
    }

    fn forget(&mut self) {
        self.oldest = self.state;
    }

    /// The answer to a `/changes` call whose states are `prefix` and a
    /// number.
    fn changes(&self, args: &Value, prefix: char) -> Result<Value, Fault> {
        let since = args["sinceState"]
            .as_str()
            .and_then(|s| state_number(s, prefix));
        let Some(since) = since.filter(|s| *s <= self.state && *s >= self.oldest) else {
            return Err(fault("cannotCalculateChanges", "unknown or too old state"));
        };
        let max = args["maxChanges"]
            .as_u64()
            .and_then(|m| usize::try_from(m).ok())
            .unwrap_or(usize::MAX);
        let mut order: Vec<String> = Vec::new();
        let mut kinds: HashMap<String, Vec<Kind>> = HashMap::new();
        let mut new_state = since;
        let mut more = false;
        for (state, id, kind) in self.entries.iter().filter(|(state, _, _)| *state > since) {
            if !kinds.contains_key(id) {
                if order.len() >= max {
                    more = true;
                    break;
                }
                order.push(id.clone());
            }
            kinds.entry(id.clone()).or_default().push(*kind);
            new_state = *state;
        }
        let (mut created, mut updated, mut destroyed) = (Vec::new(), Vec::new(), Vec::new());
        for id in order {
            let kinds = kinds.remove(&id).unwrap_or_default();
            if kinds.last() == Some(&Kind::Destroyed) {
                if kinds.first() != Some(&Kind::Created) {
                    destroyed.push(id);
                }
            } else if kinds.first() == Some(&Kind::Created) {
                created.push(id);
            } else {
                updated.push(id);
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": format!("{prefix}{since}"),
            "newState": format!("{prefix}{new_state}"),
            "hasMoreChanges": more, "created": created, "updated": updated, "destroyed": destroyed,
        }))
    }
}

/// What a `/get` of more than `maxObjectsInGet` gets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PastLimit {
    /// The first `maxObjectsInGet`, as Stalwart 0.16 answers.
    Truncate,
    /// `requestTooLarge`.
    Refuse,
}

/// The knobs of the fake server.
pub(super) struct Config {
    pub(super) max_calls: u64,
    pub(super) max_get: u64,
    pub(super) max_set: u64,
    pub(super) max_upload: u64,
    /// The largest `limit` an `Email/query` honors.
    pub(super) max_query_limit: Option<usize>,
    /// `Email/query` refuses `anchor`, as Apache James does.
    pub(super) refuse_anchor: bool,
    /// What `Mailbox/get` does with more than `maxObjectsInGet`; all of
    /// them are answered when `None`.
    pub(super) past_mailbox_limit: Option<PastLimit>,
    /// A `Mailbox/set` create with a `role` key is refused, whatever its
    /// value, as Apache James does.
    pub(super) role_is_server_set: bool,
    /// The session names its URLs without a host, as Cyrus does.
    pub(super) relative_urls: bool,
    /// `canCalculateChanges` of every query.
    pub(super) query_changes: bool,
    /// `Email/queryChanges` refuses with this error type.
    pub(super) refuse_query_changes: Option<&'static str>,
    /// Remove this email after returning the next query's ids.
    pub(super) remove_after_query: Option<String>,
    /// Remove the next of these mailboxes after answering a `Mailbox/query`.
    pub(super) remove_after_mailbox_query: VecDeque<String>,
    /// `Mailbox/query` answers every mailbox whatever the position and
    /// limit, as Apache James does.
    pub(super) unpaged_mailbox_query: bool,
    /// A mailbox changes after every `Mailbox/query`, as its counts do while
    /// mail keeps coming in.
    pub(super) restless_mailboxes: bool,
    pub(super) submission: bool,
    pub(super) max_delayed_send: u32,
    pub(super) omit_created_undo_status: bool,
    pub(super) primary_account: &'static str,
    /// The account whose mail the server keeps: API calls name it.
    pub(super) served_account: &'static str,
    /// A second mail account of the session, one shared with the person
    /// (`isPersonal` false).
    pub(super) shared_account: Option<&'static str>,
    /// `maxSizeRequest`.
    pub(super) max_request: u64,
    /// A download honors the `Range` header.
    pub(super) range: bool,
    pub(super) quota: bool,
    pub(super) push: bool,
    pub(super) session_state: String,
    /// `EmailSubmission/set` refuses with this error type.
    pub(super) refuse_submission: Option<&'static str>,
    /// Requests to paths that start like this are answered with this status,
    /// doing nothing.
    pub(super) fail_path: Option<(&'static str, u16)>,
    /// This method fails with this method-level error type, doing nothing.
    pub(super) fail_method: Option<(&'static str, &'static str)>,
    /// `Email/set` refuses to change these emails, with these error types.
    pub(super) refuse_emails: HashMap<String, &'static str>,
    /// The answer to this method is spoiled after it has run.
    pub(super) garble: Option<(&'static str, Garble)>,
    /// `Email/import` refuses a message the account has in any mailbox, not
    /// only in the one it is for.
    pub(super) one_copy: bool,
    /// The submission capability lists the DSN extension.
    pub(super) dsn: bool,
    /// The `Authorization` value every request must carry.
    pub(super) auth: Option<String>,
    /// The account offers read receipts (RFC 9007).
    pub(super) mdn: bool,
    /// The server answers `SearchSnippet/get`.
    pub(super) snippets: bool,
    /// The session offers a WebSocket (RFC 8887).
    pub(super) web_socket: bool,
    /// The WebSocket capability says `supportsPush`.
    pub(super) web_socket_push: bool,
    /// The WebSocket endpoint accepts connections.
    pub(super) web_socket_accepts: bool,
    /// The account has a vacation response (RFC 8621 §8).
    pub(super) vacation: bool,
    /// The account has Sieve scripts (RFC 9661).
    pub(super) sieve: bool,
    /// The Sieve extensions the server runs.
    pub(super) sieve_extensions: Vec<&'static str>,
    /// The largest script the server stores.
    pub(super) max_script_size: Option<u64>,
    /// The URI schemes the `enotify` extension takes (`notificationMethods`).
    pub(super) notification_methods: Vec<&'static str>,
    /// The most `redirect` actions one script run may take.
    pub(super) max_redirects: Option<u32>,
    /// The server has `SieveScript/validate` (RFC 9661 §2.6).
    pub(super) sieve_validate: bool,
    /// The submission capability lists FUTURERELEASE: the longest interval
    /// in seconds and the latest release time, in Unix seconds.
    pub(super) future_release: Option<(u32, i64)>,
    /// `Identity/set` refuses with this error type.
    pub(super) refuse_identity_set: Option<&'static str>,
    /// `Identity/set` refuses to create with this error type
    /// (`forbiddenFrom`).
    pub(super) refuse_identity_create: Option<&'static str>,
    /// The session has `urn:ietf:params:jmap:principals` (RFC 9670).
    pub(super) principals: bool,
    /// The session has `urn:ietf:params:jmap:contacts` (RFC 9610).
    pub(super) contacts: bool,
    /// `maxConcurrentRequests` and `maxConcurrentUpload`.
    pub(super) max_concurrent_requests: u64,
    pub(super) max_concurrent_uploads: u64,
    /// How long the server takes over an API request or an upload, so that
    /// requests in flight together are seen.
    pub(super) latency: Duration,
}

/// One request the server saw.
#[derive(Clone, Debug)]
pub(super) struct Logged {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) auth: Option<String>,
    pub(super) content_type: Option<String>,
    /// The `Last-Event-ID` header of an event stream.
    pub(super) last_event_id: Option<String>,
    /// The `Range` header of a download.
    pub(super) range: Option<String>,
    pub(super) length: usize,
    /// The parsed body of an API request.
    pub(super) body: Value,
}

impl Logged {
    /// The names of the methods an API request called.
    pub(super) fn methods(&self) -> Vec<String> {
        self.calls().iter().map(|(name, _)| name.clone()).collect()
    }

    /// The method calls of an API request: name and arguments.
    pub(super) fn calls(&self) -> Vec<(String, Value)> {
        self.body["methodCalls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|call| {
                (
                    call[0].as_str().unwrap_or_default().to_owned(),
                    call[1].clone(),
                )
            })
            .collect()
    }
}

pub(super) struct Model {
    pub(super) config: Config,
    pub(super) mailboxes: BTreeMap<String, Mailbox>,
    pub(super) emails: BTreeMap<String, Email>,
    pub(super) blobs: HashMap<String, Vec<u8>>,
    /// The body properties (`bodyStructure`, `bodyValues`, …) of emails that
    /// are read part by part.
    pub(super) bodies: HashMap<String, Value>,
    pub(super) identities: BTreeMap<String, Identity>,
    /// The principals `Principal/get` lists, as JMAP objects.
    pub(super) principals: Vec<Value>,
    /// Somebody else shares this mailbox with this principal just before the
    /// next `Mailbox/set`: the mailbox's name, the principal and its rights.
    pub(super) share_before_set: Option<(String, String, Value)>,
    /// The account's contacts (RFC 9610).
    pub(super) contacts: contacts::Contacts,
    /// The properties of the account's one `VacationResponse`.
    pub(super) vacation: Map<String, Value>,
    pub(super) scripts: BTreeMap<String, Script>,
    pub(super) quotas: Vec<Value>,
    pub(super) sent: Vec<Sent>,
    /// Messages the server holds until a time (`HOLDUNTIL`), with that time
    /// as the submission wrote it.
    pub(super) held: Vec<(Sent, String)>,
    pub(super) receipts: Vec<SentReceipt>,
    pub(super) sockets: Vec<Socket>,
    pub(super) log: Vec<Logged>,
    /// Statuses to answer the next requests with, before anything else.
    pub(super) script: VecDeque<u16>,
    /// Headers added to the next scripted answer, then forgotten.
    pub(super) script_headers: Vec<(String, String)>,
    base: String,
    submissions: HashMap<String, Submission>,
    counter: u64,
    clock: i64,
    mail: History,
    mailboxes_log: History,
    identities_log: History,
    snapshots: Vec<BTreeMap<String, Email>>,
    pushes: Vec<Pushed>,
    epoch: u64,
    streams: usize,
}

impl Model {
    fn new(base: String) -> Self {
        let mut model = Self {
            config: Config {
                max_calls: 16,
                max_get: 500,
                max_set: 500,
                max_upload: 1 << 20,
                max_query_limit: None,
                refuse_anchor: false,
                past_mailbox_limit: None,
                role_is_server_set: false,
                relative_urls: false,
                query_changes: true,
                refuse_query_changes: None,
                remove_after_query: None,
                remove_after_mailbox_query: VecDeque::new(),
                unpaged_mailbox_query: false,
                restless_mailboxes: false,
                submission: true,
                max_delayed_send: 0,
                future_release: None,
                refuse_identity_set: None,
                refuse_identity_create: None,
                principals: false,
                contacts: false,
                omit_created_undo_status: false,
                primary_account: ACCOUNT,
                served_account: ACCOUNT,
                shared_account: None,
                max_request: 10_000_000,
                range: true,
                quota: true,
                push: true,
                session_state: "s1".to_owned(),
                refuse_submission: None,
                fail_path: None,
                fail_method: None,
                refuse_emails: HashMap::new(),
                garble: None,
                one_copy: false,
                dsn: true,
                auth: None,
                mdn: true,
                snippets: true,
                web_socket: false,
                web_socket_push: true,
                web_socket_accepts: true,
                vacation: true,
                sieve: true,
                sieve_extensions: vec![
                    "fileinto",
                    "copy",
                    "imap4flags",
                    "body",
                    "mime",
                    "vacation",
                    "date",
                    "relational",
                    "mailboxid",
                ],
                max_script_size: None,
                notification_methods: Vec::new(),
                max_redirects: None,
                sieve_validate: true,
                max_concurrent_requests: 4,
                max_concurrent_uploads: 4,
                latency: Duration::ZERO,
            },
            mailboxes: BTreeMap::new(),
            emails: BTreeMap::new(),
            blobs: HashMap::new(),
            bodies: HashMap::new(),
            identities: BTreeMap::new(),
            principals: Vec::new(),
            share_before_set: None,
            contacts: contacts::Contacts::default(),
            vacation: Map::from_iter([
                ("isEnabled".to_owned(), json!(false)),
                ("fromDate".to_owned(), Value::Null),
                ("toDate".to_owned(), Value::Null),
                ("subject".to_owned(), Value::Null),
                ("textBody".to_owned(), Value::Null),
                ("htmlBody".to_owned(), Value::Null),
            ]),
            scripts: BTreeMap::new(),
            quotas: vec![json!({
                "id": "q1", "resourceType": "octets", "used": 2048, "hardLimit": 10_000,
                "scope": "account", "name": "storage", "types": ["Mail"]
            })],
            sent: Vec::new(),
            receipts: Vec::new(),
            sockets: Vec::new(),
            log: Vec::new(),
            script: VecDeque::new(),
            script_headers: Vec::new(),
            submissions: HashMap::new(),
            base,
            counter: 0,
            clock: 1_700_000_000,
            mail: History::default(),
            mailboxes_log: History::default(),
            identities_log: History::default(),
            snapshots: vec![BTreeMap::new()],
            held: Vec::new(),
            pushes: Vec::new(),
            epoch: 0,
            streams: 0,
        };
        model.add_mailbox("Inbox", None, Some("inbox"));
        model.add_mailbox("Drafts", None, Some("drafts"));
        model.add_mailbox("Sent", None, Some("sent"));
        model.add_mailbox("Archive", None, Some("archive"));
        model.add_identity("i1", USER);
        model
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}{}", self.counter)
    }

    pub(super) fn add_mailbox(
        &mut self,
        name: &str,
        parent: Option<&str>,
        role: Option<&str>,
    ) -> String {
        let id = self.next_id("mb");
        self.mailboxes.insert(
            id.clone(),
            Mailbox {
                name: name.to_owned(),
                parent: parent.map(str::to_owned),
                role: role.map(str::to_owned),
                subscribed: true,
                sort_order: 0,
                rights: None,
                share_with: BTreeMap::new(),
            },
        );
        self.mailboxes_log.record(&id, Kind::Created);
        id
    }

    /// The id of the mailbox called `name`.
    pub(super) fn mailbox(&self, name: &str) -> String {
        self.mailboxes
            .iter()
            .find(|(_, mailbox)| mailbox.name == name)
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| panic!("no mailbox {name}"))
    }

    /// Adds `mail` to the mailboxes called `boxes`; its id.
    pub(super) fn add_email(&mut self, boxes: &[&str], mail: Mail) -> String {
        self.clock += 60;
        let id = self.next_id("e");
        let seq = self.counter;
        let blob = self.next_id("b");
        let thread = mail.thread.unwrap_or_else(|| format!("t{seq}"));
        let email = Email {
            seq,
            blob: blob.clone(),
            thread,
            mailboxes: boxes.iter().map(|name| self.mailbox(name)).collect(),
            keywords: mail.keywords.into_iter().collect(),
            message_id: format!("{seq}@fake.test"),
            in_reply_to: mail.in_reply_to,
            references: Vec::new(),
            subject: mail.subject,
            from: (None, mail.from),
            to: mail.to,
            cc: mail.cc,
            bcc: Vec::new(),
            received: mail.received.unwrap_or(self.clock),
            sent: mail.sent,
            size: 0,
            attachment: mail.attachment,
            body: mail.body,
        };
        let raw = email.raw();
        let mut email = email;
        email.size = u64::try_from(raw.len()).unwrap_or(0);
        self.blobs.insert(blob, raw);
        self.emails.insert(id.clone(), email);
        self.touch(&id, Kind::Created);
        id
    }

    /// Changes email `id` the way a second client would.
    pub(super) fn edit(&mut self, id: &str, change: impl FnOnce(&mut Email)) {
        let Some(email) = self.emails.get_mut(id) else {
            panic!("no email {id}");
        };
        change(email);
        self.touch(id, Kind::Updated);
    }

    pub(super) fn remove(&mut self, id: &str) {
        assert!(self.emails.remove(id).is_some(), "no email {id}");
        self.touch(id, Kind::Destroyed);
    }

    pub(super) fn email(&self, id: &str) -> &Email {
        self.emails
            .get(id)
            .unwrap_or_else(|| panic!("no email {id}"))
    }

    pub(super) fn release_submission(&mut self, id: &str) {
        let submission = self.submissions.get_mut(id).unwrap();
        let Undo::Pending(delivery) = std::mem::replace(&mut submission.undo, Undo::Final) else {
            panic!("submission {id} was not pending");
        };
        self.sent.push(delivery);
    }

    /// Drops a submission from the records, as a server may once the message
    /// is sent (RFC 8621 §7).
    pub(super) fn forget_submission(&mut self, id: &str) {
        self.submissions.remove(id).unwrap();
    }

    /// The ids of the emails in mailbox `name`, newest first.
    pub(super) fn ids_in(&self, name: &str) -> Vec<String> {
        let folder = self.mailbox(name);
        self.sorted(&self.emails, &json!({ "inMailbox": folder }), false)
            .unwrap_or_default()
    }

    /// The state number every change moves on.
    fn touch(&mut self, id: &str, kind: Kind) {
        self.mail.record(id, kind);
        // Counts move with the email: so does every mailbox it was in or
        // is in now.
        let held = |emails: &BTreeMap<String, Email>| {
            emails
                .get(id)
                .map(|email| email.mailboxes.clone())
                .unwrap_or_default()
        };
        let before = self.snapshots.last().map(held).unwrap_or_default();
        let after = held(&self.emails);
        for mailbox in before.union(&after) {
            if self.mailboxes.contains_key(mailbox) {
                self.mailboxes_log.record(mailbox, Kind::Updated);
            }
        }
        self.snapshots.push(self.emails.clone());
    }

    fn email_state(&self) -> String {
        format!("e{}", self.mail.state)
    }

    fn query_state(&self) -> String {
        format!("q{}", self.mail.state)
    }

    fn mailbox_state(&self) -> String {
        format!("m{}", self.mailboxes_log.state)
    }

    fn identity_state(&self) -> String {
        format!("i{}", self.identities_log.state)
    }

    // ---- filters and queries ----

    fn matches(&self, email: &Email, filter: &Value) -> Result<bool, Fault> {
        let Some(map) = filter.as_object() else {
            return Ok(true);
        };
        if let Some(operator) = map.get("operator").and_then(Value::as_str) {
            let conditions = map
                .get("conditions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut results = Vec::new();
            for condition in &conditions {
                results.push(self.matches(email, condition)?);
            }
            return Ok(match operator {
                "AND" => results.iter().all(|r| *r),
                "OR" => results.iter().any(|r| *r),
                "NOT" => !results.iter().any(|r| *r),
                _ => return Err(fault("unsupportedFilter", operator)),
            });
        }
        let contains = |haystack: &str, needle: &Value| {
            haystack
                .to_lowercase()
                .contains(&needle.as_str().unwrap_or_default().to_lowercase())
        };
        for (key, value) in map {
            let ok = match key.as_str() {
                "inMailbox" => email.mailboxes.contains(value.as_str().unwrap_or_default()),
                // In at least one mailbox that is not listed.
                "inMailboxOtherThan" => email.mailboxes.iter().any(|mailbox| {
                    !value
                        .as_array()
                        .is_some_and(|hidden| hidden.iter().any(|id| id == mailbox.as_str()))
                }),
                "hasKeyword" => email.keywords.contains(value.as_str().unwrap_or_default()),
                "notKeyword" => !email.keywords.contains(value.as_str().unwrap_or_default()),
                "subject" => contains(&email.subject, value),
                "body" => contains(&email.body, value),
                "from" => contains(&email.from.1, value),
                "to" => email.to.iter().any(|a| contains(a, value)),
                "cc" => email.cc.iter().any(|a| contains(a, value)),
                "bcc" => email.bcc.iter().any(|a| contains(a, value)),
                "text" => {
                    contains(&email.subject, value)
                        || contains(&email.body, value)
                        || contains(&email.from.1, value)
                        || email.to.iter().any(|a| contains(a, value))
                }
                "before" => {
                    email.received
                        < crate::email::parse_date(value.as_str().unwrap_or_default()).unwrap_or(0)
                }
                "after" => {
                    email.received
                        >= crate::email::parse_date(value.as_str().unwrap_or_default()).unwrap_or(0)
                }
                // Text anywhere in the value of the named header.
                "header" if value[0] == "Message-ID" => {
                    contains(&format!("<{}>", email.message_id), &value[1])
                }
                "hasAttachment" => email.attachment == value.as_bool().unwrap_or(false),
                other => return Err(fault("unsupportedFilter", other)),
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The ids in `emails` matching `filter`, newest first.
    fn sorted(
        &self,
        emails: &BTreeMap<String, Email>,
        filter: &Value,
        ascending: bool,
    ) -> Result<Vec<String>, Fault> {
        let mut hits = Vec::new();
        for (id, email) in emails {
            if self.matches(email, filter)? {
                hits.push((email.received, email.seq, id.clone()));
            }
        }
        hits.sort();
        if !ascending {
            hits.reverse();
        }
        Ok(hits.into_iter().map(|(_, _, id)| id).collect())
    }

    fn ascending(args: &Value) -> Result<bool, Fault> {
        let Some(sort) = args.get("sort").and_then(Value::as_array) else {
            return Ok(false);
        };
        match sort.first() {
            None => Ok(false),
            Some(first) if first["property"] == "receivedAt" => {
                Ok(first["isAscending"].as_bool().unwrap_or(false))
            }
            Some(_) => Err(fault("unsupportedSort", "only receivedAt")),
        }
    }

    // ---- methods ----

    fn dispatch(
        &mut self,
        using: &[String],
        name: &str,
        args: &Value,
        created: &mut HashMap<String, String>,
    ) -> Outcome {
        let needs = match name.split_once('/').map(|(kind, _)| kind) {
            Some("Email" | "Mailbox" | "SearchSnippet" | "Thread") => "urn:ietf:params:jmap:mail",
            Some("Identity" | "EmailSubmission") => "urn:ietf:params:jmap:submission",
            Some("Quota") => "urn:ietf:params:jmap:quota",
            Some("MDN") => "urn:ietf:params:jmap:mdn",
            Some("VacationResponse") => "urn:ietf:params:jmap:vacationresponse",
            Some("SieveScript") => "urn:ietf:params:jmap:sieve",
            Some("Principal") if self.config.principals => "urn:ietf:params:jmap:principals",
            Some("AddressBook" | "ContactCard") if self.config.contacts => {
                "urn:ietf:params:jmap:contacts"
            }
            _ => return Err(fault("unknownMethod", name)),
        };
        if !using.iter().any(|capability| capability == needs) {
            return Err(fault(
                "unknownMethod",
                &format!("{name} needs {needs} in using"),
            ));
        }
        if name.starts_with("Mailbox/")
            && args.to_string().contains("shareWith")
            && !using
                .iter()
                .any(|capability| capability == "urn:ietf:params:jmap:principals")
        {
            return Err(fault(
                "unknownProperty",
                "shareWith needs urn:ietf:params:jmap:principals in using",
            ));
        }
        if args["accountId"] != self.config.served_account {
            return Err(fault("accountNotFound", "no such account"));
        }
        if let Some((method, kind)) = self.config.fail_method
            && method == name
        {
            return Err(fault(kind, "told to fail"));
        }
        let one = |value: Value| Ok(vec![(name.to_owned(), value)]);
        match name {
            "Mailbox/get" => one(self.mailbox_get(args)?),
            "Mailbox/query" => {
                let result = self.mailbox_query(args);
                if let Some(id) = self.config.remove_after_mailbox_query.pop_front() {
                    self.remove_mailbox(&id);
                }
                if self.config.restless_mailboxes
                    && let Some(id) = self.mailboxes.keys().next().cloned()
                {
                    self.mailboxes_log.record(&id, Kind::Updated);
                }
                one(result)
            }
            "Mailbox/set" => one(self.mailbox_set(args)?),
            "Email/get" => one(self.email_get(args)?),
            "Thread/get" => one(self.thread_get(args)?),
            "Email/query" => {
                let result = self.email_query(args)?;
                if let Some(id) = self.config.remove_after_query.take() {
                    self.remove(&id);
                }
                one(result)
            }
            "Email/queryChanges" => one(self.email_query_changes(args)?),
            "Email/changes" => one(self.email_changes(args)?),
            "Email/set" => one(self.email_set(args)?),
            "Email/import" => one(self.email_import(args, created)?),
            "Mailbox/changes" => {
                let mut changes = self.mailboxes_log.changes(args, 'm')?;
                changes["updatedProperties"] = Value::Null;
                one(changes)
            }
            "Identity/get" => one(self.identity_get(args)),
            "Identity/changes" => one(self.identities_log.changes(args, 'i')?),
            "VacationResponse/get" => one(self.vacation_get(args)),
            "VacationResponse/set" => one(self.vacation_set(args)),
            "SieveScript/get" => one(self.script_get(args)),
            "SieveScript/set" => one(self.script_set(args, created)),
            "SieveScript/validate" if self.config.sieve_validate => one(self.script_validate(args)),
            "Identity/set" => one(self.identity_set(args)?),
            "SearchSnippet/get" => one(self.snippet_get(args)?),
            "MDN/send" => self.mdn_send(args),
            "EmailSubmission/get" => one(self.submission_get(args)),
            "EmailSubmission/query" => one(self.submission_query(args)),
            "EmailSubmission/set" => self.submission_set(args, created),
            "Quota/get" => one(json!({
                "accountId": ACCOUNT, "state": "q", "list": self.quotas, "notFound": [],
            })),
            "Principal/get" => one(self.principal_get(args)),
            "AddressBook/get" => one(self.address_book_get()),
            "ContactCard/get" => one(self.card_get(args)),
            "ContactCard/changes" => one(self.card_changes(args)?),
            "ContactCard/query" => one(self.card_query(args)?),
            "ContactCard/set" => one(self.card_set(args)?),
            _ => Err(fault("unknownMethod", name)),
        }
    }

    fn mailbox_query(&self, args: &Value) -> Value {
        let ids: Vec<String> = self.mailboxes.keys().cloned().collect();
        let start = usize::try_from(args["position"].as_u64().unwrap_or(0)).unwrap_or(0);
        let mut result = if self.config.unpaged_mailbox_query {
            json!({
                "accountId": ACCOUNT, "canCalculateChanges": false,
                "position": 0, "limit": 256, "ids": ids,
            })
        } else {
            self.query_page(args, &ids, start)
        };
        // The results of this query move with the mailboxes, not the mail.
        if let Some(map) = result.as_object_mut() {
            map.insert("queryState".into(), json!(self.mailbox_state()));
        }
        result
    }

    fn mailbox_get(&self, args: &Value) -> Result<Value, Fault> {
        let wanted: Option<Vec<String>> = match args.get("ids") {
            Some(Value::Array(ids)) => Some(strings(ids)),
            _ => None,
        };
        let mut list = Vec::new();
        for (id, mailbox) in &self.mailboxes {
            if wanted.as_ref().is_some_and(|ids| !ids.contains(id)) {
                continue;
            }
            let inside = self.emails.values().filter(|e| e.mailboxes.contains(id));
            let (total, unread) = inside.fold((0, 0), |(total, unread), email| {
                (
                    total + 1,
                    unread + u32::from(!email.keywords.contains("$seen")),
                )
            });
            let mut object = json!({
                "id": id, "name": mailbox.name, "parentId": mailbox.parent,
                "role": mailbox.role, "totalEmails": total, "unreadEmails": unread,
                "isSubscribed": mailbox.subscribed, "sortOrder": mailbox.sort_order,
                "myRights": mailbox.rights,
            });
            if args["properties"].as_array().is_some_and(|properties| {
                properties
                    .iter()
                    .any(|name| name.as_str() == Some("shareWith"))
            }) {
                object["shareWith"] = if mailbox.share_with.is_empty() {
                    Value::Null
                } else {
                    json!(mailbox.share_with)
                };
            }
            list.push(object);
        }
        let not_found: Vec<&String> = wanted
            .iter()
            .flatten()
            .filter(|id| !self.mailboxes.contains_key(*id))
            .collect();
        let most = usize::try_from(self.config.max_get).unwrap_or(usize::MAX);
        match self.config.past_mailbox_limit {
            Some(PastLimit::Refuse) if wanted.as_ref().map_or(list.len(), Vec::len) > most => {
                return Err(fault("requestTooLarge", "ids"));
            }
            Some(PastLimit::Truncate) if wanted.is_none() => list.truncate(most),
            _ => {}
        }
        Ok(json!({
            "accountId": ACCOUNT, "state": self.mailbox_state(), "list": list,
            "notFound": not_found,
        }))
    }

    /// `Principal/get` (RFC 9670 §2.2): every principal, or those asked for.
    fn principal_get(&self, args: &Value) -> Value {
        let wanted: Option<Vec<String>> = match args.get("ids") {
            Some(Value::Array(ids)) => Some(strings(ids)),
            _ => None,
        };
        let list: Vec<&Value> = self
            .principals
            .iter()
            .filter(|principal| {
                wanted.as_ref().is_none_or(|ids| {
                    principal["id"]
                        .as_str()
                        .is_some_and(|id| ids.iter().any(|w| w == id))
                })
            })
            .collect();
        json!({ "accountId": ACCOUNT, "state": "p", "list": list, "notFound": [] })
    }

    fn mailbox_set(&mut self, args: &Value) -> Result<Value, Fault> {
        if let Some((name, principal, rights)) = self.share_before_set.take() {
            let id = self.mailbox(&name);
            if let Some(mailbox) = self.mailboxes.get_mut(&id) {
                mailbox.share_with.insert(principal, rights);
                self.mailboxes_log.record(&id, Kind::Updated);
            }
        }
        let old = self.mailbox_state();
        if args
            .get("ifInState")
            .is_some_and(|wanted| *wanted != old.as_str())
        {
            return Err(fault("stateMismatch", "the state moved"));
        }
        let (mut created, mut updated, mut destroyed) = (Map::new(), Map::new(), Vec::new());
        let (mut not_created, mut not_updated, mut not_destroyed) =
            (Map::new(), Map::new(), Map::new());
        if let Some(create) = args["create"].as_object() {
            for (key, spec) in create {
                let name = spec["name"].as_str().unwrap_or_default();
                let parent = spec["parentId"].as_str();
                if name.is_empty() {
                    not_created.insert(
                        key.clone(),
                        json!({"type": "invalidProperties", "properties": ["name"]}),
                    );
                } else if parent.is_some_and(|p| !self.mailboxes.contains_key(p)) {
                    not_created.insert(
                        key.clone(),
                        json!({"type": "invalidProperties", "properties": ["parentId"]}),
                    );
                } else if self
                    .mailboxes
                    .values()
                    .any(|m| m.name == name && m.parent.as_deref() == parent)
                {
                    // No two siblings share a name (RFC 8621 §2).
                    not_created.insert(
                        key.clone(),
                        json!({"type": "invalidProperties", "properties": ["name"]}),
                    );
                } else if self.config.role_is_server_set && spec.get("role").is_some() {
                    not_created.insert(
                        key.clone(),
                        json!({
                            "type": "invalidArguments",
                            "description": "Some server-set properties were specified",
                            "properties": ["role"],
                        }),
                    );
                } else if spec["role"].as_str().is_some_and(|role| {
                    self.mailboxes
                        .values()
                        .any(|mailbox| mailbox.role.as_deref() == Some(role))
                }) {
                    not_created.insert(
                        key.clone(),
                        json!({
                            "type": "invalidProperties", "properties": ["role"],
                            "description": "the role is already in use",
                        }),
                    );
                } else {
                    let id = self.add_mailbox(name, parent, spec["role"].as_str());
                    created.insert(
                        key.clone(),
                        json!({ "id": id, "totalEmails": 0, "unreadEmails": 0 }),
                    );
                }
            }
        }
        if let Some(update) = args["update"].as_object() {
            for (id, patch) in update {
                let Some(mailbox) = self.mailboxes.get_mut(id) else {
                    not_updated.insert(id.clone(), json!({"type": "notFound"}));
                    continue;
                };
                // A patch cannot reach into a `null` (RFC 8620 §5.3).
                if mailbox.share_with.is_empty()
                    && patch
                        .as_object()
                        .into_iter()
                        .flatten()
                        .any(|(key, _)| key.starts_with("shareWith/"))
                {
                    not_updated.insert(id.clone(), json!({"type": "invalidPatch"}));
                    continue;
                }
                if let Some(shared) = patch.get("shareWith") {
                    mailbox.share_with = shared
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(principal, rights)| (principal.clone(), rights.clone()))
                        .collect();
                }
                for (key, value) in patch.as_object().into_iter().flatten() {
                    let Some(principal) = key.strip_prefix("shareWith/") else {
                        continue;
                    };
                    if let Some((principal, right)) = principal.split_once('/') {
                        mailbox.share_with.get_mut(principal).unwrap()[right] = value.clone();
                    } else if value.is_null() {
                        mailbox.share_with.remove(principal);
                    } else {
                        mailbox
                            .share_with
                            .insert(principal.to_owned(), value.clone());
                    }
                }
                if let Some(name) = patch.get("name").and_then(Value::as_str) {
                    name.clone_into(&mut mailbox.name);
                }
                if let Some(parent) = patch.get("parentId") {
                    mailbox.parent = parent.as_str().map(str::to_owned);
                }
                if let Some(subscribed) = patch.get("isSubscribed").and_then(Value::as_bool) {
                    mailbox.subscribed = subscribed;
                }
                self.mailboxes_log.record(id, Kind::Updated);
                updated.insert(id.clone(), Value::Null);
            }
        }
        let remove_emails = args["onDestroyRemoveEmails"].as_bool().unwrap_or(false);
        for id in strings(args["destroy"].as_array().map_or(&[], Vec::as_slice)) {
            if !self.mailboxes.contains_key(&id) {
                not_destroyed.insert(id, json!({"type": "notFound"}));
            } else if self
                .mailboxes
                .values()
                .any(|m| m.parent.as_deref() == Some(&id))
            {
                not_destroyed.insert(id, json!({"type": "mailboxHasChild"}));
            } else if !remove_emails && self.emails.values().any(|e| e.mailboxes.contains(&id)) {
                not_destroyed.insert(id, json!({"type": "mailboxHasEmail"}));
            } else {
                let held: Vec<String> = self
                    .emails
                    .iter()
                    .filter(|(_, e)| e.mailboxes.contains(&id))
                    .map(|(email_id, _)| email_id.clone())
                    .collect();
                for email_id in held {
                    let Some(email) = self.emails.get_mut(&email_id) else {
                        continue;
                    };
                    email.mailboxes.remove(&id);
                    if email.mailboxes.is_empty() {
                        self.emails.remove(&email_id);
                        self.touch(&email_id, Kind::Destroyed);
                    } else {
                        self.touch(&email_id, Kind::Updated);
                    }
                }
                self.mailboxes.remove(&id);
                self.mailboxes_log.record(&id, Kind::Destroyed);
                destroyed.push(id);
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": old, "newState": self.mailbox_state(),
            "created": created, "updated": updated, "destroyed": destroyed,
            "notCreated": not_created, "notUpdated": not_updated, "notDestroyed": not_destroyed,
        }))
    }

    fn email_get(&self, args: &Value) -> Result<Value, Fault> {
        let ids: Vec<String> = match args.get("ids") {
            None | Some(Value::Null) => self.emails.keys().cloned().collect(),
            Some(Value::Array(ids)) => strings(ids),
            Some(_) => return Err(fault("invalidArguments", "ids")),
        };
        if u64::try_from(ids.len()).unwrap_or(u64::MAX) > self.config.max_get {
            return Err(fault("requestTooLarge", "too many ids"));
        }
        let properties = args
            .get("properties")
            .and_then(Value::as_array)
            .map(|p| strings(p));
        let (mut list, mut not_found) = (Vec::new(), Vec::new());
        for id in ids {
            match self.emails.get(&id) {
                Some(email) => {
                    let mut doc = email.json(&id, properties.as_deref());
                    if let Some(body) = self.bodies.get(&id).and_then(Value::as_object) {
                        for (key, value) in body {
                            if properties
                                .as_ref()
                                .is_some_and(|wanted| wanted.contains(key))
                            {
                                doc[key.as_str()] = value.clone();
                            }
                        }
                    }
                    list.push(doc);
                }
                None => not_found.push(id),
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "state": self.email_state(), "list": list, "notFound": not_found,
        }))
    }

    fn thread_get(&self, args: &Value) -> Result<Value, Fault> {
        let Some(Value::Array(ids)) = args.get("ids") else {
            return Err(fault("invalidArguments", "ids"));
        };
        let (mut list, mut not_found) = (Vec::new(), Vec::new());
        for id in strings(ids) {
            let mut members: Vec<(i64, u64, &String)> = self
                .emails
                .iter()
                .filter(|(_, email)| email.thread == id)
                .map(|(email_id, email)| (email.received, email.seq, email_id))
                .collect();
            members.sort_unstable();
            if members.is_empty() {
                not_found.push(id);
            } else {
                let email_ids: Vec<&String> = members.into_iter().map(|(_, _, id)| id).collect();
                list.push(json!({ "id": id, "emailIds": email_ids }));
            }
        }
        Ok(json!({ "accountId": ACCOUNT, "state": "th1", "list": list, "notFound": not_found }))
    }

    fn email_query(&self, args: &Value) -> Result<Value, Fault> {
        if self.config.refuse_anchor
            && (args.get("anchor").is_some() || args.get("anchorOffset").is_some())
        {
            return Err(fault(
                "invalidArguments",
                "The following parameter anchor is syntactically valid, but is not supported by the server.",
            ));
        }
        let filter = args.get("filter").cloned().unwrap_or(Value::Null);
        let ids = self.sorted(&self.emails, &filter, Self::ascending(args)?)?;
        let start = match args["anchor"].as_str() {
            Some(anchor) => {
                let Some(index) = ids.iter().position(|id| id == anchor) else {
                    return Err(fault("anchorNotFound", anchor));
                };
                let offset = args["anchorOffset"].as_i64().unwrap_or(0);
                usize::try_from(i64::try_from(index).unwrap_or(0) + offset).unwrap_or(0)
            }
            None => usize::try_from(args["position"].as_u64().unwrap_or(0)).unwrap_or(0),
        };
        Ok(self.query_page(args, &ids, start))
    }

    /// The page of `ids` from `start` on, as a `/query` answers.
    fn query_page(&self, args: &Value, ids: &[String], start: usize) -> Value {
        let requested = args["limit"].as_u64().and_then(|l| usize::try_from(l).ok());
        let capped = match (requested, self.config.max_query_limit) {
            (Some(asked), Some(cap)) if cap < asked => Some(cap),
            _ => None,
        };
        let take = capped.or(requested).unwrap_or(usize::MAX);
        let page: Vec<&String> = ids.iter().skip(start).take(take).collect();
        let mut result = json!({
            "accountId": ACCOUNT, "queryState": self.query_state(),
            "canCalculateChanges": self.config.query_changes,
            "position": start, "ids": page,
        });
        if let (Some(cap), Some(map)) = (capped, result.as_object_mut()) {
            map.insert("limit".into(), json!(cap));
        }
        result
    }

    fn email_query_changes(&self, args: &Value) -> Result<Value, Fault> {
        if let Some(kind) = self.config.refuse_query_changes {
            return Err(fault(kind, "query changes refused"));
        }
        let since = args["sinceQueryState"]
            .as_str()
            .and_then(|s| state_number(s, 'q'));
        let cannot = || fault("cannotCalculateChanges", "the server cannot");
        let Some(since) = since.filter(|_| self.config.query_changes) else {
            return Err(cannot());
        };
        let Some(old) = self
            .snapshots
            .get(usize::try_from(since).unwrap_or(usize::MAX))
        else {
            return Err(cannot());
        };
        if since < self.mail.oldest {
            return Err(cannot());
        }
        let filter = args.get("filter").cloned().unwrap_or(Value::Null);
        let ascending = Self::ascending(args)?;
        let before = self.sorted(old, &filter, ascending)?;
        let after = self.sorted(&self.emails, &filter, ascending)?;
        let removed: Vec<&String> = before.iter().filter(|id| !after.contains(id)).collect();
        let added: Vec<Value> = after
            .iter()
            .enumerate()
            .filter(|(_, id)| !before.contains(id))
            .map(|(index, id)| json!({ "id": id, "index": index }))
            .collect();
        if args["maxChanges"]
            .as_u64()
            .is_some_and(|max| u64::try_from(removed.len() + added.len()).unwrap_or(u64::MAX) > max)
        {
            return Err(fault("tooManyChanges", "too many query changes"));
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldQueryState": format!("q{since}"),
            "newQueryState": self.query_state(), "removed": removed, "added": added,
        }))
    }

    fn email_changes(&self, args: &Value) -> Result<Value, Fault> {
        self.mail.changes(args, 'e')
    }

    /// `Identity/set` (RFC 8621 §6.3): identities are made and destroyed,
    /// and the name, reply-to address, bcc and signatures change.
    fn identity_set(&mut self, args: &Value) -> Result<Value, Fault> {
        let old = self.identity_state();
        let (mut created, mut updated, mut destroyed) = (Map::new(), Map::new(), Vec::new());
        let (mut not_created, mut not_updated, mut not_destroyed) =
            (Map::new(), Map::new(), Map::new());
        let address = |value: &Value| {
            value
                .as_array()
                .and_then(|list| list.first())
                .and_then(|address| address["email"].as_str())
                .map(str::to_owned)
        };
        for (key, spec) in args["create"].as_object().cloned().unwrap_or_default() {
            if let Some(kind) = self.config.refuse_identity_create {
                not_created.insert(key, json!({"type": kind}));
                continue;
            }
            let Some(email) = spec["email"].as_str().filter(|email| !email.is_empty()) else {
                not_created.insert(
                    key,
                    json!({"type": "invalidProperties", "properties": ["email"]}),
                );
                continue;
            };
            let text = |property: &str| spec[property].as_str().unwrap_or_default().to_owned();
            let id = self.next_id("ni");
            self.identities.insert(
                id.clone(),
                Identity {
                    name: text("name"),
                    email: email.to_owned(),
                    reply_to: address(&spec["replyTo"]),
                    text_signature: text("textSignature"),
                    html_signature: text("htmlSignature"),
                    bcc: None,
                    may_delete: true,
                },
            );
            self.identities_log.record(&id, Kind::Created);
            created.insert(key, json!({ "id": id, "mayDelete": true }));
        }
        for (id, patch) in args["update"].as_object().cloned().unwrap_or_default() {
            let Some(current) = self.identities.get(&id).cloned() else {
                not_updated.insert(id, json!({"type": "notFound"}));
                continue;
            };
            if let Some(kind) = self.config.refuse_identity_set {
                not_updated.insert(id, json!({"type": kind}));
                continue;
            }
            let mut next = current.clone();
            let mut unknown = None;
            for (key, value) in patch.as_object().into_iter().flatten() {
                let text = value.as_str().unwrap_or_default().to_owned();
                match key.as_str() {
                    "name" => next.name = text,
                    "textSignature" => next.text_signature = text,
                    "htmlSignature" => next.html_signature = text,
                    "replyTo" => next.reply_to = address(value),
                    "bcc" => next.bcc = address(value),
                    other => unknown = Some(other.to_owned()),
                }
            }
            if let Some(property) = unknown {
                not_updated.insert(
                    id,
                    json!({"type": "invalidProperties", "properties": [property]}),
                );
                continue;
            }
            self.identities.insert(id.clone(), next);
            self.identities_log.record(&id, Kind::Updated);
            updated.insert(id, Value::Null);
        }
        for id in strings(args["destroy"].as_array().map_or(&[], Vec::as_slice)) {
            match self.identities.get(&id).map(|identity| identity.may_delete) {
                None => {
                    not_destroyed.insert(id, json!({"type": "notFound"}));
                }
                Some(false) => {
                    not_destroyed.insert(id, json!({"type": "forbidden"}));
                }
                Some(true) => {
                    self.identities.remove(&id);
                    self.identities_log.record(&id, Kind::Destroyed);
                    destroyed.push(id);
                }
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": old, "newState": self.identity_state(),
            "created": created, "updated": updated, "destroyed": destroyed,
            "notCreated": not_created, "notUpdated": not_updated,
            "notDestroyed": not_destroyed,
        }))
    }

    fn identity_get(&self, args: &Value) -> Value {
        let list = |ids: Option<Vec<String>>| {
            let (mut list, mut not_found) = (Vec::new(), Vec::new());
            match ids {
                None => list.extend(self.identities.iter().map(|(id, i)| i.json(id))),
                Some(ids) => {
                    for id in ids {
                        match self.identities.get(&id) {
                            Some(identity) => list.push(identity.json(&id)),
                            None => not_found.push(id),
                        }
                    }
                }
            }
            (list, not_found)
        };
        let (list, not_found) = list(match args.get("ids") {
            Some(Value::Array(ids)) => Some(strings(ids)),
            _ => None,
        });
        json!({
            "accountId": ACCOUNT, "state": self.identity_state(), "list": list,
            "notFound": not_found,
        })
    }

    /// `SearchSnippet/get` (RFC 8621 §5.1): the subject and the body
    /// excerpt of each email with the filter's text marked, `null` where
    /// it does not match.
    fn snippet_get(&self, args: &Value) -> Result<Value, Fault> {
        if !self.config.snippets {
            return Err(fault("unknownMethod", "SearchSnippet/get"));
        }
        let ids = strings(args["emailIds"].as_array().map_or(&[], Vec::as_slice));
        if u64::try_from(ids.len()).unwrap_or(u64::MAX) > self.config.max_get {
            return Err(fault("requestTooLarge", "too many ids"));
        }
        let mut terms = Vec::new();
        marked_terms(&args["filter"], &mut terms);
        let (mut list, mut not_found) = (Vec::new(), Vec::new());
        for id in ids {
            match self.emails.get(&id) {
                Some(email) => list.push(json!({
                    "emailId": id,
                    "subject": excerpt(&email.subject, &terms),
                    "preview": excerpt(&email.body, &terms),
                })),
                None => not_found.push(id),
            }
        }
        Ok(json!({ "accountId": ACCOUNT, "list": list, "notFound": not_found }))
    }

    /// `MDN/send` (RFC 9007 §2.1). The receipt is kept in `receipts`; the
    /// implicit `Email/set` of `onSuccessUpdateEmail` follows.
    fn mdn_send(&mut self, args: &Value) -> Outcome {
        let old = self.email_state();
        let Some(identity) = args["identityId"]
            .as_str()
            .filter(|id| self.identities.contains_key(*id))
            .map(str::to_owned)
        else {
            return Err(fault("invalidArguments", "no such identity"));
        };
        let (mut sent, mut not_sent) = (Map::new(), Map::new());
        let mut answered: HashMap<String, String> = HashMap::new();
        for (key, spec) in args["send"].as_object().cloned().unwrap_or_default() {
            let email_id = spec["forEmailId"].as_str().unwrap_or_default().to_owned();
            let Some(email) = self.emails.get(&email_id) else {
                not_sent.insert(key, json!({"type": "notFound"}));
                continue;
            };
            if email.keywords.contains("$mdnsent") {
                not_sent.insert(key, json!({"type": "mdnAlreadySent"}));
                continue;
            }
            let text = |field: &str| spec[field].as_str().unwrap_or_default().to_owned();
            self.receipts.push(SentReceipt {
                identity: identity.clone(),
                email: email_id.clone(),
                subject: text("subject"),
                text: text("textBody"),
                reporting_ua: spec["reportingUA"].as_str().map(str::to_owned),
            });
            sent.insert(key.clone(), json!({ "forEmailId": email_id }));
            answered.insert(key, email_id);
        }
        let mut out = vec![(
            "MDN/send".to_owned(),
            json!({ "accountId": ACCOUNT, "sent": sent, "notSent": not_sent }),
        )];
        let mut updated = Map::new();
        if let Some(patches) = args["onSuccessUpdateEmail"].as_object() {
            for (key, patch) in patches {
                let Some(email_id) = answered.get(key.trim_start_matches('#')).cloned() else {
                    continue;
                };
                if self
                    .patch(&email_id, patch.as_object().unwrap_or(&Map::new()))
                    .is_ok()
                {
                    updated.insert(email_id, Value::Null);
                }
            }
        }
        if !updated.is_empty() {
            out.push((
                "Email/set".to_owned(),
                json!({
                    "accountId": ACCOUNT, "oldState": old, "newState": self.email_state(),
                    "updated": updated,
                }),
            ));
        }
        Ok(out)
    }

    /// Applies a JMAP patch to email `id`.
    fn patch(&mut self, id: &str, patch: &Map<String, Value>) -> Result<(), Fault> {
        let Some(original) = self.emails.get(id) else {
            return Err(fault("notFound", id));
        };
        let mut email = original.clone();
        let bad = |what: &str| fault("invalidProperties", what);
        for (key, value) in patch {
            if key == "keywords" || key == "mailboxIds" {
                let Some(map) = value.as_object() else {
                    return Err(bad(key));
                };
                let set: BTreeSet<String> = map.keys().cloned().collect();
                if key == "keywords" {
                    email.keywords = set;
                } else {
                    email.mailboxes = set;
                }
            } else if let Some(keyword) = key.strip_prefix("keywords/") {
                match value {
                    Value::Null => email.keywords.remove(&unescape(keyword)),
                    Value::Bool(true) => email.keywords.insert(unescape(keyword)),
                    _ => return Err(bad(key)),
                };
            } else if let Some(mailbox) = key.strip_prefix("mailboxIds/") {
                let mailbox = unescape(mailbox);
                if !self.mailboxes.contains_key(&mailbox) {
                    return Err(bad(key));
                }
                match value {
                    Value::Null => email.mailboxes.remove(&mailbox),
                    Value::Bool(true) => email.mailboxes.insert(mailbox),
                    _ => return Err(bad(key)),
                };
            } else {
                return Err(bad(key));
            }
        }
        if email.mailboxes.is_empty() {
            return Err(bad("mailboxIds"));
        }
        if email != *original {
            self.emails.insert(id.to_owned(), email);
            self.touch(id, Kind::Updated);
        }
        Ok(())
    }

    fn email_set(&mut self, args: &Value) -> Result<Value, Fault> {
        let old = self.email_state();
        let updates = args["update"].as_object().cloned().unwrap_or_default();
        let destroys = strings(args["destroy"].as_array().map_or(&[], Vec::as_slice));
        let total = u64::try_from(updates.len() + destroys.len()).unwrap_or(u64::MAX);
        if total > self.config.max_set {
            return Err(fault("requestTooLarge", "too many objects"));
        }
        let (mut updated, mut not_updated) = (Map::new(), Map::new());
        for (id, patch) in &updates {
            if let Some(kind) = self.config.refuse_emails.get(id) {
                not_updated.insert(id.clone(), json!({ "type": kind }));
                continue;
            }
            let empty = Map::new();
            match self.patch(id, patch.as_object().unwrap_or(&empty)) {
                Ok(()) => updated.insert(id.clone(), Value::Null),
                Err((kind, description)) => not_updated.insert(
                    id.clone(),
                    json!({"type": kind, "description": description}),
                ),
            };
        }
        let (mut destroyed, mut not_destroyed) = (Vec::new(), Map::new());
        for id in destroys {
            if let Some(kind) = self.config.refuse_emails.get(&id) {
                not_destroyed.insert(id, json!({ "type": kind }));
            } else if self.emails.remove(&id).is_some() {
                self.touch(&id, Kind::Destroyed);
                destroyed.push(id);
            } else {
                not_destroyed.insert(id, json!({"type": "notFound"}));
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": old, "newState": self.email_state(),
            "created": null, "updated": updated, "destroyed": destroyed,
            "notCreated": null, "notUpdated": not_updated, "notDestroyed": not_destroyed,
        }))
    }

    fn email_import(
        &mut self,
        args: &Value,
        created: &mut HashMap<String, String>,
    ) -> Result<Value, Fault> {
        let old = self.email_state();
        let (mut done, mut refused) = (Map::new(), Map::new());
        for (key, spec) in args["emails"].as_object().cloned().unwrap_or_default() {
            let blob = spec["blobId"].as_str().unwrap_or_default();
            let Some(raw) = self.blobs.get(blob).cloned() else {
                refused.insert(key, json!({"type": "blobNotFound", "notFound": [blob]}));
                continue;
            };
            let boxes: BTreeSet<String> = spec["mailboxIds"]
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            if boxes.is_empty() || boxes.iter().any(|b| !self.mailboxes.contains_key(b)) {
                refused.insert(
                    key,
                    json!({"type": "invalidProperties", "properties": ["mailboxIds"]}),
                );
                continue;
            }
            let parsed = parse_raw(&raw);
            let twin = self.emails.iter().find(|(_, e)| {
                e.message_id == parsed.message_id
                    && (self.config.one_copy || e.mailboxes.iter().any(|m| boxes.contains(m)))
            });
            if let Some((existing, _)) = twin {
                refused.insert(
                    key,
                    json!({"type": "alreadyExists", "existingId": existing}),
                );
                continue;
            }
            self.clock += 60;
            let id = self.next_id("e");
            let seq = self.counter;
            let email = Email {
                seq,
                blob: blob.to_owned(),
                thread: format!("t{seq}"),
                mailboxes: boxes,
                keywords: spec["keywords"]
                    .as_object()
                    .map(|k| k.keys().cloned().collect())
                    .unwrap_or_default(),
                message_id: parsed.message_id,
                in_reply_to: Vec::new(),
                references: Vec::new(),
                subject: parsed.subject,
                from: (None, parsed.from),
                to: parsed.to,
                cc: Vec::new(),
                bcc: Vec::new(),
                received: spec["receivedAt"]
                    .as_str()
                    .and_then(parse_date)
                    .unwrap_or(self.clock),
                sent: None,
                size: u64::try_from(raw.len()).unwrap_or(0),
                attachment: false,
                body: parsed.body,
            };
            done.insert(
                key.clone(),
                json!({ "id": id, "blobId": blob, "threadId": email.thread, "size": email.size }),
            );
            created.insert(key, id.clone());
            self.emails.insert(id.clone(), email);
            self.touch(&id, Kind::Created);
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": old, "newState": self.email_state(),
            "created": done, "notCreated": refused,
        }))
    }

    fn submission_query(&self, args: &Value) -> Value {
        let emails = strings(
            args["filter"]["emailIds"]
                .as_array()
                .map_or(&[], Vec::as_slice),
        );
        let mut ids: Vec<String> = self
            .submissions
            .iter()
            .filter(|(_, submission)| emails.contains(&submission.email))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort_unstable();
        let start = usize::try_from(args["position"].as_u64().unwrap_or(0)).unwrap_or(0);
        self.query_page(args, &ids, start)
    }

    fn submission_get(&self, args: &Value) -> Value {
        let mut list = Vec::new();
        let mut not_found = Vec::new();
        for id in strings(args["ids"].as_array().map_or(&[], Vec::as_slice)) {
            match self.submissions.get(&id) {
                Some(record) => {
                    let mut doc = json!({
                        "id": id, "emailId": record.email, "undoStatus": record.undo.status(),
                    });
                    if let (Some(wanted), Some(map)) =
                        (args["properties"].as_array(), doc.as_object_mut())
                    {
                        map.retain(|key, _| key == "id" || wanted.iter().any(|name| name == key));
                    }
                    list.push(doc);
                }
                None => not_found.push(id),
            }
        }
        json!({ "accountId": ACCOUNT, "state": "u", "list": list, "notFound": not_found })
    }

    fn submission_set(&mut self, args: &Value, created: &mut HashMap<String, String>) -> Outcome {
        let old = self.email_state();
        let (mut done, mut refused) = (Map::new(), Map::new());
        let mut submitted: HashMap<String, String> = HashMap::new();
        for (key, spec) in args["create"].as_object().cloned().unwrap_or_default() {
            let email_id = match spec["emailId"].as_str() {
                Some(reference) if reference.starts_with('#') => {
                    created.get(reference.trim_start_matches('#')).cloned()
                }
                other => other.map(str::to_owned),
            };
            let identity = spec["identityId"]
                .as_str()
                .and_then(|id| self.identities.get(id))
                .map(|identity| identity.email.clone());
            let mail_from = spec["envelope"]["mailFrom"]["email"]
                .as_str()
                .unwrap_or_default();
            let recipients: Vec<String> = spec["envelope"]["rcptTo"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["email"].as_str().map(str::to_owned))
                .collect();
            let hold = spec["envelope"]["mailFrom"]["parameters"].get("HOLDFOR");
            let seconds = hold
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or_default();
            let hold_until = spec["envelope"]["mailFrom"]["parameters"]
                .get("HOLDUNTIL")
                .and_then(Value::as_str)
                .map(str::to_owned);
            // RFC 4865: HOLDUNTIL needs the extension and a time within what
            // the server advertises, and it excludes HOLDFOR.
            let release_refused = hold_until.as_deref().is_some_and(|text| {
                hold.is_some()
                    || !self.config.future_release.is_some_and(|(interval, last)| {
                        parse_date(text).is_some_and(|at| {
                            at > self.clock && at <= last && at - self.clock <= i64::from(interval)
                        })
                    })
            });
            let refusal = if let Some(kind) = self.config.refuse_submission {
                Some(json!({"type": kind}))
            } else if identity.is_none() {
                Some(json!({"type": "invalidProperties", "properties": ["identityId"]}))
            } else if email_id
                .as_ref()
                .is_none_or(|id| !self.emails.contains_key(id))
            {
                Some(json!({"type": "invalidProperties", "properties": ["emailId"]}))
            } else if !identity.as_deref().is_some_and(|i| allows(i, mail_from)) {
                Some(json!({"type": "forbiddenFrom"}))
            } else if recipients.is_empty() {
                Some(json!({"type": "noRecipients"}))
            } else if (hold.is_some() && (seconds == 0 || seconds > self.config.max_delayed_send))
                || release_refused
            {
                Some(json!({"type": "invalidProperties", "properties": ["envelope"]}))
            } else {
                None
            };
            if let Some(refusal) = refusal {
                refused.insert(key, refusal);
                continue;
            }
            let Some(email_id) = email_id else { continue };
            let raw = self
                .blobs
                .get(&self.email(&email_id).blob)
                .cloned()
                .unwrap_or_default();
            let delivery = Sent {
                from: mail_from.to_owned(),
                recipients,
                raw,
                email: email_id.clone(),
            };
            let undo = if seconds > 0 {
                Undo::Pending(delivery)
            } else {
                match hold_until {
                    Some(until) => self.held.push((delivery, until)),
                    None => self.sent.push(delivery),
                }
                Undo::Final
            };
            let id = self.next_id("sub");
            let response = if self.config.omit_created_undo_status {
                json!({ "id": id })
            } else {
                json!({ "id": id, "undoStatus": undo.status() })
            };
            self.submissions.insert(
                id,
                Submission {
                    email: email_id.clone(),
                    undo,
                },
            );
            done.insert(key.clone(), response);
            submitted.insert(key, email_id);
        }
        let mut updated_submissions = Map::new();
        let mut refused_updates = Map::new();
        if let Some(updates) = args["update"].as_object() {
            for (id, patch) in updates {
                let refusal = match self.submissions.get_mut(id) {
                    None => Some("notFound"),
                    Some(_) if patch["undoStatus"] != "canceled" => Some("invalidProperties"),
                    Some(submission) => {
                        if let Undo::Pending(delivery) = &submission.undo {
                            submitted.insert(id.clone(), delivery.email.clone());
                            submission.undo = Undo::Canceled;
                            updated_submissions.insert(id.clone(), Value::Null);
                            None
                        } else {
                            Some("cannotUnsend")
                        }
                    }
                };
                if let Some(kind) = refusal {
                    refused_updates.insert(id.clone(), json!({ "type": kind }));
                }
            }
        }
        let mut out = vec![(
            "EmailSubmission/set".to_owned(),
            json!({
                "accountId": ACCOUNT, "oldState": "u1", "newState": "u2",
                "created": done, "notCreated": refused,
                "updated": updated_submissions, "notUpdated": refused_updates,
            }),
        )];
        // RFC 8621 §7.5: the implicit `Email/set` follows under the same call id.
        let mut updated = Map::new();
        let mut destroyed = Vec::new();
        if let Some(patches) = args["onSuccessUpdateEmail"].as_object() {
            for (key, patch) in patches {
                let Some(email_id) = submitted.get(key.trim_start_matches('#')).cloned() else {
                    continue;
                };
                if self
                    .patch(&email_id, patch.as_object().unwrap_or(&Map::new()))
                    .is_ok()
                {
                    updated.insert(email_id, Value::Null);
                }
            }
        }
        for key in strings(
            args["onSuccessDestroyEmail"]
                .as_array()
                .map_or(&[], Vec::as_slice),
        ) {
            if let Some(email_id) = submitted.get(key.trim_start_matches('#')).cloned() {
                self.emails.remove(&email_id);
                self.touch(&email_id, Kind::Destroyed);
                destroyed.push(email_id);
            }
        }
        if !updated.is_empty() || !destroyed.is_empty() {
            out.push((
                "Email/set".to_owned(),
                json!({
                    "accountId": ACCOUNT, "oldState": old, "newState": self.email_state(),
                    "updated": updated, "destroyed": destroyed,
                }),
            ));
        }
        Ok(out)
    }

    /// Runs one API request; the `Response`.
    fn api(&mut self, body: &[u8]) -> Response {
        let Ok(request) = serde_json::from_slice::<Value>(body) else {
            return problem(400, "urn:ietf:params:jmap:error:notJSON");
        };
        let Some(calls) = request["methodCalls"].as_array() else {
            return problem(400, "urn:ietf:params:jmap:error:notRequest");
        };
        if u64::try_from(calls.len()).unwrap_or(u64::MAX) > self.config.max_calls {
            return problem(400, "urn:ietf:params:jmap:error:limit");
        }
        let using = strings(request["using"].as_array().map_or(&[], Vec::as_slice));
        let mut responses: Vec<(String, Value, String)> = Vec::new();
        let mut created = HashMap::new();
        let mut truncated = false;
        for call in calls {
            let name = call[0].as_str().unwrap_or_default().to_owned();
            let id = call[2].as_str().unwrap_or_default().to_owned();
            let outcome = resolve(&call[1], &responses)
                .and_then(|args| self.dispatch(&using, &name, &args, &mut created));
            let garble = self
                .config
                .garble
                .filter(|(method, _)| *method == name)
                .map(|(_, garble)| garble);
            match garble {
                None => {}
                Some(Garble::Unanswered) => continue,
                Some(Garble::Empty) => {
                    responses.push((name, json!({ "accountId": ACCOUNT }), id));
                    continue;
                }
                Some(Garble::Malformed) => {
                    responses.push((name, json!({ "created": 7, "sent": 7 }), id));
                    continue;
                }
                Some(Garble::Truncated) => truncated = true,
            }
            match outcome {
                Ok(answers) => {
                    responses.extend(answers.into_iter().map(|(n, v)| (n, v, id.clone())));
                }
                Err((kind, description)) => responses.push((
                    "error".to_owned(),
                    json!({ "type": kind, "description": description }),
                    id,
                )),
            }
        }
        let mut response = Response::json(
            200,
            &json!({
                "methodResponses": responses.into_iter().map(|(n, v, i)| json!([n, v, i])).collect::<Vec<_>>(),
                "sessionState": self.config.session_state,
            }),
        );
        if truncated && let Response::Full { body, .. } = &mut response {
            body.truncate(body.len() / 2);
        }
        response
    }

    fn session(&self) -> Value {
        let mut mail = json!({ "urn:ietf:params:jmap:mail": {} });
        if let Some(map) = mail.as_object_mut() {
            if self.config.submission {
                let mut extensions = Map::from_iter([("SIZE".to_owned(), json!([]))]);
                if self.config.dsn {
                    extensions.insert("DSN".into(), json!([]));
                }
                if let Some((interval, last)) = self.config.future_release {
                    extensions.insert(
                        "FUTURERELEASE".into(),
                        json!([interval.to_string(), format_utc(last)]),
                    );
                }
                map.insert(
                    "urn:ietf:params:jmap:submission".into(),
                    json!({
                        "maxDelayedSend": self.config.max_delayed_send,
                        "submissionExtensions": extensions,
                    }),
                );
            }
            if self.config.quota {
                map.insert("urn:ietf:params:jmap:quota".into(), json!({}));
            }
            if self.config.mdn {
                map.insert("urn:ietf:params:jmap:mdn".into(), json!({}));
            }
            if self.config.vacation {
                map.insert("urn:ietf:params:jmap:vacationresponse".into(), json!({}));
            }
            if self.config.sieve {
                map.insert(
                    "urn:ietf:params:jmap:sieve".into(),
                    json!({
                        "maxSizeScriptName": 512, "maxSizeScript": self.config.max_script_size,
                        "maxNumberScripts": 5,
                        "maxNumberRedirects": self.config.max_redirects,
                        "sieveExtensions": self.config.sieve_extensions,
                        "notificationMethods": if self.config.notification_methods.is_empty() {
                            Value::Null
                        } else {
                            json!(self.config.notification_methods)
                        },
                        "externalLists": null,
                    }),
                );
            }
        }
        let mut session = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": self.config.max_upload,
                    "maxCallsInRequest": self.config.max_calls,
                    "maxObjectsInGet": self.config.max_get,
                    "maxObjectsInSet": self.config.max_set,
                    "maxConcurrentUpload": self.config.max_concurrent_uploads,
                    "maxConcurrentRequests": self.config.max_concurrent_requests,
                    "maxSizeRequest": self.config.max_request, "collationAlgorithms": [],
                },
                "urn:ietf:params:jmap:mail": {},
            },
            "accounts": { (self.config.primary_account): {
                "name": USER, "isPersonal": true, "isReadOnly": false, "accountCapabilities": mail,
            } },
            "primaryAccounts": { "urn:ietf:params:jmap:mail": self.config.primary_account },
            "username": USER,
            "apiUrl": format!("{}/jmap/api", self.base),
            "downloadUrl": format!("{}/jmap/download/{{accountId}}/{{blobId}}/{{name}}?type={{type}}", self.base),
            "uploadUrl": format!("{}/jmap/upload/{{accountId}}/", self.base),
            "state": self.config.session_state,
        });
        if let Some(shared) = self.config.shared_account {
            session["accounts"][shared] = json!({
                "name": "Shared", "isPersonal": false, "isReadOnly": false,
                "accountCapabilities": { "urn:ietf:params:jmap:mail": {} },
            });
        }
        if self.config.principals {
            session["capabilities"]["urn:ietf:params:jmap:principals"] =
                json!({ "currentUserPrincipalId": "p1" });
            session["primaryAccounts"]["urn:ietf:params:jmap:principals"] =
                json!(self.config.primary_account);
        }
        if self.config.contacts {
            let contacts = "urn:ietf:params:jmap:contacts";
            session["capabilities"][contacts] = json!({});
            session["primaryAccounts"][contacts] = json!(self.config.primary_account);
            session["accounts"][self.config.primary_account]["accountCapabilities"][contacts] =
                json!({});
        }
        if self.config.push {
            session["eventSourceUrl"] = json!(format!(
                "{}/jmap/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}",
                self.base
            ));
        }
        if self.config.web_socket {
            session["capabilities"]["urn:ietf:params:jmap:websocket"] = json!({
                "url": format!("ws{}/jmap/ws", self.base.trim_start_matches("http")),
                "supportsPush": self.config.web_socket_push,
            });
        }
        if self.config.sieve {
            session["capabilities"]["urn:ietf:params:jmap:sieve"] =
                json!({ "implementation": "Fake Sieve 1.0" });
        }
        if self.config.relative_urls {
            session["apiUrl"] = json!("/jmap/api");
            session["downloadUrl"] =
                json!("/jmap/download/{accountId}/{blobId}/{name}?type={type}");
            // Relative to the session's own path.
            session["uploadUrl"] = json!("upload/{accountId}/");
            if self.config.push {
                session["eventSourceUrl"] =
                    json!("/jmap/events?types={types}&closeafter={closeafter}&ping={ping}");
            }
            if self.config.web_socket {
                session["capabilities"]["urn:ietf:params:jmap:websocket"]["url"] =
                    json!("ws:/jmap/ws");
            }
        }
        session
    }
}

/// The one `VacationResponse` an account has, and its Sieve scripts.
impl Model {
    const VACATION_PROPERTIES: [&'static str; 6] = [
        "isEnabled",
        "fromDate",
        "toDate",
        "subject",
        "textBody",
        "htmlBody",
    ];

    fn vacation_get(&self, args: &Value) -> Value {
        let mut object = self.vacation.clone();
        object.insert("id".to_owned(), json!("singleton"));
        let (list, not_found): (Vec<Value>, Vec<String>) = match args.get("ids") {
            Some(Value::Array(ids)) => {
                let (found, missing): (Vec<_>, Vec<_>) =
                    strings(ids).into_iter().partition(|id| id == "singleton");
                (
                    found
                        .iter()
                        .map(|_| Value::Object(object.clone()))
                        .collect(),
                    missing,
                )
            }
            _ => (vec![Value::Object(object)], Vec::new()),
        };
        json!({ "accountId": ACCOUNT, "state": "v1", "list": list, "notFound": not_found })
    }

    fn vacation_set(&mut self, args: &Value) -> Value {
        let mut updated = Map::new();
        let mut not_updated = Map::new();
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            let patch = patch.as_object().cloned().unwrap_or_default();
            if id != "singleton" {
                not_updated.insert(id.clone(), json!({ "type": "notFound" }));
                continue;
            }
            if let Some(bad) = patch
                .keys()
                .find(|key| !Self::VACATION_PROPERTIES.contains(&key.as_str()))
            {
                not_updated.insert(
                    id.clone(),
                    json!({ "type": "invalidProperties", "properties": [bad] }),
                );
                continue;
            }
            let mut next = self.vacation.clone();
            next.extend(patch);
            if let (Some(from), Some(to)) = (next["fromDate"].as_str(), next["toDate"].as_str())
                && to < from
            {
                not_updated.insert(
                    id.clone(),
                    json!({
                        "type": "invalidProperties", "properties": ["toDate"],
                        "description": "toDate is before fromDate",
                    }),
                );
                continue;
            }
            self.vacation = next;
            updated.insert(id.clone(), Value::Null);
        }
        json!({
            "accountId": ACCOUNT, "oldState": "v1", "newState": "v1",
            "updated": updated, "notUpdated": not_updated,
        })
    }

    fn script_get(&self, args: &Value) -> Value {
        let json_of = |id: &str, script: &Script| {
            json!({
                "id": id, "name": script.name, "blobId": script.blob,
                "isActive": script.active,
            })
        };
        let (mut list, mut not_found) = (Vec::new(), Vec::new());
        match args.get("ids") {
            Some(Value::Array(ids)) => {
                for id in strings(ids) {
                    match self.scripts.get(&id) {
                        Some(script) => list.push(json_of(&id, script)),
                        None => not_found.push(id),
                    }
                }
            }
            _ => list.extend(self.scripts.iter().map(|(id, s)| json_of(id, s))),
        }
        json!({
            "accountId": ACCOUNT, "state": "sv1", "list": list, "notFound": not_found,
        })
    }

    /// Why `name` with the content of `blob` cannot be script `own` (RFC
    /// 9661 §2.4); the script's name and blob when it can.
    fn script_check(
        &self,
        name: Option<&str>,
        blob: Option<&str>,
        own: Option<&str>,
    ) -> Result<(String, String), Value> {
        let (Some(name), Some(blob)) = (name, blob) else {
            return Err(json!({ "type": "invalidProperties", "properties": ["name", "blobId"] }));
        };
        if let Some((existing, _)) = self
            .scripts
            .iter()
            .find(|(id, script)| script.name == name && Some(id.as_str()) != own)
        {
            return Err(json!({ "type": "alreadyExists", "existingId": existing }));
        }
        self.script_content_check(blob)?;
        Ok((name.to_owned(), blob.to_owned()))
    }

    /// Why the content of `blob` cannot be a script (RFC 9661 §2.2).
    fn script_content_check(&self, blob: &str) -> Result<(), Value> {
        let Some(bytes) = self.blobs.get(blob) else {
            return Err(json!({ "type": "blobNotFound" }));
        };
        if self
            .config
            .max_script_size
            .is_some_and(|most| u64::try_from(bytes.len()).unwrap_or(u64::MAX) > most)
        {
            return Err(json!({ "type": "tooLarge" }));
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Err(json!({ "type": "invalidSieve", "description": "not UTF-8" }));
        };
        for line in text.lines().filter(|line| line.starts_with("require ")) {
            for extension in line.split('"').skip(1).step_by(2) {
                if !self.config.sieve_extensions.contains(&extension) {
                    return Err(json!({
                        "type": "invalidSieve",
                        "description": format!("line 1: unsupported extension {extension}"),
                    }));
                }
            }
        }
        Ok(())
    }

    /// `SieveScript/validate`: whether the content of a blob is a script
    /// the server would store, without storing it.
    fn script_validate(&self, args: &Value) -> Value {
        let error = match args["blobId"].as_str() {
            Some(blob) => self.script_content_check(blob).err(),
            None => Some(json!({ "type": "invalidProperties", "properties": ["blobId"] })),
        };
        json!({ "accountId": ACCOUNT, "error": error })
    }

    fn script_set(&mut self, args: &Value, created: &mut HashMap<String, String>) -> Value {
        let mut created_out = Map::new();
        let mut updated_out = Map::new();
        let mut not_created = Map::new();
        let mut not_updated = Map::new();
        let mut not_destroyed = Map::new();
        let mut destroyed = Vec::new();
        for (creation, props) in args["create"].as_object().into_iter().flatten() {
            match self.script_check(props["name"].as_str(), props["blobId"].as_str(), None) {
                Ok((name, blob)) => {
                    let id = self.next_id("sc");
                    self.scripts.insert(
                        id.clone(),
                        Script {
                            name,
                            blob,
                            active: false,
                        },
                    );
                    created.insert(creation.clone(), id.clone());
                    created_out.insert(creation.clone(), json!({ "id": id }));
                }
                Err(error) => {
                    not_created.insert(creation.clone(), error);
                }
            }
        }
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            let Some(script) = self.scripts.get(id) else {
                not_updated.insert(id.clone(), json!({ "type": "notFound" }));
                continue;
            };
            let name = patch["name"].as_str().unwrap_or(&script.name);
            let blob = patch["blobId"].as_str().unwrap_or(&script.blob);
            match self.script_check(Some(name), Some(blob), Some(id)) {
                Ok((name, blob)) => {
                    if let Some(script) = self.scripts.get_mut(id) {
                        script.name = name;
                        script.blob = blob;
                    }
                    updated_out.insert(id.clone(), Value::Null);
                }
                Err(error) => {
                    not_updated.insert(id.clone(), error);
                }
            }
        }
        for id in strings(args["destroy"].as_array().map_or(&[], Vec::as_slice)) {
            match self.scripts.get(&id) {
                None => {
                    not_destroyed.insert(id, json!({ "type": "notFound" }));
                }
                Some(script) if script.active => {
                    not_destroyed.insert(id, json!({ "type": "sieveIsActive" }));
                }
                Some(_) => {
                    self.scripts.remove(&id);
                    destroyed.push(id);
                }
            }
        }
        let all_done = not_created.is_empty() && not_updated.is_empty() && not_destroyed.is_empty();
        if all_done && args["onSuccessDeactivateScript"] == true {
            for (id, script) in &mut self.scripts {
                if script.active {
                    script.active = false;
                    updated_out.insert(id.clone(), json!({ "isActive": false }));
                }
            }
        }
        let target = args["onSuccessActivateScript"]
            .as_str()
            .and_then(|reference| match reference.strip_prefix('#') {
                Some(creation) => created.get(creation).cloned(),
                None => Some(reference.to_owned()),
            });
        if all_done && let Some(target) = target.filter(|id| self.scripts.contains_key(id)) {
            for (id, script) in &mut self.scripts {
                if script.active && *id != target {
                    script.active = false;
                    updated_out.insert(id.clone(), json!({ "isActive": false }));
                }
            }
            if let Some(script) = self.scripts.get_mut(&target) {
                script.active = true;
            }
            match created_out
                .values_mut()
                .find(|created| created["id"] == target.as_str())
            {
                Some(created) => created["isActive"] = json!(true),
                None => {
                    updated_out.insert(target, json!({ "isActive": true }));
                }
            }
        }
        json!({
            "accountId": ACCOUNT, "oldState": "sv1", "newState": "sv1",
            "created": created_out, "updated": updated_out, "destroyed": destroyed,
            "notCreated": not_created, "notUpdated": not_updated, "notDestroyed": not_destroyed,
        })
    }

    /// Adds a Sieve script, as a second client would; its id.
    pub(super) fn add_script(&mut self, name: &str, content: &str, active: bool) -> String {
        let blob = self.next_id("b");
        self.blobs.insert(blob.clone(), content.as_bytes().to_vec());
        let id = self.next_id("sc");
        if active {
            for script in self.scripts.values_mut() {
                script.active = false;
            }
        }
        self.scripts.insert(
            id.clone(),
            Script {
                name: name.to_owned(),
                blob,
                active,
            },
        );
        id
    }

    /// The content of the script called `name`.
    pub(super) fn script_text(&self, name: &str) -> Option<String> {
        let script = self.scripts.values().find(|script| script.name == name)?;
        String::from_utf8(self.blobs.get(&script.blob)?.clone()).ok()
    }

    /// The name of the active script.
    pub(super) fn active_script(&self) -> Option<String> {
        self.scripts
            .values()
            .find(|script| script.active)
            .map(|script| script.name.clone())
    }
}

/// Whether `identity` (an address or `*@domain`) may send as `from`.
fn allows(identity: &str, from: &str) -> bool {
    match identity.strip_prefix("*@") {
        Some(domain) => from
            .rsplit_once('@')
            .is_some_and(|(_, d)| d.eq_ignore_ascii_case(domain)),
        None => identity.eq_ignore_ascii_case(from),
    }
}

fn problem(status: u16, kind: &str) -> Response {
    Response::json(status, &json!({ "type": kind, "status": status }))
}

fn strings(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn state_number(text: &str, prefix: char) -> Option<u64> {
    text.strip_prefix(prefix)?.parse().ok()
}

/// What a message blob says of itself.
struct Parsed {
    subject: String,
    from: String,
    to: Vec<String>,
    message_id: String,
    body: String,
}

fn parse_raw(raw: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut parsed = Parsed {
        subject: String::new(),
        from: String::new(),
        to: Vec::new(),
        message_id: String::new(),
        body: body.to_owned(),
    };
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let address = |v: &str| {
            v.split_once('<')
                .and_then(|(_, rest)| rest.split_once('>'))
                .map_or(v.to_owned(), |(a, _)| a.to_owned())
        };
        match name.to_ascii_lowercase().as_str() {
            "subject" => value.clone_into(&mut parsed.subject),
            "from" => parsed.from = address(value),
            "to" => parsed.to = value.split(',').map(|a| address(a.trim())).collect(),
            "message-id" => parsed.message_id = value.trim_matches(['<', '>']).to_owned(),
            _ => {}
        }
    }
    parsed
}

/// Replaces `#`-prefixed arguments by what they point at (RFC 8620 §3.7).
fn resolve(args: &Value, responses: &[(String, Value, String)]) -> Result<Value, Fault> {
    let Some(map) = args.as_object() else {
        return Ok(args.clone());
    };
    let mut out = Map::new();
    for (key, value) in map {
        let Some(name) = key.strip_prefix('#') else {
            out.insert(key.clone(), value.clone());
            continue;
        };
        let reference = |what: &str| fault("invalidResultReference", what);
        let call = value["resultOf"].as_str().unwrap_or_default();
        let Some((_, result, _)) = responses
            .iter()
            .find(|(method, _, id)| id == call && *method == value["name"])
        else {
            return Err(reference("no such call"));
        };
        let path = value["path"].as_str().unwrap_or_default();
        out.insert(
            name.to_owned(),
            pointer(result, path).ok_or_else(|| reference(path))?,
        );
    }
    Ok(Value::Object(out))
}

/// JSON Pointer with the `*` extension of RFC 8620 §3.7.
fn pointer(value: &Value, path: &str) -> Option<Value> {
    let mut current = vec![value.clone()];
    let mut wild = false;
    for token in path.split('/').skip(1) {
        let token = unescape(token);
        let mut next = Vec::new();
        for item in current {
            if token == "*" {
                wild = true;
                next.extend(item.as_array()?.iter().cloned());
            } else {
                next.push(match &item {
                    Value::Object(map) => map.get(&token)?.clone(),
                    Value::Array(items) => items.get(token.parse::<usize>().ok()?)?.clone(),
                    _ => return None,
                });
            }
        }
        current = next;
    }
    if wild {
        Some(Value::Array(
            current
                .into_iter()
                .flat_map(|item| match item {
                    Value::Array(items) => items,
                    other => vec![other],
                })
                .collect(),
        ))
    } else {
        current.pop()
    }
}

/// How many requests of one kind the server has under way, and the most it
/// had at once.
#[derive(Default)]
struct Flight {
    active: AtomicUsize,
    peak: AtomicUsize,
}

struct Shared {
    model: Mutex<Model>,
    changed: Condvar,
    stop: Arc<AtomicBool>,
    api: Flight,
    uploads: Flight,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Model> {
        self.model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Writes the pushes that come up to one event stream, until the
    /// streams are closed (`epoch` moved on) or the server stops.
    fn stream(&self, stream: &mut TcpStream, epoch: u64, mut next: usize) {
        loop {
            let mut model = self.lock();
            while model.pushes.len() == next
                && model.epoch == epoch
                && !self.stop.load(Ordering::SeqCst)
            {
                model = match self.changed.wait_timeout(model, Duration::from_millis(100)) {
                    Ok((guard, _)) => guard,
                    Err(poisoned) => poisoned.into_inner().0,
                };
            }
            let pending: Vec<String> = model
                .pushes
                .get(next..)
                .unwrap_or_default()
                .iter()
                .map(|push| push.event.clone())
                .collect();
            next = model.pushes.len();
            let done = model.epoch != epoch || self.stop.load(Ordering::SeqCst);
            drop(model);
            for chunk in pending {
                if stream.write_all(chunk.as_bytes()).is_err() || stream.flush().is_err() {
                    return;
                }
            }
            if done {
                return;
            }
        }
    }

    /// Serves one accepted WebSocket (RFC 8887): records what the client
    /// sends and, once it enables push, writes the pushes that come up,
    /// until the sockets are closed (`epoch` moved on) or the server stops.
    fn socket(&self, stream: TcpStream, index: usize, epoch: u64) {
        // A short timeout lets the loop look for pushes between messages.
        drop(stream.set_read_timeout(Some(Duration::from_millis(20))));
        let mut socket = WebSocket::from_raw_socket(stream, Role::Server, None);
        let mut next: Option<usize> = None;
        loop {
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let mut model = self.lock();
                    if let Some(opened) = model.sockets.get_mut(index) {
                        opened.messages.push(text.as_str().to_owned());
                    }
                    if text.as_str().contains("WebSocketPushEnable") {
                        next = Some(model.pushes.len());
                    }
                    drop(model);
                    self.changed.notify_all();
                }
                Ok(Message::Close(_)) | Err(Error::ConnectionClosed | Error::AlreadyClosed) => {
                    return;
                }
                Ok(_) => {}
                Err(Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
            let (pending, done) = {
                let model = self.lock();
                let pending: Vec<Message> = match next.as_mut() {
                    Some(from) => {
                        let found = model
                            .pushes
                            .get(*from..)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|push| push.socket.clone())
                            .collect();
                        *from = model.pushes.len();
                        found
                    }
                    None => Vec::new(),
                };
                (
                    pending,
                    model.epoch != epoch || self.stop.load(Ordering::SeqCst),
                )
            };
            for message in pending {
                if socket.send(message).is_err() {
                    return;
                }
            }
            if done {
                drop(socket.close(None));
                return;
            }
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "a handler thread of the fake server; waiting makes requests overlap"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

struct Handle(Arc<Shared>);

impl Handler for Handle {
    fn handle(&self, request: Request) -> Response {
        let shared = &self.0;
        let flight = match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/jmap/api") => &shared.api,
            ("POST", path) if path.starts_with("/jmap/upload/") => &shared.uploads,
            _ => return self.respond(request),
        };
        let latency = shared.lock().config.latency;
        let now = flight.active.fetch_add(1, Ordering::SeqCst) + 1;
        flight.peak.fetch_max(now, Ordering::SeqCst);
        pause(latency);
        let response = self.respond(request);
        flight.active.fetch_sub(1, Ordering::SeqCst);
        response
    }
}

impl Handle {
    fn respond(&self, request: Request) -> Response {
        let shared = &self.0;
        let mut model = shared.lock();
        let body = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        model.log.push(Logged {
            method: request.method.clone(),
            path: request.path.clone(),
            query: request.query.clone(),
            auth: request.header("authorization").map(str::to_owned),
            content_type: request.header("content-type").map(str::to_owned),
            last_event_id: request.header("last-event-id").map(str::to_owned),
            range: request.header("range").map(str::to_owned),
            length: request.body.len(),
            body,
        });
        if let Some(status) = model.script.pop_front() {
            let mut response = Response::status(status);
            if let Response::Full { headers, .. } = &mut response {
                headers.append(&mut model.script_headers);
            }
            return response;
        }
        if let Some((path, status)) = model.config.fail_path
            && request.path.starts_with(path)
        {
            return Response::status(status);
        }
        if let Some(expected) = &model.config.auth
            && request.header("authorization") != Some(expected.as_str())
        {
            return Response::status(401);
        }
        let upload_path = format!("/jmap/upload/{ACCOUNT}/");
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/.well-known/jmap") => Response::Full {
                status: 301,
                headers: vec![("Location".into(), "/jmap/session".into())],
                content_type: "text/plain",
                body: Vec::new(),
            },
            ("GET", "/jmap/session") => Response::json(200, &model.session()),
            ("POST", "/jmap/api") => model.api(&request.body),
            ("POST", path) if path == upload_path => {
                let size = u64::try_from(request.body.len()).unwrap_or(u64::MAX);
                if size > model.config.max_upload {
                    return Response::status(413);
                }
                let blob = model.next_id("b");
                model.blobs.insert(blob.clone(), request.body);
                Response::json(
                    200,
                    &json!({ "accountId": ACCOUNT, "blobId": blob, "type": "message/rfc822", "size": size }),
                )
            }
            ("GET", path) if path.starts_with("/jmap/download/") => {
                let blob = path.split('/').nth(4).unwrap_or_default();
                match model.blobs.get(blob) {
                    Some(bytes) => {
                        let wanted = request
                            .header("range")
                            .filter(|_| model.config.range)
                            .and_then(|range| range.strip_prefix("bytes="))
                            .and_then(|range| range.split_once('-'))
                            .and_then(|(from, to)| {
                                Some((from.parse::<usize>().ok()?, to.parse::<usize>().ok()?))
                            });
                        match wanted {
                            Some((from, _)) if from >= bytes.len() => Response::status(416),
                            Some((from, to)) => {
                                let last = to.min(bytes.len() - 1);
                                Response::Full {
                                    status: 206,
                                    headers: vec![(
                                        "Content-Range".to_owned(),
                                        format!("bytes {from}-{last}/{}", bytes.len()),
                                    )],
                                    content_type: "application/octet-stream",
                                    body: bytes[from..=last].to_vec(),
                                }
                            }
                            None => Response::Full {
                                status: 200,
                                headers: Vec::new(),
                                content_type: "application/octet-stream",
                                body: bytes.clone(),
                            },
                        }
                    }
                    None => Response::status(404),
                }
            }
            ("GET", "/jmap/events") if model.config.push => {
                let epoch = model.epoch;
                let next = model.pushes.len();
                model.streams += 1;
                shared.changed.notify_all();
                drop(model);
                let shared = Arc::clone(shared);
                Response::Stream(Box::new(move |stream| shared.stream(stream, epoch, next)))
            }
            ("GET", "/jmap/ws") if model.config.web_socket && model.config.web_socket_accepts => {
                let Some(key) = request.header("sec-websocket-key") else {
                    return Response::status(400);
                };
                let accept = derive_accept_key(key.as_bytes());
                let protocol = request.header("sec-websocket-protocol").map(str::to_owned);
                let (epoch, index) = (model.epoch, model.sockets.len());
                model.sockets.push(Socket {
                    protocol: protocol.clone(),
                    messages: Vec::new(),
                });
                shared.changed.notify_all();
                drop(model);
                let shared = Arc::clone(shared);
                let mut headers = vec![("Sec-WebSocket-Accept".to_owned(), accept)];
                if let Some(protocol) = protocol {
                    headers.push(("Sec-WebSocket-Protocol".to_owned(), protocol));
                }
                Response::Upgrade {
                    headers,
                    then: Box::new(move |stream| shared.socket(stream, index, epoch)),
                }
            }
            _ => Response::status(404),
        }
    }
}

/// A running fake server; dropping it stops it.
pub(super) struct Fake {
    shared: Arc<Shared>,
    base: String,
}

impl Fake {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            model: Mutex::new(Model::new(base.clone())),
            changed: Condvar::new(),
            stop: Arc::clone(&stop),
            api: Flight::default(),
            uploads: Flight::default(),
        });
        serve(listener, stop, Arc::new(Handle(Arc::clone(&shared))));
        Self { shared, base }
    }

    /// The URL a client is given: the session resource.
    pub(super) fn session_url(&self) -> String {
        format!("{}/jmap/session", self.base)
    }

    /// `http://host:port`, as a bare server address.
    pub(super) fn base(&self) -> &str {
        &self.base
    }

    /// Reads or changes the server's data.
    pub(super) fn with<R>(&self, work: impl FnOnce(&mut Model) -> R) -> R {
        work(&mut self.shared.lock())
    }

    /// Every request so far.
    pub(super) fn requests(&self) -> Vec<Logged> {
        self.with(|model| model.log.clone())
    }

    /// The most API requests the server had under way at once.
    pub(super) fn peak_api_requests(&self) -> usize {
        self.shared.api.peak.load(Ordering::SeqCst)
    }

    /// The most uploads the server had under way at once.
    pub(super) fn peak_uploads(&self) -> usize {
        self.shared.uploads.peak.load(Ordering::SeqCst)
    }

    /// The API requests so far.
    pub(super) fn api_requests(&self) -> Vec<Logged> {
        self.requests()
            .into_iter()
            .filter(|r| r.path == "/jmap/api")
            .collect()
    }

    /// Forgets the requests so far.
    pub(super) fn clear_log(&self) {
        self.with(|model| model.log.clear());
    }

    /// Sends news to every open event stream and WebSocket.
    fn push(&self, event: &str, socket: Option<Message>) {
        self.with(|model| {
            model.pushes.push(Pushed {
                event: event.to_owned(),
                socket,
            });
        });
        self.shared.changed.notify_all();
    }

    /// A `StateChange` for `account`.
    pub(super) fn push_state(&self, account: &str) {
        let state = self.with(|model| model.email_state());
        let change = format!(
            "{{\"@type\":\"StateChange\",\"changed\":{{\"{account}\":{{\"Email\":\"{state}\"}}}}}}"
        );
        self.push(
            &format!("event: state\ndata: {change}\n\n"),
            Some(Message::text(change)),
        );
    }

    /// A `StateChange` for `account` with the new `state` of each of
    /// `types`; its event carries `push_state` as `id`.
    pub(super) fn push_change(&self, account: &str, types: &[(&str, &str)], push_state: &str) {
        let changed: Map<String, Value> = types
            .iter()
            .map(|(kind, state)| ((*kind).to_owned(), json!(state)))
            .collect();
        let change = json!({
            "@type": "StateChange",
            "changed": { (account): changed },
            "pushState": push_state,
        })
        .to_string();
        self.push(
            &format!("id: {push_state}\nevent: state\ndata: {change}\n\n"),
            Some(Message::text(change)),
        );
    }

    /// A keep-alive: a `ping` event, a ping frame.
    pub(super) fn push_ping(&self) {
        self.push(
            "event: ping\ndata: {\"interval\": 60}\n\n",
            Some(Message::Ping(Bytes::new())),
        );
    }

    /// Ends every open event stream.
    pub(super) fn close_streams(&self) {
        self.with(|model| model.epoch += 1);
        self.shared.changed.notify_all();
    }

    /// Blocks until `ready` holds of the server's data.
    pub(super) fn await_model(&self, what: &str, ready: impl Fn(&Model) -> bool) {
        let mut model = self.shared.lock();
        while !ready(&model) {
            let (guard, result) = self
                .shared
                .changed
                .wait_timeout(model, Duration::from_secs(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            model = guard;
            assert!(!result.timed_out(), "{what}");
        }
    }

    /// Blocks until `count` event streams have been opened in all.
    pub(super) fn await_streams(&self, count: usize) {
        self.await_model("no event stream was opened", |model| model.streams >= count);
    }

    /// Blocks until `count` WebSockets have been accepted in all and each
    /// has sent its first message: the one that enables push.
    pub(super) fn await_sockets(&self, count: usize) {
        self.await_model("no WebSocket enabled push", |model| {
            model.sockets.len() >= count
                && model
                    .sockets
                    .iter()
                    .all(|socket| !socket.messages.is_empty())
        });
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.changed.notify_all();
        // Wakes the accept loop so that it sees the flag.
        drop(TcpStream::connect(self.base.trim_start_matches("http://")));
    }
}

impl Model {
    /// The server forgets its change history: states older than now can
    /// no longer be calculated from.
    pub(super) fn forget_history(&mut self) {
        self.mail.forget();
        self.mailboxes_log.forget();
        self.identities_log.forget();
    }

    /// The server's clock, in Unix seconds.
    pub(super) fn now(&self) -> i64 {
        self.clock
    }

    /// Adds an identity, as a second client would.
    pub(super) fn add_identity(&mut self, id: &str, email: &str) {
        self.identities.insert(
            id.to_owned(),
            Identity {
                name: "Ada".to_owned(),
                email: email.to_owned(),
                reply_to: None,
                text_signature: String::new(),
                html_signature: String::new(),
                bcc: None,
                may_delete: false,
            },
        );
        self.identities_log.record(id, Kind::Created);
    }

    pub(super) fn edit_identity(&mut self, id: &str, change: impl FnOnce(&mut Identity)) {
        let Some(identity) = self.identities.get_mut(id) else {
            panic!("no identity {id}");
        };
        change(identity);
        self.identities_log.record(id, Kind::Updated);
    }

    pub(super) fn remove_identity(&mut self, id: &str) {
        assert!(self.identities.remove(id).is_some(), "no identity {id}");
        self.identities_log.record(id, Kind::Destroyed);
    }

    pub(super) fn edit_mailbox(&mut self, id: &str, change: impl FnOnce(&mut Mailbox)) {
        let Some(mailbox) = self.mailboxes.get_mut(id) else {
            panic!("no mailbox {id}");
        };
        change(mailbox);
        self.mailboxes_log.record(id, Kind::Updated);
    }

    /// Removes an empty mailbox, as a second client would.
    pub(super) fn remove_mailbox(&mut self, id: &str) {
        assert!(
            !self
                .emails
                .values()
                .any(|email| email.mailboxes.contains(id)),
            "mailbox {id} is not empty"
        );
        assert!(self.mailboxes.remove(id).is_some(), "no mailbox {id}");
        self.mailboxes_log.record(id, Kind::Destroyed);
    }
}

/// The texts of the `text`, `subject` and `body` conditions of `filter`
/// (those under `NOT` excepted): what a snippet marks.
fn marked_terms(filter: &Value, terms: &mut Vec<String>) {
    let Some(map) = filter.as_object() else {
        return;
    };
    match map.get("operator").and_then(Value::as_str) {
        Some("NOT") => {}
        Some(_) => {
            for condition in map
                .get("conditions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                marked_terms(condition, terms);
            }
        }
        None => {
            for key in ["text", "subject", "body"] {
                if let Some(term) = map.get(key).and_then(Value::as_str) {
                    terms.push(term.to_owned());
                }
            }
        }
    }
}

/// `text` as RFC 8621 §5.1 has a snippet show it: `&`, `<` and `>`
/// escaped, every match of `terms` (ASCII case aside) wrapped in `<mark>`,
/// at most 255 bytes around the first match. `None` when nothing matches.
fn excerpt(text: &str, terms: &[String]) -> Option<String> {
    let lowered = text.to_ascii_lowercase();
    let mut hits: Vec<(usize, usize)> = terms
        .iter()
        .filter(|term| !term.is_empty())
        .flat_map(|term| {
            lowered
                .match_indices(&term.to_ascii_lowercase())
                .map(|(at, hit)| (at, at + hit.len()))
                .collect::<Vec<_>>()
        })
        .collect();
    hits.sort_unstable();
    let first = hits.first()?.0;
    let mut from = first.saturating_sub(40);
    while !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = (from + 255).min(text.len());
    while !text.is_char_boundary(to) {
        to -= 1;
    }
    let escape = |part: &str| {
        part.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut out = String::new();
    let mut cursor = from;
    for (start, end) in hits {
        if start < cursor || end > to {
            continue;
        }
        out.push_str(&escape(text.get(cursor..start).unwrap_or_default()));
        out.push_str("<mark>");
        out.push_str(&escape(text.get(start..end).unwrap_or_default()));
        out.push_str("</mark>");
        cursor = end;
    }
    out.push_str(&escape(text.get(cursor..to).unwrap_or_default()));
    Some(out)
}
