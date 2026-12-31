//! Stand-ins for the services a host supplies, each following the contract
//! its trait documents. Cloning one gives another handle to the same state,
//! so a test keeps a handle while the engine owns another.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fluxmail_proto::{
    Account, AccountId, Auth, CertificateInfo, Correspondent, EmailAddress, Endpoint, ImapSettings,
    MailboxRole, MessageFlags, NewAccount, Security, ServerProtocol, ServerSettings, SystemProxy,
};

use crate as engine;
use crate::{
    Authority, Clock, Connector, CopyUid, Credential, Discovery, DiscoveryError, EngineOptions,
    IdleOutcome, Interrupt, Login, MailSession, MailboxStatus, Network, NetworkConfig, RemoteError,
    RemoteErrorKind, RemoteMailbox, RemoteMessage, SecretSlot, Secrets, SecretsError,
    SelectedMailbox, Services, SessionFeatures, Storage, Uid,
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- storage

mod account_semantics;
mod addressbook;
mod directory;
mod files;
mod mark_semantics;
mod memory;
mod pgp;
mod unused;

pub(crate) use addressbook::{FakeAddressBook, MailBook};
pub(crate) use directory::{FakeCertificates, FakeDirectory};
pub(crate) use files::FakeFiles;
pub(crate) use memory::MemoryStorage;
pub(crate) use pgp::ScriptedPgp;
use unused::UnusedService;

/// The storage [`account_semantics`] and [`mark_semantics`] test.
fn empty_storage() -> impl Storage {
    MemoryStorage::default()
}

// ---------------------------------------------------------------- secrets

#[derive(Clone, Default)]
pub(crate) struct MemorySecrets(Arc<Mutex<SecretData>>);

#[derive(Default)]
struct SecretData {
    secrets: HashMap<SecretSlot, String>,
    deletes: usize,
}

impl MemorySecrets {
    /// The account's password as kept.
    pub(crate) fn password(&self, account: AccountId) -> Option<String> {
        locked(&self.0)
            .secrets
            .get(&SecretSlot::Password(account))
            .cloned()
    }

    pub(crate) fn put_password(&self, account: AccountId, password: &str) {
        locked(&self.0)
            .secrets
            .insert(SecretSlot::Password(account), password.to_owned());
    }

    /// How many times a secret was deleted.
    pub(crate) fn deletes(&self) -> usize {
        locked(&self.0).deletes
    }
}

impl Secrets for MemorySecrets {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        Ok(locked(&self.0).secrets.get(&slot).cloned())
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        locked(&self.0).secrets.insert(slot, value.to_owned());
        Ok(())
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        let mut data = locked(&self.0);
        data.deletes += 1;
        data.secrets.remove(&slot);
        Ok(())
    }
}

// -------------------------------------------------------------- discovery

#[derive(Clone, Default)]
pub(crate) struct FakeDiscovery {
    answer: Option<Arc<Result<Vec<ServerSettings>, String>>>,
    card_dav: Option<Vec<String>>,
}

impl FakeDiscovery {
    pub(crate) fn answering(settings: Vec<ServerSettings>) -> Self {
        Self {
            answer: Some(Arc::new(Ok(settings))),
            card_dav: None,
        }
    }

    pub(crate) fn failing(message: &str) -> Self {
        Self {
            answer: Some(Arc::new(Err(message.to_owned()))),
            card_dav: None,
        }
    }

    /// Answers CardDAV discovery with `urls`, in order.
    pub(crate) fn for_card_dav(urls: Vec<String>) -> Self {
        Self {
            answer: None,
            card_dav: Some(urls),
        }
    }
}

impl Discovery for FakeDiscovery {
    fn discover(&self, _address: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        match &self.answer {
            Some(answer) => answer.as_ref().clone().map_err(DiscoveryError::new),
            None => unused::unexpected("Discovery::discover"),
        }
    }

    fn card_dav_urls(
        &self,
        _address: &EmailAddress,
        _mail_host: Option<&str>,
    ) -> Result<Vec<String>, DiscoveryError> {
        match &self.card_dav {
            Some(urls) => Ok(urls.clone()),
            None => unused::unexpected("Discovery::card_dav_urls"),
        }
    }
}

// ---------------------------------------------------------------- network

/// A network layer that reads certificates written as lines of names and
/// shows what the engine hands it. Clones share state.
#[derive(Clone, Default)]
pub(crate) struct FakeNetwork(Arc<Mutex<NetworkData>>);

#[derive(Default)]
struct NetworkData {
    applied: Vec<NetworkConfig>,
    presented: HashMap<String, Vec<CertificateInfo>>,
    inspected: Vec<(ServerProtocol, Endpoint, Option<AccountId>)>,
    entered: Vec<AccountId>,
}

/// The authority [`FakeNetwork::read_authorities`] makes of the line `name`.
pub(crate) fn authority(name: &str) -> Authority {
    let digits: String = name.bytes().map(|byte| format!("{byte:02X}")).collect();
    Authority {
        der: name.as_bytes().to_vec(),
        info: CertificateInfo {
            sha256: format!("{digits:0>64}"),
            subject: format!("CN={name}"),
            issuer: format!("CN={name}"),
            not_before: 1,
            not_after: 2,
            names: Vec::new(),
            public_key_sha256: None,
        },
    }
}

impl FakeNetwork {
    /// The configuration of the latest `apply`.
    pub(crate) fn applied(&self) -> Option<NetworkConfig> {
        locked(&self.0).applied.last().cloned()
    }

    /// How many times the engine applied a configuration.
    pub(crate) fn applications(&self) -> usize {
        locked(&self.0).applied.len()
    }

    /// The chain the server at `host` presents.
    pub(crate) fn present(&self, host: &str, chain: Vec<CertificateInfo>) {
        locked(&self.0).presented.insert(host.to_owned(), chain);
    }

    /// The servers whose certificates were asked for, each with the account
    /// whose scope the asking thread was in.
    pub(crate) fn inspected(&self) -> Vec<(ServerProtocol, Endpoint, Option<AccountId>)> {
        locked(&self.0).inspected.clone()
    }

    /// The accounts whose scope a thread entered, in order.
    pub(crate) fn entered(&self) -> Vec<AccountId> {
        locked(&self.0).entered.clone()
    }
}

impl Network for FakeNetwork {
    fn apply(&self, config: &NetworkConfig) {
        locked(&self.0).applied.push(config.clone());
    }

    fn read_authorities(&self, pem: &str) -> Result<Vec<Authority>, String> {
        pem.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                if line.starts_with("BAD") {
                    Err(format!("{line} is not a certificate"))
                } else {
                    Ok(authority(line))
                }
            })
            .collect()
    }

    fn server_certificates(
        &self,
        protocol: ServerProtocol,
        endpoint: &Endpoint,
    ) -> Result<Vec<CertificateInfo>, RemoteError> {
        let mut data = locked(&self.0);
        let scope = SCOPES.with_borrow(|scopes| scopes.last().copied());
        data.inspected.push((protocol, endpoint.clone(), scope));
        data.presented.get(&endpoint.host).cloned().ok_or_else(|| {
            RemoteError::new(RemoteErrorKind::Unreachable, "no server answers there")
        })
    }

    fn check_bypass(&self, rules: &[String]) -> Result<(), String> {
        match rules.iter().find(|rule| rule.starts_with("BAD")) {
            Some(rule) => Err(format!("{rule} is not a bypass rule")),
            None => Ok(()),
        }
    }

    fn system_proxy(&self) -> SystemProxy {
        SystemProxy::default()
    }

    fn enter(&self, account: AccountId) -> Box<dyn Any> {
        locked(&self.0).entered.push(account);
        SCOPES.with_borrow_mut(|scopes| scopes.push(account));
        Box::new(Entered)
    }
}

thread_local! {
    /// The accounts whose scopes this thread holds, innermost last.
    static SCOPES: RefCell<Vec<AccountId>> = const { RefCell::new(Vec::new()) };
}

/// The account whose scope this thread holds innermost.
fn held_scope() -> Option<AccountId> {
    SCOPES.with_borrow(|scopes| scopes.last().copied())
}

struct Entered;

impl Drop for Entered {
    fn drop(&mut self) {
        SCOPES.with_borrow_mut(|scopes| scopes.pop());
    }
}

// ----------------------------------------------------------------- server

use crate::remote::{
    AppendMessage, Appended, BodyPart, CatenatePart, FlagState, FlagUpdate, FlagsLeft, MessageUrl,
    Namespace, Namespaces, Notified, PartEncoding, QresyncSelect, QresyncState, UrlAccess,
};

/// A scripted IMAP server: tests change its mailboxes between sync rounds
/// and read back what the engine asked of it.
///
/// It keeps real state: uids, mod-sequences, flags and keywords, the uids
/// expunged (for QRESYNC), folders and their subscriptions, quotas. What it
/// offers is a [`SessionFeatures`] the test sets ([`offer`](Self::offer));
/// a call that needs a feature it does not offer fails like a server that
/// lacks it. Every call a live session makes is recorded ([`Call`]).
///
/// Its mailbox names are UTF-8, as on a server that took `UTF8=ACCEPT`.
#[derive(Clone)]
pub(crate) struct FakeServer(Arc<ServerCell>);

struct ServerCell {
    data: Mutex<ServerData>,
    /// Notified when the server logs a call or its mailboxes change: IDLE
    /// and NOTIFY waits and [`FakeServer::wait_for_calls`] listen.
    changed: Condvar,
}

/// A call a session made on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Call {
    List,
    Namespace,
    Status(String),
    Select(String),
    SelectQresync {
        remote: String,
        known: QresyncState,
    },
    FetchNewest(u32),
    FetchFrom(Uid),
    FetchOlder {
        before: Uid,
        count: u32,
    },
    FetchUids(Vec<Uid>),
    FetchFlags {
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    },
    SearchUids(RangeInclusive<Uid>),
    SearchMessageId(String),
    SearchThread(Vec<String>),
    Search(fluxmail_proto::SearchCriteria),
    /// A search whose answer came with the envelopes of the newest `count`
    /// hits (`SEARCHRES`), in one call.
    SearchFetch {
        criteria: fluxmail_proto::SearchCriteria,
        count: u32,
    },
    /// A read of the bytes `offset..offset + length` of one part.
    FetchSectionRange {
        uid: Uid,
        section: String,
        offset: u64,
        length: u64,
    },
    FetchRaw(Uid),
    FetchStructure(Uid),
    FetchStructures(Vec<Uid>),
    FetchSections {
        uid: Uid,
        sections: Vec<String>,
    },
    /// One `store_flags` call: per message the system flags the update sets.
    Store {
        remote: String,
        changes: Vec<(Uid, MessageFlags)>,
    },
    /// The keywords one update of a `store_flags` call adds and removes.
    Keywords {
        remote: String,
        uid: Uid,
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// One `mark_seen` call: the uids it names.
    MarkSeen {
        remote: String,
        uids: RangeInclusive<Uid>,
    },
    Move {
        from: String,
        to: String,
        uids: Vec<Uid>,
    },
    Copy {
        from: String,
        to: String,
        uids: Vec<Uid>,
    },
    Expunge {
        remote: String,
        uids: Vec<Uid>,
    },
    Append {
        remote: String,
        flags: MessageFlags,
        keywords: Vec<String>,
        internal_date: Option<i64>,
        size: usize,
    },
    /// One `append_many` call that sent every message in one command
    /// (MULTIAPPEND): the size of each.
    AppendMany {
        remote: String,
        sizes: Vec<usize>,
    },
    /// A `replace` call (REPLACE): the message of the selected mailbox it
    /// replaces, where the new one goes, and its size.
    Replace {
        uid: Uid,
        remote: String,
        size: usize,
    },
    Create(String),
    Rename {
        from: String,
        to: String,
    },
    Delete(String),
    Subscribe(String),
    Unsubscribe(String),
    Quota(String),
    /// A `set_quota` call on a root.
    SetQuota {
        root: String,
        limits: Vec<fluxmail_proto::QuotaLimit>,
    },
    /// A search of several mailboxes in one call (MULTISEARCH).
    SearchMailboxes(Vec<String>),
    /// A `set_mailbox_color` call on the mailbox.
    SetColor(String),
    Notify {
        selected: Option<String>,
        others: Vec<String>,
    },
    WaitChanges,
    Idle,
    /// The mailbox an `idle` call waited on.
    IdleIn(String),
    /// An `append_catenated` call: the sizes of the texts the client sent
    /// and the `(mailbox, uid, section)` of the sections it asked the server
    /// to take from messages it holds.
    AppendCatenated {
        remote: String,
        texts: Vec<usize>,
        urls: Vec<(String, Uid, String)>,
    },
    /// An `authorize_urls` call: the `(mailbox, uid)` of each URL asked for.
    AuthorizeUrls(Vec<(String, Uid)>),
    Logout,
}

struct ServerData {
    password: String,
    /// The OAuth 2.0 access token the server accepts, when it takes one.
    bearer: Option<String>,
    /// The certificates (DER, concatenated) a client certificate login
    /// must present.
    client_certificate: Option<Vec<u8>>,
    mailboxes: Vec<FakeMailbox>,
    /// What the server offers.
    features: SessionFeatures,
    quotas: Vec<fluxmail_proto::QuotaRoot>,
    unreachable: bool,
    /// What a refused connection asks the client to wait, while unreachable.
    retry_after: Option<Duration>,
    break_after_list: bool,
    /// Mailboxes whose `SELECT` fails, and how.
    refusing: Vec<(String, RemoteErrorKind)>,
    /// Messages to deliver right after the next `SELECT` of a mailbox, as
    /// ones arriving between a session's `SELECT` and its `FETCH`: the
    /// mailbox, the subject and the flags.
    arrivals_after_select: Vec<(String, String, MessageFlags)>,
    /// One-shot stale `(exists, uid_next)` returned by the next `SELECT` of a
    /// mailbox, simulating a server whose `SELECT` snapshot lags `STATUS`.
    stale_selects: Vec<(String, u32, Option<Uid>)>,
    /// One-shot stale [`MailboxStatus`] returned by the next `STATUS` of a
    /// mailbox, simulating a server whose `STATUS` snapshot lags behind real
    /// mailbox changes.
    stale_statuses: Vec<(String, MailboxStatus)>,
    /// Mailboxes whose next `UID FETCH from:*` answers empty even when newer
    /// messages exist.
    empty_fetch_from: Vec<String>,
    /// `LSUB` is refused: listings do not tell what is subscribed.
    lsub_refused: bool,
    /// The next command that adds a message or a mailbox, or renames one, is
    /// carried out, and the connection is lost before its answer arrives.
    lose_reply: bool,
    /// How many more messages `COPY` and `MOVE` take before they are refused
    /// for want of space; `None` for any number.
    room: Option<usize>,
    /// The account may not delete messages: copying them still works.
    keep_messages: bool,
    /// The calls answered with a temporary failure (`NO [SERVERBUG]`), not
    /// carried out.
    put_off: Option<fn(&Call) -> bool>,
    /// The calls that are refused for good.
    refuse: Option<fn(&Call) -> bool>,
    /// The calls that fail, and how.
    fail: Option<fn(&Call) -> Option<RemoteErrorKind>>,
    /// The calls the server hangs up on; it takes new connections.
    drop_on: Option<PickCall>,
    /// How every login fails, whatever its credentials.
    login_failure: Option<RemoteErrorKind>,
    /// Sessions that began in an earlier epoch are lost: their calls fail as
    /// unreachable, new connections work.
    epoch: u64,
    connects: usize,
    /// The account scope each connecting thread held, in order.
    connect_scopes: Vec<Option<AccountId>>,
    /// The most connections the server takes; the next ones are refused
    /// like a server at its limit (`[LIMIT]`).
    connect_limit: Option<usize>,
    interrupts: usize,
    /// The largest message `APPEND` takes, in bytes.
    append_limit: Option<usize>,
    /// `GENURLAUTH` is refused, as for a user who may not authorize URLs.
    urlauth_refused: bool,
    /// The server takes no new keywords, as a mailbox without `\*`
    /// PERMANENTFLAGS: added keywords are dropped.
    refuse_keywords: bool,
    /// The changes of flags that `STORE` fails, and how.
    refuse_store: Option<fn(&FlagUpdate) -> Option<RemoteErrorKind>>,
    calls: Vec<Call>,
    hold_connect: Option<mpsc::Receiver<()>>,
    hold_list: Option<mpsc::Receiver<()>>,
    hold_move: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    hold_store: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    hold_append: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    hold_fetch: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    logouts: mpsc::Sender<()>,
    logged_out: Arc<Mutex<mpsc::Receiver<()>>>,
}

/// Picks calls, by what came before them if need be.
type PickCall = Box<dyn FnMut(&Call) -> bool + Send>;

struct FakeMailbox {
    remote: String,
    /// See [`FakeServer::hold_once`].
    holds_once: bool,
    /// The uids every `FETCH` of envelopes or flags leaves out, as when the
    /// client cannot read the server's answer for them.
    withheld: Vec<Uid>,
    /// Messages the server leaves out of everything it says for a while (see
    /// [`FakeServer::hide`]).
    hidden: Vec<FakeMessage>,
    /// The messages whose structure the server cannot describe.
    unreadable: Vec<Uid>,
    role: Option<MailboxRole>,
    selectable: bool,
    subscribed: bool,
    uid_validity: u32,
    next_uid: Uid,
    messages: Vec<FakeMessage>,
    /// HIGHESTMODSEQ: moves with every new message and flag change. (An
    /// expunge leaves it alone, as RFC 7162 lets a server, unless the
    /// server offers QRESYNC, which needs one of its own.)
    mod_seq: u64,
    /// The uids expunged and the mod-sequence of the expunge, which
    /// `VANISHED (EARLIER)` reports.
    expunged: Vec<(Uid, u64)>,
    /// Counts what an IDLE or NOTIFY session is told of: arrivals,
    /// expunges, flag changes.
    activity: u64,
    /// Lies in another user's namespace or is shared (RFC 2342).
    shared: bool,
    /// What the account may do in it, when the server tells (RFC 4314).
    rights: Option<fluxmail_proto::MailboxRights>,
    /// The annotation (METADATA) that colors it.
    color: Option<fluxmail_proto::MailboxColor>,
    /// The quota roots this mailbox lies under, besides the ones every
    /// mailbox reports ([`ServerData::quotas`]).
    quotas: Vec<fluxmail_proto::QuotaRoot>,
}

/// `quotas` under the roots they name, in order.
fn by_root(quotas: Vec<fluxmail_proto::Quota>) -> Vec<fluxmail_proto::QuotaRoot> {
    let mut roots: Vec<fluxmail_proto::QuotaRoot> = Vec::new();
    for quota in quotas {
        match roots.iter_mut().find(|root| root.root == quota.root) {
            Some(root) => root.quotas.push(quota),
            None => roots.push(fluxmail_proto::QuotaRoot {
                root: quota.root.clone(),
                quotas: vec![quota],
                others: Vec::new(),
            }),
        }
    }
    roots
}

#[derive(Clone)]
struct FakeMessage {
    uid: Uid,
    flags: MessageFlags,
    /// The flags besides the five system ones.
    keywords: Vec<String>,
    /// Marked `\Deleted`, waiting for an expunge.
    deleted: bool,
    raw: Vec<u8>,
    /// The mod-sequence of its last change.
    mod_seq: u64,
    internal_date: i64,
    structure: BodyPart,
    /// The decoded content of the parts by section number.
    sections: Vec<(String, Vec<u8>)>,
    /// The text of a base64 section that is not the usual one of its content.
    odd_text: Option<(String, Vec<u8>)>,
    gmail_thread: u64,
    gmail_labels: Vec<String>,
    /// The server's own preview of the body (PREVIEW), when it made one.
    preview: Option<String>,
    /// The object id (RFC 8474) a server with OBJECTID gives it.
    email_id: Option<String>,
    thread_id: Option<String>,
}

/// The length of the header block of `raw`, its blank line included.
fn header_end(raw: &[u8]) -> usize {
    raw.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or(raw.len(), |at| at + 4)
}

impl FakeMessage {
    /// The base64 text the server holds `section` as, `content` decoded.
    fn base64_text(&self, section: &str, content: &[u8]) -> Vec<u8> {
        match &self.odd_text {
            Some((odd, text)) if odd == section => text.clone(),
            _ => wrapped_base64(content).into_bytes(),
        }
    }

    /// A message whose only part is its body as plain text.
    fn new(
        uid: Uid,
        raw: Vec<u8>,
        flags: MessageFlags,
        keywords: Vec<String>,
        mod_seq: u64,
        internal_date: Option<i64>,
    ) -> Self {
        let body = raw[header_end(&raw)..].to_vec();
        let structure = BodyPart {
            section: "1".to_owned(),
            mime_type: "text/plain".to_owned(),
            params: vec![("charset".to_owned(), "utf-8".to_owned())],
            disposition: None,
            content_id: None,
            encoding: PartEncoding::SevenBit,
            size: u32::try_from(body.len()).unwrap(),
            parts: Vec::new(),
        };
        Self {
            uid,
            flags,
            keywords,
            deleted: false,
            raw,
            mod_seq,
            internal_date: internal_date.unwrap_or(1_700_000_000 + i64::from(uid)),
            structure,
            sections: vec![("1".to_owned(), body)],
            odd_text: None,
            gmail_thread: u64::from(uid),
            gmail_labels: Vec::new(),
            preview: None,
            email_id: None,
            thread_id: None,
        }
    }
}

impl FakeMailbox {
    fn new(remote: &str, role: Option<MailboxRole>) -> Self {
        Self {
            remote: remote.to_owned(),
            holds_once: false,
            withheld: Vec::new(),
            hidden: Vec::new(),
            unreadable: Vec::new(),
            role,
            selectable: true,
            subscribed: true,
            uid_validity: 1,
            next_uid: 1,
            messages: Vec::new(),
            mod_seq: 1,
            expunged: Vec::new(),
            activity: 0,
            shared: false,
            rights: None,
            color: None,
            quotas: Vec::new(),
        }
    }

    /// The messages a `FETCH` answers for.
    fn fetchable(&self) -> impl Iterator<Item = &FakeMessage> {
        self.messages
            .iter()
            .filter(|message| !self.withheld.contains(&message.uid))
    }

    /// The status the server reports; its SIZE is the bytes of the messages
    /// it holds.
    fn status(&self, features: SessionFeatures) -> MailboxStatus {
        MailboxStatus {
            uid_validity: self.uid_validity,
            uid_next: Some(self.next_uid),
            exists: u32::try_from(self.messages.len()).unwrap(),
            unseen: u32::try_from(
                self.messages
                    .iter()
                    .filter(|message| !message.flags.seen)
                    .count(),
            )
            .unwrap(),
            highest_mod_seq: features.condstore.then_some(self.mod_seq),
            size: features.status_size.then(|| {
                self.messages
                    .iter()
                    .map(|message| u64::try_from(message.raw.len()).unwrap())
                    .sum()
            }),
        }
    }

    /// Stores a message under the next uid and returns it.
    fn add(
        &mut self,
        raw: Vec<u8>,
        flags: MessageFlags,
        keywords: Vec<String>,
        internal_date: Option<i64>,
    ) -> Uid {
        let uid = self.next_uid;
        self.next_uid += 1;
        self.mod_seq += 1;
        self.activity += 1;
        self.messages.push(FakeMessage::new(
            uid,
            raw,
            flags,
            keywords,
            self.mod_seq,
            internal_date,
        ));
        uid
    }

    /// Appends a message with the given subject and returns its uid.
    fn deliver(&mut self, subject: &str, flags: MessageFlags) -> Uid {
        let uid = self.next_uid;
        let raw = format!(
            "Date: Mon, 01 Dec 2025 10:{:02}:00 +0000\r\n\
             From: Sender {uid} <sender{uid}@example.org>\r\n\
             To: Ada <ada@example.com>\r\n\
             Subject: {subject}\r\n\
             \r\n\
             Body of {subject}\r\n",
            uid % 60
        );
        self.add(raw.into_bytes(), flags, Vec::new(), None)
    }

    /// Stores a copy of `message` under the next uid and returns it.
    fn adopt(&mut self, message: &FakeMessage) -> Uid {
        if self.holds_once
            && let Some(held) = self.messages.iter().find(|held| held.raw == message.raw)
        {
            return held.uid;
        }
        let uid = self.next_uid;
        self.next_uid += 1;
        self.mod_seq += 1;
        self.activity += 1;
        self.messages.push(FakeMessage {
            uid,
            mod_seq: self.mod_seq,
            deleted: false,
            ..message.clone()
        });
        uid
    }

    /// Removes the messages with these uids. With QRESYNC the expunge gets
    /// a mod-sequence of its own (RFC 7162 section 3.2.9).
    fn remove(&mut self, uids: &[Uid], qresync: bool) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.messages)
            .into_iter()
            .partition(|message| uids.contains(&message.uid));
        self.messages = kept;
        if gone.is_empty() {
            return;
        }
        if qresync {
            self.mod_seq += 1;
        }
        self.activity += 1;
        let at = self.mod_seq;
        self.expunged
            .extend(gone.iter().map(|message| (message.uid, at)));
    }

    fn uids_marked_deleted(&self) -> Vec<Uid> {
        self.messages
            .iter()
            .filter(|message| message.deleted)
            .map(|message| message.uid)
            .collect()
    }
}

impl FakeServer {
    pub(crate) fn new(password: &str) -> Self {
        let (logouts, logged_out) = mpsc::channel();
        Self(Arc::new(ServerCell {
            data: Mutex::new(ServerData {
                password: password.to_owned(),
                bearer: None,
                client_certificate: None,
                mailboxes: Vec::new(),
                features: SessionFeatures::default(),
                quotas: Vec::new(),
                unreachable: false,
                retry_after: None,
                break_after_list: false,
                refusing: Vec::new(),
                arrivals_after_select: Vec::new(),
                stale_selects: Vec::new(),
                stale_statuses: Vec::new(),
                empty_fetch_from: Vec::new(),
                lsub_refused: false,
                lose_reply: false,
                room: None,
                keep_messages: false,
                put_off: None,
                refuse: None,
                fail: None,
                drop_on: None,
                login_failure: None,
                epoch: 0,
                connects: 0,
                connect_scopes: Vec::new(),
                connect_limit: None,
                interrupts: 0,
                append_limit: None,
                urlauth_refused: false,
                refuse_keywords: false,
                refuse_store: None,
                calls: Vec::new(),
                hold_connect: None,
                hold_list: None,
                hold_move: None,
                hold_store: None,
                hold_append: None,
                hold_fetch: None,
                logouts,
                logged_out: Arc::new(Mutex::new(logged_out)),
            }),
            changed: Condvar::new(),
        }))
    }

    fn data(&self) -> MutexGuard<'_, ServerData> {
        locked(&self.0.data)
    }

    /// Changes the server's data and wakes whoever waits on it.
    fn update<T>(&self, change: impl FnOnce(&mut ServerData) -> T) -> T {
        let result = change(&mut self.data());
        self.0.changed.notify_all();
        result
    }

    /// Runs `f` on a mailbox with what the server offers.
    fn with_mailbox<T>(
        &self,
        remote: &str,
        f: impl FnOnce(&mut FakeMailbox, SessionFeatures) -> T,
    ) -> T {
        self.update(|data| {
            let features = data.features;
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .unwrap_or_else(|| panic!("the fake server has no mailbox {remote}"));
            f(mailbox, features)
        })
    }

    pub(crate) fn connector(&self) -> FakeConnector {
        FakeConnector(self.clone())
    }

    /// Changes what the server offers.
    pub(crate) fn offer(&self, change: impl FnOnce(&mut SessionFeatures)) {
        self.update(|data| change(&mut data.features));
    }

    /// The server offers CONDSTORE: mailboxes report their mod-sequence and
    /// flags can be fetched `CHANGEDSINCE` it.
    pub(crate) fn set_condstore(&self, condstore: bool) {
        self.offer(|features| features.condstore = condstore);
    }

    /// `APPEND` refuses a message of more than `limit` bytes (`TOOBIG`).
    pub(crate) fn set_append_limit(&self, limit: Option<usize>) {
        self.update(|data| data.append_limit = limit);
    }

    /// The server refuses to authorize URLs (`GENURLAUTH`).
    pub(crate) fn set_urlauth_refused(&self, refused: bool) {
        self.update(|data| data.urlauth_refused = refused);
    }

    /// The server takes no new keywords, as a mailbox without `\*`
    /// PERMANENTFLAGS.
    pub(crate) fn set_refuse_keywords(&self, refused: bool) {
        self.update(|data| data.refuse_keywords = refused);
    }

    /// `STORE` fails the changes that `which` has an error for, and makes
    /// the others.
    pub(crate) fn refuse_store(&self, which: Option<fn(&FlagUpdate) -> Option<RemoteErrorKind>>) {
        self.update(|data| data.refuse_store = which);
    }

    /// The server refuses `LSUB` from here on, and still takes `SUBSCRIBE`
    /// and `UNSUBSCRIBE`.
    pub(crate) fn refuse_lsub(&self) {
        self.update(|data| data.lsub_refused = true);
    }

    /// The server answers LIST with each mailbox's status (LIST-STATUS).
    pub(crate) fn set_list_status(&self, list_status: bool) {
        self.offer(|features| features.list_status = list_status);
    }

    /// The server offers IDLE.
    pub(crate) fn set_idle(&self, idle: bool) {
        self.offer(|features| features.idle = idle);
    }

    /// The server accepts a login with this client certificate (DER,
    /// concatenated).
    pub(crate) fn accept_certificate(&self, certificates: &[u8]) {
        self.update(|data| data.client_certificate = Some(certificates.to_vec()));
    }

    /// The server accepts this OAuth 2.0 access token.
    pub(crate) fn set_bearer(&self, token: &str) {
        self.update(|data| data.bearer = Some(token.to_owned()));
    }

    /// The quotas the server reports for every mailbox.
    pub(crate) fn set_quotas(&self, quotas: Vec<fluxmail_proto::Quota>) {
        self.update(|data| data.quotas = by_root(quotas));
    }

    /// The quotas of roots only `remote` lies under, besides the ones every
    /// mailbox reports.
    pub(crate) fn set_mailbox_quotas(&self, remote: &str, quotas: Vec<fluxmail_proto::Quota>) {
        self.update(|data| {
            if let Some(mailbox) = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
            {
                mailbox.quotas = by_root(quotas);
            }
        });
    }

    pub(crate) fn add_mailbox(&self, remote: &str, role: Option<MailboxRole>) {
        self.update(|data| data.mailboxes.push(FakeMailbox::new(remote, role)));
    }

    /// Like Gmail's All Mail, the mailbox never holds a message twice: one
    /// moved or copied into it that is there already stays under its uid,
    /// which is the one COPYUID tells.
    pub(crate) fn hold_once(&self, remote: &str) {
        self.with_mailbox(remote, |mailbox, _| mailbox.holds_once = true);
    }

    /// A folder that only holds others (`\Noselect`).
    pub(crate) fn add_container(&self, remote: &str) {
        self.add_mailbox(remote, None);
        self.with_mailbox(remote, |mailbox, _| mailbox.selectable = false);
    }

    pub(crate) fn remove_mailbox(&self, remote: &str) {
        self.update(|data| data.mailboxes.retain(|mailbox| mailbox.remote != remote));
    }

    /// The server names of its mailboxes, in order.
    pub(crate) fn mailbox_names(&self) -> Vec<String> {
        self.data()
            .mailboxes
            .iter()
            .map(|mailbox| mailbox.remote.clone())
            .collect()
    }

    /// Whether the account subscribes to the mailbox; `None` when the
    /// server has no such mailbox.
    pub(crate) fn is_subscribed(&self, remote: &str) -> Option<bool> {
        self.data()
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.remote == remote)
            .map(|mailbox| mailbox.subscribed)
    }

    /// Delivers a message with the given subject and returns its uid.
    pub(crate) fn deliver(&self, remote: &str, subject: &str, flags: MessageFlags) -> Uid {
        self.with_mailbox(remote, |mailbox, _| mailbox.deliver(subject, flags))
    }

    /// Delivers the message `raw` as it is and returns its uid.
    pub(crate) fn deliver_raw(&self, remote: &str, raw: &[u8], flags: MessageFlags) -> Uid {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.add(raw.to_vec(), flags, Vec::new(), None)
        })
    }

    /// Delivers the message `raw` with `keywords` set, as another client
    /// or a server-side filter would, and returns its uid.
    pub(crate) fn deliver_keyworded(
        &self,
        remote: &str,
        raw: &[u8],
        flags: MessageFlags,
        keywords: &[&str],
    ) -> Uid {
        let keywords = keywords
            .iter()
            .map(|keyword| (*keyword).to_owned())
            .collect();
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.add(raw.to_vec(), flags, keywords, None)
        })
    }

    /// Delivers a message right after the next selection of the mailbox:
    /// the selection does not report it, and a fetch after it finds it.
    pub(crate) fn deliver_after_next_select(
        &self,
        remote: &str,
        subject: &str,
        flags: MessageFlags,
    ) {
        self.update(|data| {
            data.arrivals_after_select
                .push((remote.to_owned(), subject.to_owned(), flags));
        });
    }

    /// Makes the next `SELECT` of `remote` report a stale `exists` and
    /// `uid_next` while `STATUS` keeps reporting the current mailbox state.
    pub(crate) fn lag_next_select(&self, remote: &str, exists: u32, uid_next: Option<Uid>) {
        self.update(|data| {
            data.stale_selects
                .push((remote.to_owned(), exists, uid_next));
        });
    }

    /// Makes the next `STATUS` of `remote` return `status` instead of the
    /// current mailbox state.
    pub(crate) fn lag_next_status(&self, remote: &str, status: MailboxStatus) {
        self.update(|data| {
            data.stale_statuses.push((remote.to_owned(), status));
        });
    }

    /// Makes the next `UID FETCH from:*` on `remote` return no messages.
    pub(crate) fn hide_next_fetch_from(&self, remote: &str) {
        self.update(|data| {
            data.empty_fetch_from.push(remote.to_owned());
        });
    }

    /// Has every `FETCH` of envelopes or flags leave the message out, though
    /// the mailbox counts it.
    pub(crate) fn withhold(&self, remote: &str, uid: Uid) {
        self.with_mailbox(remote, |mailbox, _| mailbox.withheld.push(uid));
    }

    /// Answers for every message of the mailbox again, those
    /// [`withhold`](Self::withhold) named included.
    pub(crate) fn answer_for_all(&self, remote: &str) {
        self.with_mailbox(remote, |mailbox, _| mailbox.withheld.clear());
    }

    /// Leaves the messages out of the count, `SEARCH` and `FETCH`, as QQ Mail
    /// does for a while, until [`show_hidden`](Self::show_hidden).
    pub(crate) fn hide(&self, remote: &str, uids: &[Uid]) {
        self.with_mailbox(remote, |mailbox, _| {
            let (hidden, shown) = std::mem::take(&mut mailbox.messages)
                .into_iter()
                .partition::<Vec<_>, _>(|message| uids.contains(&message.uid));
            mailbox.hidden.extend(hidden);
            mailbox.messages = shown;
            mailbox.activity += 1;
        });
    }

    /// Lists the hidden messages again, under their old uids.
    pub(crate) fn show_hidden(&self, remote: &str) {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.messages.append(&mut mailbox.hidden);
            mailbox.messages.sort_by_key(|message| message.uid);
            mailbox.activity += 1;
        });
    }

    /// Answers no structure for the message, as for a `BODYSTRUCTURE` that
    /// cannot be read.
    pub(crate) fn garble_structure(&self, remote: &str, uid: Uid) {
        self.with_mailbox(remote, |mailbox, _| mailbox.unreadable.push(uid));
    }

    /// `COPY` and `MOVE` take this many more messages, and refuse the rest
    /// of a command that names more (RFC 6851 lets a `MOVE` stop halfway; a
    /// `COPY` stands for the several commands a long list of uids needs).
    pub(crate) fn set_room(&self, room: Option<usize>) {
        self.update(|data| data.room = room);
    }

    /// Refuses to delete messages, as without the `t` and `e` rights
    /// (RFC 4314). A move without the MOVE extension fails after its `COPY`.
    pub(crate) fn keep_messages(&self) {
        self.update(|data| data.keep_messages = true);
    }

    /// The next `APPEND`, `COPY`, `MOVE`, `CREATE`, `RENAME` or search for a
    /// `Message-ID` is carried out, but the connection is lost before its
    /// answer arrives; new connections work.
    /// Without the MOVE extension a move is lost after its `COPY`, before
    /// the originals are expunged.
    pub(crate) fn lose_next_reply(&self) {
        self.update(|data| data.lose_reply = true);
    }

    /// Answers the calls `which` picks with a temporary failure from now on;
    /// `None` carries them out again.
    pub(crate) fn put_off(&self, which: Option<fn(&Call) -> bool>) {
        self.update(|data| data.put_off = which);
    }

    /// Refuses the calls `which` picks from now on.
    pub(crate) fn refuse(&self, which: fn(&Call) -> bool) {
        self.update(|data| data.refuse = Some(which));
    }

    /// Loses every session open at a call `which` picks, from now on.
    pub(crate) fn drop_on(&self, which: impl FnMut(&Call) -> bool + Send + 'static) {
        self.update(|data| data.drop_on = Some(Box::new(which)));
    }

    /// Fails the calls `which` has an error for from now on.
    pub(crate) fn fail(&self, which: Option<fn(&Call) -> Option<RemoteErrorKind>>) {
        self.update(|data| data.fail = which);
    }

    /// Fails every login this way from now on; `None` takes them again.
    pub(crate) fn fail_logins(&self, kind: Option<RemoteErrorKind>) {
        self.update(|data| data.login_failure = kind);
    }

    /// Holds the base64 `section` as `text`, whatever its content is.
    pub(crate) fn set_base64_text(&self, remote: &str, uid: Uid, section: &str, text: Vec<u8>) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.odd_text = Some((section.to_owned(), text.clone()));
            }
        });
    }

    /// Replaces the MIME structure of a message, and the decoded content
    /// of its parts by section number.
    pub(crate) fn set_structure(
        &self,
        remote: &str,
        uid: Uid,
        structure: BodyPart,
        sections: Vec<(String, Vec<u8>)>,
    ) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.structure = structure.clone();
                message.sections = sections.clone();
            }
        });
    }

    /// Sets Gmail's thread id and labels of a message.
    pub(crate) fn set_gmail(&self, remote: &str, uid: Uid, thread: u64, labels: &[&str]) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.gmail_thread = thread;
                message.gmail_labels = labels.iter().map(|label| (*label).to_owned()).collect();
            }
        });
    }

    /// Sets the preview the server reports for a message.
    pub(crate) fn set_preview(&self, remote: &str, uid: Uid, preview: &str) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.preview = Some(preview.to_owned());
            }
        });
    }

    /// Sets the object ids (RFC 8474) of a message, which a server with
    /// OBJECTID reports.
    pub(crate) fn set_object_ids(
        &self,
        remote: &str,
        uid: Uid,
        email_id: &str,
        thread_id: Option<&str>,
    ) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.email_id = Some(email_id.to_owned());
                message.thread_id = thread_id.map(str::to_owned);
            }
        });
    }

    /// Makes the mailbox another user's or a shared one, with the rights
    /// the account has in it (`None`: the server does not say).
    pub(crate) fn set_access(
        &self,
        remote: &str,
        shared: bool,
        rights: Option<fluxmail_proto::MailboxRights>,
    ) {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.shared = shared;
            mailbox.rights = rights;
        });
    }

    /// Marks a message `\Deleted`, as a client does before an `EXPUNGE`.
    pub(crate) fn mark_deleted(&self, remote: &str, uid: Uid) {
        self.with_mailbox(remote, |mailbox, _| {
            for message in mailbox.messages.iter_mut().filter(|m| m.uid == uid) {
                message.deleted = true;
            }
        });
    }

    pub(crate) fn expunge(&self, remote: &str, uid: Uid) {
        self.with_mailbox(remote, |mailbox, features| {
            mailbox.remove(&[uid], features.qresync);
        });
    }

    pub(crate) fn set_flags(&self, remote: &str, uid: Uid, flags: MessageFlags) {
        self.with_mailbox(remote, |mailbox, _| {
            let mut moved = false;
            for message in mailbox
                .messages
                .iter_mut()
                .filter(|message| message.uid == uid && message.flags != flags)
            {
                message.flags = flags;
                mailbox.mod_seq += 1;
                message.mod_seq = mailbox.mod_seq;
                moved = true;
            }
            if moved {
                mailbox.activity += 1;
            }
        });
    }

    pub(crate) fn flags_of(&self, remote: &str, uid: Uid) -> Option<MessageFlags> {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.flags)
        })
    }

    /// The keywords of a message; `None` when the mailbox has no such
    /// message.
    pub(crate) fn keywords_of(&self, remote: &str, uid: Uid) -> Option<Vec<String>> {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.keywords.clone())
        })
    }

    /// The raw source of a message; `None` when the mailbox has no such
    /// message.
    pub(crate) fn raw_of(&self, remote: &str, uid: Uid) -> Option<Vec<u8>> {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.raw.clone())
        })
    }

    /// The uids of the messages in a mailbox, ascending.
    pub(crate) fn uids_of(&self, remote: &str) -> Vec<Uid> {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.messages.iter().map(|message| message.uid).collect()
        })
    }

    /// Renumbers the mailbox: new UIDVALIDITY, no messages, uids from 1.
    pub(crate) fn renumber(&self, remote: &str, uid_validity: u32) {
        self.with_mailbox(remote, |mailbox, _| {
            mailbox.uid_validity = uid_validity;
            mailbox.next_uid = 1;
            mailbox.messages.clear();
            mailbox.expunged.clear();
            mailbox.activity += 1;
        });
    }

    pub(crate) fn set_password(&self, password: &str) {
        self.update(|data| data.password = password.to_owned());
    }

    /// Every connection and call fails as unreachable while set.
    pub(crate) fn set_unreachable(&self, unreachable: bool) {
        self.update(|data| data.unreachable = unreachable);
    }

    /// Connections that fail as unreachable ask the client to wait this
    /// long before trying again, like a throttled server.
    pub(crate) fn set_retry_after(&self, wait: Option<Duration>) {
        self.update(|data| data.retry_after = wait);
    }

    /// Loses every session open now, as when the server or the network
    /// drops idle connections: their calls fail as unreachable, new
    /// connections work.
    pub(crate) fn sever(&self) {
        self.update(|data| data.epoch += 1);
    }

    /// The next mailbox listing succeeds, then every call fails as
    /// unreachable.
    pub(crate) fn break_after_listing(&self) {
        self.update(|data| data.break_after_list = true);
    }

    /// Selecting the mailbox fails with an error of this kind.
    pub(crate) fn refuse_select(&self, remote: &str, kind: RemoteErrorKind) {
        self.update(|data| data.refusing.push((remote.to_owned(), kind)));
    }

    /// Every mailbox can be selected again.
    pub(crate) fn accept_selects(&self) {
        self.update(|data| data.refusing.clear());
    }

    pub(crate) fn connects(&self) -> usize {
        self.data().connects
    }

    pub(crate) fn connect_scopes(&self) -> Vec<Option<AccountId>> {
        self.data().connect_scopes.clone()
    }

    /// The color the server keeps for a mailbox (METADATA).
    pub(crate) fn color_of(&self, remote: &str) -> Option<fluxmail_proto::MailboxColor> {
        self.data()
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.remote == remote)
            .and_then(|mailbox| mailbox.color.clone())
    }

    /// Has the server refuse every connection past the first `limit`.
    pub(crate) fn set_connect_limit(&self, limit: usize) {
        self.update(|data| data.connect_limit = Some(limit));
    }

    pub(crate) fn lift_connect_limit(&self) {
        self.update(|data| data.connect_limit = None);
    }

    /// Colors a mailbox on the server, as another client would (METADATA).
    pub(crate) fn set_color(&self, remote: &str, color: Option<fluxmail_proto::MailboxColor>) {
        self.with_mailbox(remote, |mailbox, _| mailbox.color = color);
    }

    /// How many sessions were interrupted from outside.
    pub(crate) fn interrupts(&self) -> usize {
        self.data().interrupts
    }

    /// The calls sessions made since the start or the last
    /// [`clear_calls`](Self::clear_calls), in order.
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.data().calls.clone()
    }

    pub(crate) fn clear_calls(&self) {
        self.update(|data| data.calls.clear());
    }

    pub(crate) fn raw_fetches(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| matches!(call, Call::FetchRaw(_)))
            .count()
    }

    /// The mailboxes selected, in order.
    pub(crate) fn selected(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Select(remote) | Call::SelectQresync { remote, .. } => Some(remote),
                _ => None,
            })
            .collect()
    }

    /// The flags the engine stored on the server, in order.
    pub(crate) fn pushed(&self) -> Vec<(String, Uid, MessageFlags)> {
        self.calls()
            .into_iter()
            .flat_map(|call| match call {
                Call::Store { remote, changes } => changes
                    .into_iter()
                    .map(|(uid, flags)| (remote.clone(), uid, flags))
                    .collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    /// Blocks the next connection until the returned handle is used or
    /// dropped.
    pub(crate) fn hold_next_connect(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_connect = Some(held));
        release
    }

    /// Blocks the next mailbox listing until the returned handle is used or
    /// dropped.
    pub(crate) fn hold_next_list(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_list = Some(held));
        release
    }

    /// Signals when the next MOVE reaches the session, then waits for release.
    pub(crate) fn hold_next_move(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (reached, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_move = Some((reached, held)));
        (release, ready)
    }

    /// Signals when the next STORE reaches the session, then waits for
    /// release before the server carries it out.
    pub(crate) fn hold_next_store(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (reached, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_store = Some((reached, held)));
        (release, ready)
    }

    /// Signals when the next APPEND reaches the session, then waits for
    /// release before the server stores the message.
    pub(crate) fn hold_next_append(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (reached, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_append = Some((reached, held)));
        (release, ready)
    }

    /// Signal when the next source, structure or section fetch starts and
    /// wait for release before the server answers.
    pub(crate) fn hold_next_fetch(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (reached, ready) = mpsc::channel();
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_fetch = Some((reached, held)));
        (release, ready)
    }

    fn wait_to_fetch(&self) {
        let held = self.data().hold_fetch.take();
        if let Some((reached, held)) = held {
            reached.send(()).ok();
            held.recv().ok();
        }
    }

    /// Waits until a session logs out.
    pub(crate) fn wait_for_logout(&self) {
        let logged_out = Arc::clone(&self.data().logged_out);
        locked(&logged_out)
            .recv_timeout(Duration::from_secs(30))
            .expect("no session logged out");
    }

    /// Waits until the calls made so far satisfy `done`; fails the test
    /// after 30 seconds. `what` says what was waited for.
    pub(crate) fn wait_for_calls(&self, what: &str, done: impl Fn(&[Call]) -> bool) {
        let data = self.data();
        let (data, _timeout) = self
            .0
            .changed
            .wait_timeout_while(data, Duration::from_secs(30), |data| !done(&data.calls))
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            done(&data.calls),
            "timed out waiting for {what}; the calls were {:?}",
            data.calls
        );
    }

    /// Waits until `count` connections were attempted, failed or not; fails
    /// the test after 30 seconds.
    pub(crate) fn wait_for_connects(&self, count: usize) {
        let data = self.data();
        let (data, _timeout) = self
            .0
            .changed
            .wait_timeout_while(data, Duration::from_secs(30), |data| data.connects < count)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            data.connects >= count,
            "timed out waiting for {count} connections; {} were made",
            data.connects
        );
    }
}

#[derive(Clone)]
pub(crate) struct FakeConnector(FakeServer);

impl Connector for FakeConnector {
    fn connect(
        &self,
        _server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        let held = self.0.data().hold_connect.take();
        if let Some(held) = held {
            held.recv().ok();
        }
        let scope = held_scope();
        let epoch = self.0.update(|data| {
            data.connects += 1;
            data.connect_scopes.push(scope);
            if data
                .connect_limit
                .is_some_and(|limit| data.connects > limit)
            {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unreachable,
                    "NO [LIMIT] too many simultaneous connections",
                ));
            }
            if data.unreachable {
                return Err(match data.retry_after {
                    Some(wait) => unreachable().with_retry_after(wait),
                    None => unreachable(),
                });
            }
            if let Some(kind) = data.login_failure {
                return Err(RemoteError::new(kind, "NO the login is refused"));
            }
            let accepted = match login.credential {
                Credential::Password(password) => data.password == password,
                Credential::Bearer(token) | Credential::OAuth { token, .. } => {
                    data.bearer.as_deref() == Some(token)
                }
                Credential::ClientCertificate(certificate) => {
                    data.client_certificate.as_deref() == Some(certificate.certificates)
                }
            };
            if !accepted {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "invalid credentials",
                ));
            }
            Ok(data.epoch)
        })?;
        Ok(Box::new(FakeSession {
            server: self.0.clone(),
            selected: None,
            uid_validity: 0,
            epoch,
            link: Arc::new(Link::default()),
            watch: None,
        }))
    }
}

fn unreachable() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "connection reset")
}

fn protocol(message: String) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

fn not_permitted() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Denied, "NO [NOPERM] not allowed")
}

/// What the owner of a session and whoever interrupts it share.
#[derive(Default)]
struct Link {
    interrupted: AtomicBool,
}

struct FakeInterrupt {
    server: FakeServer,
    link: Arc<Link>,
}

impl Interrupt for FakeInterrupt {
    fn interrupt(&self) {
        self.link.interrupted.store(true, Ordering::Release);
        self.server.update(|data| data.interrupts += 1);
    }
}

struct FakeSession {
    server: FakeServer,
    selected: Option<String>,
    /// The UIDVALIDITY the last selection reported.
    uid_validity: u32,
    /// The server's epoch when the session began.
    epoch: u64,
    link: Arc<Link>,
    /// What a NOTIFY watches, as it was at the last report; `None` before
    /// [`notify`](MailSession::notify).
    watch: Option<Watch>,
}

/// What a fake NOTIFY watches: the mailboxes given with their activity, and
/// the folder tree (each mailbox's name and whether it is subscribed).
#[derive(Clone)]
struct Watch {
    mailboxes: Vec<(String, u64)>,
    folders: Vec<(String, bool)>,
}

impl FakeSession {
    fn lost(&self, data: &ServerData) -> bool {
        data.unreachable
            || self.epoch != data.epoch
            || self.link.interrupted.load(Ordering::Acquire)
    }

    /// The answer to a command that was carried out, unless the connection
    /// is to be lost before it arrives ([`FakeServer::lose_next_reply`]).
    fn answer<T>(data: &mut ServerData, value: T) -> Result<T, RemoteError> {
        if std::mem::take(&mut data.lose_reply) {
            data.epoch += 1;
            return Err(unreachable());
        }
        Ok(value)
    }

    /// Runs `f` on the server's data, logging `call` first; fails as
    /// unreachable, without logging, when the session is lost.
    fn run<T>(
        &self,
        call: Option<Call>,
        f: impl FnOnce(&mut ServerData) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        self.server.update(|data| {
            if self.lost(data) {
                return Err(unreachable());
            }
            let put_off = call
                .as_ref()
                .is_some_and(|call| data.put_off.is_some_and(|which| which(call)));
            let refused = call
                .as_ref()
                .is_some_and(|call| data.refuse.is_some_and(|which| which(call)));
            let dropped = call
                .as_ref()
                .is_some_and(|call| data.drop_on.as_mut().is_some_and(|which| which(call)));
            let failure = call
                .as_ref()
                .and_then(|call| data.fail.and_then(|which| which(call)));
            data.calls.extend(call);
            if dropped {
                data.epoch += 1;
                return Err(unreachable());
            }
            if let Some(kind) = failure {
                return Err(RemoteError::new(kind, "NO not this one"));
            }
            if refused {
                return Err(protocol("NO [CANNOT] not here".to_owned()));
            }
            if put_off {
                return Err(RemoteError::new(
                    RemoteErrorKind::Deferred,
                    "NO [SERVERBUG] try again later",
                ));
            }
            f(data)
        })
    }

    /// Logs `call` and runs `f` on the selected mailbox, with what the
    /// server offers.
    fn on_selected<T>(
        &self,
        call: Call,
        f: impl FnOnce(&mut FakeMailbox, SessionFeatures) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let remote = self.selected.as_deref().unwrap_or_default();
        self.run(Some(call), |data| {
            let features = data.features;
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol("no mailbox selected".to_owned()))?;
            f(mailbox, features)
        })
    }

    fn set_subscribed(
        &self,
        call: Call,
        remote: &str,
        subscribed: bool,
    ) -> Result<(), RemoteError> {
        self.run(Some(call), |data| {
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            mailbox.subscribed = subscribed;
            Ok(())
        })
    }

    /// The selected mailbox's name; the call needs one.
    fn selected_name(&self) -> Result<&str, RemoteError> {
        self.selected
            .as_deref()
            .ok_or_else(|| protocol("no mailbox selected".to_owned()))
    }

    /// Copies messages of the selected mailbox to mailbox `to`, returning
    /// the COPYUID mapping. With `remove` the source loses them.
    fn transfer(
        &self,
        call: Call,
        uids: &[Uid],
        to: &str,
        remove: bool,
    ) -> Result<Option<CopyUid>, RemoteError> {
        let from = self.selected_name()?.to_owned();
        self.run(Some(call), |data| {
            let features = data.features;
            let source =
                position(data, &from).ok_or_else(|| protocol("no mailbox selected".to_owned()))?;
            let target = position(data, to)
                .filter(|at| data.mailboxes.get(*at).is_some_and(|m| m.selectable))
                .ok_or_else(|| protocol(format!("NO [TRYCREATE] no such mailbox {to}")))?;
            let mut found: Vec<FakeMessage> = data.mailboxes[source]
                .messages
                .iter()
                .filter(|message| uids.contains(&message.uid))
                .cloned()
                .collect();
            let wanted = found.len();
            if let Some(room) = &mut data.room {
                found.truncate(*room);
                *room -= found.len();
            }
            let full = found.len() < wanted;
            let over_quota =
                || RemoteError::new(RemoteErrorKind::OverQuota, "NO [OVERQUOTA] no space left");
            let pairs: Vec<(Uid, Uid)> = found
                .iter()
                .map(|message| (message.uid, data.mailboxes[target].adopt(message)))
                .collect();
            if remove && !features.uid_move {
                if data.lose_reply {
                    return Self::answer(data, None);
                }
                if full {
                    return Err(over_quota());
                }
                if data.keep_messages {
                    return Err(not_permitted());
                }
            }
            if remove {
                // MOVE and `UID EXPUNGE` take exactly these messages; a
                // plain EXPUNGE takes everything marked deleted too.
                let mut gone: Vec<Uid> = found.iter().map(|message| message.uid).collect();
                if !features.uid_move && !features.uidplus {
                    gone.extend(data.mailboxes[source].uids_marked_deleted());
                }
                data.mailboxes[source].remove(&gone, features.qresync);
            }
            let mapping = (features.uidplus && !pairs.is_empty()).then(|| CopyUid {
                uid_validity: data.mailboxes[target].uid_validity,
                pairs,
            });
            let mapping = Self::answer(data, mapping)?;
            if full { Err(over_quota()) } else { Ok(mapping) }
        })
    }

    /// Selects `remote` like a server does: refusals, arrivals right after
    /// the selection, and what the selection reports.
    fn open_mailbox(data: &mut ServerData, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        if let Some((_, kind)) = data.refusing.iter().find(|(refused, _)| refused == remote) {
            return Err(RemoteError::new(
                *kind,
                format!("NO cannot select {remote}"),
            ));
        }
        let condstore = data.features.condstore;
        let arrival = data
            .arrivals_after_select
            .iter()
            .position(|(arriving, ..)| arriving == remote)
            .map(|at| data.arrivals_after_select.remove(at));
        let stale = data
            .stale_selects
            .iter()
            .position(|(lagging, ..)| lagging == remote)
            .map(|at| data.stale_selects.remove(at));
        let mailbox = data
            .mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.remote == remote)
            .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
        let (exists, uid_next) = match stale {
            Some((_, exists, uid_next)) => (exists, uid_next),
            None => (
                u32::try_from(mailbox.messages.len()).unwrap(),
                Some(mailbox.next_uid),
            ),
        };
        let selected = SelectedMailbox {
            uid_validity: mailbox.uid_validity,
            exists,
            uid_next,
            highest_mod_seq: condstore.then_some(mailbox.mod_seq),
        };
        if let Some((_, subject, flags)) = arrival {
            mailbox.deliver(&subject, flags);
        }
        Ok(selected)
    }
}

fn position(data: &ServerData, remote: &str) -> Option<usize> {
    data.mailboxes
        .iter()
        .position(|mailbox| mailbox.remote == remote)
}

fn activity_of(data: &ServerData, remote: &str) -> Option<u64> {
    data.mailboxes
        .iter()
        .find(|mailbox| mailbox.remote == remote)
        .map(|mailbox| mailbox.activity)
}

/// The folder tree as a NOTIFY for `MailboxName` and `SubscriptionChange`
/// sees it: every mailbox with its subscription.
fn folders_of(data: &ServerData) -> Vec<(String, bool)> {
    data.mailboxes
        .iter()
        .map(|mailbox| (mailbox.remote.clone(), mailbox.subscribed))
        .collect()
}

/// The watched mailboxes whose activity differs from `seen`, with their
/// activity now.
fn watched_changes(data: &ServerData, seen: &[(String, u64)]) -> Vec<(String, u64)> {
    seen.iter()
        .filter_map(|(remote, before)| {
            activity_of(data, remote)
                .filter(|now| now != before)
                .map(|now| (remote.clone(), now))
        })
        .collect()
}

fn envelope(message: &FakeMessage, features: SessionFeatures) -> RemoteMessage {
    RemoteMessage {
        uid: message.uid,
        flags: message.flags,
        keywords: message.keywords.clone(),
        internal_date: Some(message.internal_date),
        size: u32::try_from(message.raw.len()).unwrap(),
        // The header block is everything before the first blank line.
        header: message.raw[..header_end(&message.raw)].to_vec(),
        has_attachments: message.structure.has_attachments(),
        mod_seq: features.condstore.then_some(message.mod_seq),
        gmail_thread: features.gmail.then_some(message.gmail_thread),
        gmail_labels: if features.gmail {
            message.gmail_labels.clone()
        } else {
            Vec::new()
        },
        preview: message.preview.clone().filter(|_| features.preview),
        email_id: features
            .objectid
            .then(|| message.email_id.clone())
            .flatten(),
        thread_id: features
            .objectid
            .then(|| message.thread_id.clone())
            .flatten(),
        saved: None,
    }
}

fn flag_state(message: &FakeMessage, condstore: bool) -> FlagState {
    FlagState {
        uid: message.uid,
        flags: message.flags,
        keywords: message.keywords.clone(),
        mod_seq: condstore.then_some(message.mod_seq),
    }
}

/// Refuses a message of `size` bytes, as a server does with `NO [TOOBIG]`:
/// over the limit it states (APPENDLIMIT), or over the one it enforces
/// without saying ([`FakeServer::set_append_limit`]).
fn refuse_over_limit(data: &ServerData, size: usize) -> Result<(), RemoteError> {
    let stated = data
        .features
        .max_upload
        .is_some_and(|limit| u64::try_from(size).unwrap() > limit);
    if stated || data.append_limit.is_some_and(|limit| size > limit) {
        return Err(protocol(format!("NO [TOOBIG] {size} bytes is too large")));
    }
    Ok(())
}

/// `bytes` as a server stores base64: lines of 76 characters.
fn wrapped_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    encoded
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// Ascending, disjoint ranges holding exactly `uids`.
fn ranges(mut uids: Vec<Uid>) -> Vec<RangeInclusive<Uid>> {
    uids.sort_unstable();
    uids.dedup();
    let mut ranges: Vec<RangeInclusive<Uid>> = Vec::new();
    for uid in uids {
        match ranges.last_mut() {
            Some(last) if *last.end() + 1 == uid => *last = *last.start()..=uid,
            _ => ranges.push(uid..=uid),
        }
    }
    ranges
}

/// Applies `update` to a message; whether anything changed.
fn apply(message: &mut FakeMessage, update: &FlagUpdate) -> bool {
    let mut flags = message.flags;
    flags.seen = update.seen.unwrap_or(flags.seen);
    flags.flagged = update.flagged.unwrap_or(flags.flagged);
    flags.answered = update.answered.unwrap_or(flags.answered);
    flags.draft = update.draft.unwrap_or(flags.draft);
    flags.forwarded = update.forwarded.unwrap_or(flags.forwarded);
    let mut keywords = message.keywords.clone();
    keywords.retain(|keyword| {
        !update
            .remove_keywords
            .iter()
            .any(|removed| removed.eq_ignore_ascii_case(keyword))
    });
    for added in &update.add_keywords {
        if !keywords
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(added))
        {
            keywords.push(added.clone());
        }
    }
    let changed = flags != message.flags || keywords != message.keywords;
    message.flags = flags;
    message.keywords = keywords;
    changed
}

/// Whether a message matches every given criterion. Dates match by calendar
/// day, as IMAP compares them (RFC 3501 section 6.4.4): `since` and `before`
/// the day the `Date` header writes in its own zone, the save dates the
/// internal one. Every day the moment falls on somewhere counts.
fn matches(message: &FakeMessage, criteria: &fluxmail_proto::SearchCriteria) -> bool {
    const HOUR: i64 = 60 * 60;
    let day = |seconds: i64| seconds.div_euclid(24 * HOUR);
    let from_day = |held: i64, since: i64| held >= day(since - 12 * HOUR);
    let to_day = |held: i64, before: i64| held <= day(before - 1 + 14 * HOUR);
    let saved = day(message.internal_date);
    let sent = mail_parser::MessageParser::default()
        .parse_headers(&message.raw)
        .and_then(|parsed| parsed.date())
        .map_or(saved, |date| {
            let written = mail_parser::DateTime {
                tz_before_gmt: false,
                tz_hour: 0,
                tz_minute: 0,
                ..date
            };
            day(written.to_timestamp())
        });
    let (header, body) = message.raw.split_at(header_end(&message.raw));
    let header = String::from_utf8_lossy(header)
        .to_lowercase()
        .replace("\r\n ", " ")
        .replace("\r\n\t", " ");
    let body = String::from_utf8_lossy(body).to_lowercase();
    let field = |names: &[&str]| {
        header
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| names.contains(&name.trim()))
            .map(|(_, value)| value.trim())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let has = |haystack: &str, needle: Option<&String>| {
        needle.is_none_or(|needle| haystack.contains(&needle.to_lowercase()))
    };
    let people = field(&["from", "to", "cc", "subject"]);
    has(&field(&["from"]), criteria.from.as_ref())
        && has(&field(&["to", "cc", "bcc"]), criteria.to.as_ref())
        && has(&field(&["subject"]), criteria.subject.as_ref())
        && has(&body, criteria.body.as_ref())
        && criteria.text.as_ref().is_none_or(|text| {
            let text = text.to_lowercase();
            people.contains(&text) || body.contains(&text)
        })
        && criteria.since.is_none_or(|since| from_day(sent, since))
        && criteria.before.is_none_or(|before| to_day(sent, before))
        && criteria
            .saved_since
            .is_none_or(|since| from_day(saved, since))
        && criteria
            .saved_before
            .is_none_or(|before| to_day(saved, before))
        && criteria
            .unread
            .is_none_or(|unread| unread != message.flags.seen)
        && criteria
            .flagged
            .is_none_or(|flagged| flagged == message.flags.flagged)
        && criteria
            .has_attachments
            .is_none_or(|wanted| wanted == message.structure.has_attachments())
        && criteria.keyword.as_ref().is_none_or(|keyword| {
            message
                .keywords
                .iter()
                .any(|have| have.eq_ignore_ascii_case(keyword))
        })
}

impl MailSession for FakeSession {
    fn features(&self) -> SessionFeatures {
        self.server.data().features
    }

    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError> {
        let held = self.run(Some(Call::List), |data| Ok(data.hold_list.take()))?;
        if let Some(held) = held {
            held.recv().ok();
        }
        self.run(None, |data| {
            let features = data.features;
            let listing = data
                .mailboxes
                .iter()
                .map(|mailbox| RemoteMailbox {
                    remote: mailbox.remote.clone(),
                    path: mailbox.remote.split('/').map(str::to_owned).collect(),
                    delimiter: Some('/'),
                    role: mailbox.role,
                    selectable: mailbox.selectable,
                    subscribed: (!data.lsub_refused).then_some(mailbox.subscribed),
                    shared: mailbox.shared,
                    rights: mailbox.rights,
                    color: features.metadata.then(|| mailbox.color.clone()).flatten(),
                    status: (features.list_status && mailbox.selectable)
                        .then(|| mailbox.status(features)),
                })
                .collect();
            data.unreachable = data.break_after_list;
            Ok(listing)
        })
    }

    fn namespace(&mut self) -> Result<Namespaces, RemoteError> {
        self.run(Some(Call::Namespace), |_| {
            Ok(Namespaces {
                personal: vec![Namespace {
                    prefix: String::new(),
                    delimiter: Some('/'),
                }],
                ..Namespaces::default()
            })
        })
    }

    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError> {
        self.run(Some(Call::Status(remote.to_owned())), |data| {
            let features = data.features;
            let mailbox = data
                .mailboxes
                .iter()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            if !mailbox.selectable {
                return Err(protocol(format!("NO cannot STATUS {remote}")));
            }
            if let Some(at) = data
                .stale_statuses
                .iter()
                .position(|(name, _)| name == remote)
            {
                return Ok(data.stale_statuses.remove(at).1);
            }
            Ok(mailbox.status(features))
        })
    }

    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        // A failed SELECT leaves no mailbox selected (RFC 3501 6.3.1).
        self.selected = None;
        self.run(Some(Call::Select(remote.to_owned())), |_| Ok(()))?;
        let selected = self.run(None, |data| Self::open_mailbox(data, remote))?;
        self.selected = Some(remote.to_owned());
        self.uid_validity = selected.uid_validity;
        Ok(selected)
    }

    fn select_qresync(
        &mut self,
        remote: &str,
        known: &QresyncState,
    ) -> Result<QresyncSelect, RemoteError> {
        let call = Call::SelectQresync {
            remote: remote.to_owned(),
            known: known.clone(),
        };
        self.run(Some(call), |data| {
            if data.features.qresync {
                Ok(())
            } else {
                Err(protocol("BAD QRESYNC is not enabled".to_owned()))
            }
        })?;
        let (mailbox, vanished, changed) = self.run(None, |data| {
            let condstore = data.features.condstore;
            // What changed is read before the selection delivers an
            // arrival: the selection does not report it.
            let (vanished, changed) = data
                .mailboxes
                .iter()
                .find(|held| held.remote == remote && held.uid_validity == known.uid_validity)
                .map_or((Vec::new(), Vec::new()), |held| {
                    let vanished = held
                        .expunged
                        .iter()
                        .filter(|(uid, at)| {
                            *at > known.mod_seq
                                && known
                                    .known_uids
                                    .as_ref()
                                    .is_none_or(|known_uids| known_uids.contains(uid))
                        })
                        .map(|(uid, _)| *uid)
                        .collect();
                    let changed = held
                        .messages
                        .iter()
                        .filter(|message| message.mod_seq > known.mod_seq)
                        .map(|message| flag_state(message, condstore))
                        .collect();
                    (ranges(vanished), changed)
                });
            let mailbox = Self::open_mailbox(data, remote)?;
            Ok((mailbox, vanished, changed))
        })?;
        self.selected = Some(remote.to_owned());
        self.uid_validity = mailbox.uid_validity;
        Ok(QresyncSelect {
            mailbox,
            vanished,
            changed,
        })
    }

    fn enter(&mut self, remote: &str) -> Result<u32, RemoteError> {
        if self.selected.as_deref() == Some(remote) {
            return Ok(self.uid_validity);
        }
        self.select(remote).map(|selected| selected.uid_validity)
    }

    fn fetch_newest(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.on_selected(Call::FetchNewest(count), |mailbox, features| {
            let skip = mailbox
                .messages
                .len()
                .saturating_sub(usize::try_from(count).unwrap());
            Ok(mailbox
                .messages
                .iter()
                .skip(skip)
                .filter(|message| !mailbox.withheld.contains(&message.uid))
                .map(|message| envelope(message, features))
                .collect())
        })
    }

    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError> {
        let hidden = self.run(None, |data| {
            let Some(selected) = self.selected.as_deref() else {
                return Ok(false);
            };
            Ok(data
                .empty_fetch_from
                .iter()
                .position(|remote| remote == selected)
                .map(|at| data.empty_fetch_from.remove(at))
                .is_some())
        })?;
        self.on_selected(Call::FetchFrom(from), |mailbox, features| {
            if hidden {
                return Ok(Vec::new());
            }
            Ok(mailbox
                .fetchable()
                .filter(|message| message.uid >= from)
                .map(|message| envelope(message, features))
                .collect())
        })
    }

    fn fetch_older(&mut self, before: Uid, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.on_selected(Call::FetchOlder { before, count }, |mailbox, features| {
            let older: Vec<&FakeMessage> = mailbox
                .messages
                .iter()
                .filter(|message| message.uid < before)
                .collect();
            let skip = older.len().saturating_sub(usize::try_from(count).unwrap());
            Ok(older
                .into_iter()
                .skip(skip)
                .map(|message| envelope(message, features))
                .collect())
        })
    }

    fn fetch_uids(&mut self, uids: &[Uid]) -> Result<Vec<RemoteMessage>, RemoteError> {
        let call = Call::FetchUids(uids.to_vec());
        self.on_selected(call, |mailbox, features| {
            Ok(mailbox
                .fetchable()
                .filter(|message| uids.contains(&message.uid))
                .map(|message| envelope(message, features))
                .collect())
        })
    }

    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<FlagState>, RemoteError> {
        let call = Call::FetchFlags {
            uids: uids.clone(),
            changed_since,
        };
        self.on_selected(call, |mailbox, features| {
            if changed_since.is_some() && !features.condstore {
                return Err(protocol("BAD CHANGEDSINCE needs CONDSTORE".to_owned()));
            }
            Ok(mailbox
                .fetchable()
                .filter(|message| uids.contains(&message.uid))
                .filter(|message| changed_since.is_none_or(|since| message.mod_seq > since))
                .map(|message| flag_state(message, features.condstore))
                .collect())
        })
    }

    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError> {
        self.on_selected(Call::SearchUids(uids.clone()), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .map(|message| message.uid)
                .filter(|uid| uids.contains(uid))
                .collect())
        })
    }

    fn search_message_id(&mut self, message_id: &str) -> Result<Vec<Uid>, RemoteError> {
        let ids = [message_id.to_owned()];
        let call = Call::SearchMessageId(message_id.to_owned());
        let found = self.on_selected(call, |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| names_one_of(&message.raw, &["message-id:"], &ids))
                .map(|message| message.uid)
                .collect())
        })?;
        self.run(None, |data| Self::answer(data, found))
    }

    fn search_thread(&mut self, message_ids: &[String]) -> Result<Vec<Uid>, RemoteError> {
        let fields = ["message-id:", "references:", "in-reply-to:"];
        self.on_selected(Call::SearchThread(message_ids.to_vec()), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| names_one_of(&message.raw, &fields, message_ids))
                .map(|message| message.uid)
                .collect())
        })
    }

    fn search(
        &mut self,
        criteria: &fluxmail_proto::SearchCriteria,
    ) -> Result<Vec<Uid>, RemoteError> {
        self.on_selected(Call::Search(criteria.clone()), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| matches(message, criteria))
                .map(|message| message.uid)
                .collect())
        })
    }

    fn search_newest(
        &mut self,
        criteria: &fluxmail_proto::SearchCriteria,
        count: u32,
    ) -> Result<Vec<Uid>, RemoteError> {
        let found = self.search(criteria)?;
        let keep = usize::try_from(count).unwrap_or(usize::MAX);
        Ok(found[found.len().saturating_sub(keep)..].to_vec())
    }

    fn search_fetch(
        &mut self,
        criteria: &fluxmail_proto::SearchCriteria,
        count: u32,
    ) -> Result<Option<Vec<RemoteMessage>>, RemoteError> {
        if !self.features().searchres {
            return Ok(None);
        }
        let call = Call::SearchFetch {
            criteria: criteria.clone(),
            count,
        };
        self.on_selected(call, |mailbox, features| {
            let hits: Vec<&FakeMessage> = mailbox
                .messages
                .iter()
                .filter(|message| matches(message, criteria))
                .collect();
            let skip = hits.len().saturating_sub(usize::try_from(count).unwrap());
            Ok(Some(
                hits.into_iter()
                    .skip(skip)
                    .map(|message| envelope(message, features))
                    .collect(),
            ))
        })
    }

    fn fetch_section_range(
        &mut self,
        uid: Uid,
        part: &BodyPart,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        let call = Call::FetchSectionRange {
            uid,
            section: part.section.clone(),
            offset,
            length,
        };
        self.on_selected(call, |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .and_then(|message| {
                    message
                        .sections
                        .iter()
                        .find(|(section, _)| *section == part.section)
                        .map(|(_, content)| crate::cut(content.clone(), offset, length))
                }))
        })
    }

    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError> {
        self.server.wait_to_fetch();
        self.on_selected(Call::FetchRaw(uid), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.raw.clone()))
        })
    }

    fn fetch_structures(&mut self, uids: &[Uid]) -> Result<Vec<(Uid, BodyPart)>, RemoteError> {
        self.server.wait_to_fetch();
        self.on_selected(Call::FetchStructures(uids.to_vec()), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| uids.contains(&message.uid))
                .map(|message| (message.uid, message.structure.clone()))
                .collect())
        })
    }

    fn fetch_structure(&mut self, uid: Uid) -> Result<Option<BodyPart>, RemoteError> {
        self.server.wait_to_fetch();
        self.on_selected(Call::FetchStructure(uid), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid && !mailbox.unreadable.contains(&uid))
                .map(|message| message.structure.clone()))
        })
    }

    fn fetch_sections(
        &mut self,
        uid: Uid,
        parts: &[&BodyPart],
    ) -> Result<Vec<Option<Vec<u8>>>, RemoteError> {
        self.server.wait_to_fetch();
        let call = Call::FetchSections {
            uid,
            sections: parts.iter().map(|part| part.section.clone()).collect(),
        };
        self.on_selected(call, |mailbox, _| {
            let message = mailbox.messages.iter().find(|message| message.uid == uid);
            Ok(parts
                .iter()
                .map(|part| {
                    message.and_then(|message| {
                        // Like a server, serve the `HEADER` section from
                        // the raw message.
                        if part.section.eq_ignore_ascii_case("HEADER") {
                            return message
                                .raw
                                .get(..header_end(&message.raw))
                                .map(<[u8]>::to_vec);
                        }
                        // Asked for by another encoding than its own, it
                        // comes as it is stored.
                        let stored = part.encoding != PartEncoding::Base64
                            && crate::driver::imap::structure::find(
                                &message.structure,
                                &part.section,
                            )
                            .is_some_and(|held| held.encoding == PartEncoding::Base64);
                        message
                            .sections
                            .iter()
                            .find(|(section, _)| *section == part.section)
                            .map(|(section, content)| {
                                if stored {
                                    message.base64_text(section, content)
                                } else {
                                    content.clone()
                                }
                            })
                    })
                })
                .collect())
        })
    }

    fn store_flags(&mut self, updates: &[FlagUpdate]) -> Result<FlagsLeft, RemoteError> {
        let held = self.server.data().hold_store.take();
        if let Some((reached, held)) = held {
            reached.send(()).ok();
            held.recv().ok();
        }
        let refuse_keywords = self.server.data().refuse_keywords;
        let refuse_store = self.server.data().refuse_store;
        let remote = self.selected.clone().unwrap_or_default();
        let call = Call::Store {
            remote: remote.clone(),
            changes: updates
                .iter()
                .map(|update| {
                    let sets = |flag: Option<bool>| flag == Some(true);
                    let flags = MessageFlags {
                        seen: sets(update.seen),
                        flagged: sets(update.flagged),
                        answered: sets(update.answered),
                        draft: sets(update.draft),
                        forwarded: sets(update.forwarded),
                    };
                    (update.uid, flags)
                })
                .collect(),
        };
        let left = self.on_selected(call, |mailbox, features| {
            let mut left = FlagsLeft::default();
            let mut moved = false;
            for update in updates {
                if let Some(kind) = refuse_store.and_then(|which| which(update)) {
                    let error = RemoteError::new(kind, "NO cannot change flags here");
                    left.failed.push((vec![update.uid], error));
                    continue;
                }
                for message in mailbox
                    .messages
                    .iter_mut()
                    .filter(|message| message.uid == update.uid)
                {
                    let stale = update
                        .unchanged_since
                        .is_some_and(|since| message.mod_seq > since);
                    if features.condstore && stale {
                        left.changed.push(update.uid);
                    } else {
                        let kept;
                        let update = if refuse_keywords {
                            kept = FlagUpdate {
                                add_keywords: Vec::new(),
                                ..update.clone()
                            };
                            &kept
                        } else {
                            update
                        };
                        if apply(message, update) {
                            mailbox.mod_seq += 1;
                            message.mod_seq = mailbox.mod_seq;
                            moved = true;
                        }
                    }
                }
            }
            if moved {
                mailbox.activity += 1;
            }
            left.changed.sort_unstable();
            left.changed.dedup();
            Ok(left)
        })?;
        // Keyword changes are logged after the store: the summary above has
        // no room for them.
        let keywords: Vec<Call> = updates
            .iter()
            .filter(|update| !update.add_keywords.is_empty() || !update.remove_keywords.is_empty())
            .map(|update| Call::Keywords {
                remote: remote.clone(),
                uid: update.uid,
                add: update.add_keywords.clone(),
                remove: update.remove_keywords.clone(),
            })
            .collect();
        self.server.update(|data| data.calls.extend(keywords));
        Ok(left)
    }

    fn mark_seen(&mut self, uids: RangeInclusive<Uid>) -> Result<(), RemoteError> {
        let call = Call::MarkSeen {
            remote: self.selected_name()?.to_owned(),
            uids: uids.clone(),
        };
        self.on_selected(call, |mailbox, _| {
            let mut moved = false;
            for message in mailbox
                .messages
                .iter_mut()
                .filter(|message| uids.contains(&message.uid))
            {
                let update = FlagUpdate {
                    uid: message.uid,
                    seen: Some(true),
                    ..FlagUpdate::default()
                };
                if apply(message, &update) {
                    mailbox.mod_seq += 1;
                    message.mod_seq = mailbox.mod_seq;
                    moved = true;
                }
            }
            if moved {
                mailbox.activity += 1;
            }
            Ok(())
        })
    }

    fn move_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError> {
        let held = self.server.data().hold_move.take();
        if let Some((reached, held)) = held {
            reached.send(()).ok();
            held.recv().ok();
        }
        let call = Call::Move {
            from: self.selected_name()?.to_owned(),
            to: to.to_owned(),
            uids: uids.to_vec(),
        };
        self.transfer(call, uids, to, true)
    }

    fn copy_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError> {
        let call = Call::Copy {
            from: self.selected_name()?.to_owned(),
            to: to.to_owned(),
            uids: uids.to_vec(),
        };
        self.transfer(call, uids, to, false)
    }

    fn expunge(&mut self, uids: &[Uid]) -> Result<(), RemoteError> {
        let call = Call::Expunge {
            remote: self.selected_name()?.to_owned(),
            uids: uids.to_vec(),
        };
        let kept = self.server.data().keep_messages;
        self.on_selected(call, |mailbox, features| {
            if kept {
                return Err(not_permitted());
            }
            for message in mailbox
                .messages
                .iter_mut()
                .filter(|message| uids.contains(&message.uid))
            {
                message.deleted = true;
            }
            // `UID EXPUNGE` takes exactly these; a plain EXPUNGE takes
            // everything marked deleted.
            let gone = if features.uidplus {
                uids.to_vec()
            } else {
                mailbox.uids_marked_deleted()
            };
            mailbox.remove(&gone, features.qresync);
            Ok(())
        })
    }

    fn append(
        &mut self,
        remote: &str,
        raw: &[u8],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        let held = self.server.data().hold_append.take();
        if let Some((reached, held)) = held {
            reached.send(()).ok();
            held.recv().ok();
        }
        let call = Call::Append {
            remote: remote.to_owned(),
            flags,
            keywords: keywords.to_vec(),
            internal_date,
            size: raw.len(),
        };
        self.run(Some(call), |data| {
            let uidplus = data.features.uidplus;
            refuse_over_limit(data, raw.len())?;
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote && mailbox.selectable)
                .ok_or_else(|| protocol(format!("NO [TRYCREATE] no such mailbox {remote}")))?;
            let uid = mailbox.add(raw.to_vec(), flags, keywords.to_vec(), internal_date);
            let stored = uidplus.then_some((mailbox.uid_validity, uid));
            Self::answer(data, stored)
        })
    }

    fn append_limit(&mut self, _: &str) -> Result<Option<u64>, RemoteError> {
        self.run(None, |data| Ok(data.features.max_upload))
    }

    fn append_catenated(
        &mut self,
        remote: &str,
        parts: &[CatenatePart<'_>],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        let call = Call::AppendCatenated {
            remote: remote.to_owned(),
            texts: parts
                .iter()
                .filter_map(|part| match part {
                    CatenatePart::Text(text) => Some(text.len()),
                    CatenatePart::Url(_) => None,
                })
                .collect(),
            urls: parts
                .iter()
                .filter_map(|part| match part {
                    CatenatePart::Url(url) => Some((
                        url.mailbox.to_owned(),
                        url.uid,
                        url.section.unwrap_or_default().to_owned(),
                    )),
                    CatenatePart::Text(_) => None,
                })
                .collect(),
        };
        self.run(Some(call), |data| {
            if !data.features.catenate {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    "the server does not offer CATENATE",
                ));
            }
            let uidplus = data.features.uidplus;
            let mut raw = Vec::new();
            for part in parts {
                match part {
                    CatenatePart::Text(text) => raw.extend_from_slice(text),
                    // The server holds the section transfer-encoded, as base64.
                    CatenatePart::Url(url) => {
                        let content = data
                            .mailboxes
                            .iter()
                            .find(|mailbox| {
                                mailbox.remote == url.mailbox
                                    && mailbox.uid_validity == url.uid_validity
                            })
                            .and_then(|mailbox| mailbox.messages.iter().find(|m| m.uid == url.uid))
                            .and_then(|message| {
                                message
                                    .sections
                                    .iter()
                                    .find(|(section, _)| Some(section.as_str()) == url.section)
                                    .map(|(section, content)| message.base64_text(section, content))
                            })
                            .ok_or_else(|| {
                                protocol("NO [BADURL] the URL names nothing".to_owned())
                            })?;
                        raw.extend_from_slice(&content);
                    }
                }
            }
            refuse_over_limit(data, raw.len())?;
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote && mailbox.selectable)
                .ok_or_else(|| protocol(format!("NO [TRYCREATE] no such mailbox {remote}")))?;
            let uid = mailbox.add(raw, flags, keywords.to_vec(), internal_date);
            Ok(uidplus.then_some((mailbox.uid_validity, uid)))
        })
    }

    fn authorize_urls(
        &mut self,
        urls: &[(MessageUrl<'_>, UrlAccess)],
    ) -> Result<Vec<String>, RemoteError> {
        let call = Call::AuthorizeUrls(
            urls.iter()
                .map(|(url, _)| (url.mailbox.to_owned(), url.uid))
                .collect(),
        );
        self.run(Some(call), |data| {
            if !data.features.urlauth {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    "the server does not offer URLAUTH",
                ));
            }
            if data.urlauth_refused {
                return Err(protocol("NO [URLAUTH] the user may not authorize".to_owned()));
            }
            Ok(urls
                .iter()
                .map(|(url, access)| {
                    let who = match access {
                        UrlAccess::Submit => "submit",
                        UrlAccess::User => "user",
                    };
                    format!(
                        "imap://ada@example.com/{};UIDVALIDITY={};UID={};URLAUTH={who}+ada:internal:0123",
                        url.mailbox, url.uid_validity, url.uid
                    )
                })
                .collect())
        })
    }

    fn append_many(
        &mut self,
        remote: &str,
        messages: &[AppendMessage<'_>],
    ) -> Result<Appended, RemoteError> {
        if !(self.features().multiappend && messages.len() > 1) {
            // One after the other: what came before a refusal stays stored.
            let mut stored = Vec::new();
            for message in messages {
                match self.append(
                    remote,
                    message.raw,
                    message.flags,
                    message.keywords,
                    message.internal_date,
                ) {
                    Ok(uid) => stored.push(uid),
                    Err(failure) => {
                        return Ok(Appended {
                            stored,
                            failure: Some(failure),
                        });
                    }
                }
            }
            return Ok(Appended {
                stored,
                failure: None,
            });
        }
        let call = Call::AppendMany {
            remote: remote.to_owned(),
            sizes: messages.iter().map(|message| message.raw.len()).collect(),
        };
        self.run(Some(call), |data| {
            let uidplus = data.features.uidplus;
            // All or none.
            let refusal = messages
                .iter()
                .find_map(|message| refuse_over_limit(data, message.raw.len()).err())
                .or_else(|| {
                    data.mailboxes
                        .iter()
                        .all(|mailbox| mailbox.remote != remote || !mailbox.selectable)
                        .then(|| protocol(format!("NO [TRYCREATE] no such mailbox {remote}")))
                });
            if let Some(failure) = refusal {
                return Ok(Appended {
                    stored: Vec::new(),
                    failure: Some(failure),
                });
            }
            let Some(mailbox) = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
            else {
                return Err(protocol(format!("NO no such mailbox {remote}")));
            };
            let stored = messages
                .iter()
                .map(|message| {
                    let uid = mailbox.add(
                        message.raw.to_vec(),
                        message.flags,
                        message.keywords.to_vec(),
                        message.internal_date,
                    );
                    uidplus.then_some((mailbox.uid_validity, uid))
                })
                .collect();
            Self::answer(
                data,
                Appended {
                    stored,
                    failure: None,
                },
            )
        })
    }

    fn replace(
        &mut self,
        uid: Uid,
        remote: &str,
        message: &AppendMessage<'_>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        let source = self.selected_name()?.to_owned();
        let call = Call::Replace {
            uid,
            remote: remote.to_owned(),
            size: message.raw.len(),
        };
        self.run(Some(call), |data| {
            let features = data.features;
            if !features.replace {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    "REPLACE is not supported",
                ));
            }
            refuse_over_limit(data, message.raw.len())?;
            let from = position(data, &source)
                .ok_or_else(|| protocol("no mailbox selected".to_owned()))?;
            if !data.mailboxes[from]
                .messages
                .iter()
                .any(|stored| stored.uid == uid)
            {
                return Err(protocol(format!("NO [NONEXISTENT] no message {uid}")));
            }
            let to = position(data, remote)
                .filter(|at| data.mailboxes.get(*at).is_some_and(|m| m.selectable))
                .ok_or_else(|| protocol(format!("NO [TRYCREATE] no such mailbox {remote}")))?;
            let new_uid = data.mailboxes[to].add(
                message.raw.to_vec(),
                message.flags,
                message.keywords.to_vec(),
                message.internal_date,
            );
            let validity = data.mailboxes[to].uid_validity;
            data.mailboxes[from].remove(&[uid], features.qresync);
            Ok(features.uidplus.then_some((validity, new_uid)))
        })
    }

    fn create(&mut self, name: &str) -> Result<String, RemoteError> {
        self.run(Some(Call::Create(name.to_owned())), |data| {
            if position(data, name).is_some() {
                return Err(protocol(format!("NO [ALREADYEXISTS] {name} exists")));
            }
            data.mailboxes.push(FakeMailbox::new(name, None));
            Self::answer(data, name.to_owned())
        })
    }

    fn rename(&mut self, remote: &str, name: &str) -> Result<String, RemoteError> {
        let call = Call::Rename {
            from: remote.to_owned(),
            to: name.to_owned(),
        };
        let renamed = self.run(Some(call), |data| {
            if position(data, remote).is_none() {
                return Err(protocol(format!("NO no such mailbox {remote}")));
            }
            if position(data, name).is_some() {
                return Err(protocol(format!("NO [ALREADYEXISTS] {name} exists")));
            }
            // The mailbox and everything below it. Subscriptions are to
            // names: nobody subscribed to the new ones.
            let below = format!("{remote}/");
            for mailbox in &mut data.mailboxes {
                if mailbox.remote == remote {
                    mailbox.remote = name.to_owned();
                } else if let Some(rest) = mailbox.remote.strip_prefix(&below) {
                    mailbox.remote = format!("{name}/{rest}");
                } else {
                    continue;
                }
                mailbox.subscribed = false;
            }
            Self::answer(data, name.to_owned())
        })?;
        if self.selected.as_deref().is_some_and(|selected| {
            selected == remote || selected.starts_with(&format!("{remote}/"))
        }) {
            self.selected = None;
        }
        Ok(renamed)
    }

    fn delete(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.run(Some(Call::Delete(remote.to_owned())), |data| {
            let at = position(data, remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            data.mailboxes.remove(at);
            Ok(())
        })?;
        if self.selected.as_deref() == Some(remote) {
            self.selected = None;
        }
        Ok(())
    }

    fn subscribe(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.set_subscribed(Call::Subscribe(remote.to_owned()), remote, true)
    }

    fn unsubscribe(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.set_subscribed(Call::Unsubscribe(remote.to_owned()), remote, false)
    }

    fn set_mailbox_color(
        &mut self,
        remote: &str,
        color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<(), RemoteError> {
        self.run(Some(Call::SetColor(remote.to_owned())), |data| {
            if !data.features.metadata {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    "NO METADATA is not supported",
                ));
            }
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            mailbox.color = color.cloned();
            Ok(())
        })
    }

    fn quota_roots(&mut self, remote: &str) -> Result<Vec<fluxmail_proto::QuotaRoot>, RemoteError> {
        self.run(Some(Call::Quota(remote.to_owned())), |data| {
            if !data.features.quota {
                return Err(protocol("NO QUOTA is not supported".to_owned()));
            }
            let Some(at) = position(data, remote) else {
                return Err(protocol(format!("NO no such mailbox {remote}")));
            };
            let mut found = data.quotas.clone();
            if let Some(mailbox) = data.mailboxes.get(at) {
                for root in &mailbox.quotas {
                    if !found.iter().any(|known| known.root == root.root) {
                        found.push(root.clone());
                    }
                }
            }
            Ok(found)
        })
    }

    fn set_quota(
        &mut self,
        root: &str,
        limits: &[fluxmail_proto::QuotaLimit],
    ) -> Result<(), RemoteError> {
        let call = Call::SetQuota {
            root: root.to_owned(),
            limits: limits.to_vec(),
        };
        self.run(Some(call), |data| {
            if !data.features.quota {
                return Err(protocol("NO QUOTA is not supported".to_owned()));
            }
            let roots = data.quotas.iter_mut().chain(
                data.mailboxes
                    .iter_mut()
                    .flat_map(|mailbox| &mut mailbox.quotas),
            );
            // The command replaces the limits of the root as a set.
            for held in roots.filter(|held| held.root == root) {
                held.quotas = limits
                    .iter()
                    .map(|limit| fluxmail_proto::Quota {
                        root: root.to_owned(),
                        resource: limit.resource,
                        used: held
                            .quotas
                            .iter()
                            .find(|quota| quota.resource == limit.resource)
                            .map_or(0, |quota| quota.used),
                        limit: Some(limit.limit),
                    })
                    .collect();
            }
            Ok(())
        })
    }

    fn search_mailboxes(
        &mut self,
        remotes: &[String],
        criteria: &fluxmail_proto::SearchCriteria,
        count: u32,
    ) -> Result<Option<Vec<crate::MailboxHits>>, RemoteError> {
        if !self.features().multisearch {
            return Ok(None);
        }
        let keep = usize::try_from(count).unwrap_or(usize::MAX);
        self.run(Some(Call::SearchMailboxes(remotes.to_vec())), |data| {
            let mut hits = Vec::new();
            for remote in remotes {
                let mailbox = data
                    .mailboxes
                    .iter()
                    .find(|mailbox| &mailbox.remote == remote)
                    .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
                let found: Vec<Uid> = mailbox
                    .messages
                    .iter()
                    .filter(|message| matches(message, criteria))
                    .map(|message| message.uid)
                    .collect();
                let uids = found[found.len().saturating_sub(keep)..].to_vec();
                if !uids.is_empty() {
                    hits.push(crate::MailboxHits {
                        remote: remote.clone(),
                        uid_validity: mailbox.uid_validity,
                        uids,
                    });
                }
            }
            Ok(Some(hits))
        })
    }

    fn notify(&mut self, selected: Option<&str>, others: &[String]) -> Result<(), RemoteError> {
        let call = Call::Notify {
            selected: selected.map(str::to_owned),
            others: others.to_vec(),
        };
        self.run(Some(call), |data| {
            if data.features.notify {
                Ok(())
            } else {
                Err(protocol("NO NOTIFY is not supported".to_owned()))
            }
        })?;
        if let Some(remote) = selected {
            self.enter(remote)?;
        }
        let watched: Vec<&str> = selected
            .into_iter()
            .chain(others.iter().map(String::as_str))
            .collect();
        let watch = self.run(None, |data| {
            Ok(Watch {
                mailboxes: watched
                    .iter()
                    .filter_map(|remote| {
                        activity_of(data, remote).map(|activity| ((*remote).to_owned(), activity))
                    })
                    .collect(),
                folders: folders_of(data),
            })
        })?;
        self.watch = Some(watch);
        Ok(())
    }

    fn wait_changes(&mut self, timeout: Duration) -> Result<Notified, RemoteError> {
        self.run(Some(Call::WaitChanges), |_| Ok(()))?;
        let Some(seen) = self.watch.clone() else {
            return Err(protocol("NOTIFY is not set".to_owned()));
        };
        let cell = &self.server.0;
        let (data, _timeout) = cell
            .changed
            .wait_timeout_while(locked(&cell.data), timeout, |data| {
                !self.lost(data)
                    && watched_changes(data, &seen.mailboxes).is_empty()
                    && folders_of(data) == seen.folders
            })
            .unwrap_or_else(PoisonError::into_inner);
        if self.lost(&data) {
            return Err(unreachable());
        }
        let changed = watched_changes(&data, &seen.mailboxes);
        let folders = folders_of(&data);
        drop(data);
        let Some(watch) = &mut self.watch else {
            return Err(protocol("NOTIFY is not set".to_owned()));
        };
        for (remote, activity) in &changed {
            if let Some(entry) = watch.mailboxes.iter_mut().find(|(name, _)| name == remote) {
                entry.1 = *activity;
            }
        }
        let folders_changed = folders != watch.folders;
        watch.folders = folders;
        Ok(Notified {
            mailboxes: changed.into_iter().map(|(remote, _)| remote).collect(),
            folders: folders_changed,
        })
    }

    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        let remote = self.selected.clone().unwrap_or_default();
        let seen = self.run(Some(Call::Idle), |data| {
            if !data.features.idle {
                return Err(protocol("BAD IDLE is not supported".to_owned()));
            }
            data.calls.push(Call::IdleIn(remote.clone()));
            activity_of(data, &remote).ok_or_else(|| protocol("no mailbox selected".to_owned()))
        })?;
        let cell = &self.server.0;
        let (data, _timeout) = cell
            .changed
            .wait_timeout_while(locked(&cell.data), timeout, |data| {
                !self.lost(data) && activity_of(data, &remote) == Some(seen)
            })
            .unwrap_or_else(PoisonError::into_inner);
        if self.lost(&data) {
            return Err(unreachable());
        }
        Ok(if activity_of(&data, &remote) == Some(seen) {
            IdleOutcome::TimedOut
        } else {
            IdleOutcome::Changed
        })
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(Arc::new(FakeInterrupt {
            server: self.server.clone(),
            link: Arc::clone(&self.link),
        }))
    }

    fn logout(&mut self) {
        self.server.update(|data| {
            data.calls.push(Call::Logout);
            data.logouts.send(()).ok();
        });
    }
}

// ------------------------------------------------------------------ clock

/// A clock the test sets; clones share the time.
#[derive(Clone)]
pub(crate) struct FakeClock(Arc<AtomicI64>);

impl FakeClock {
    pub(crate) fn at(seconds: i64) -> Self {
        Self(Arc::new(AtomicI64::new(seconds)))
    }

    pub(crate) fn set(&self, seconds: i64) {
        self.0.store(seconds, Ordering::Release);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::Acquire)
    }
}

// ------------------------------------------------------------- mail auth

/// A stand-in for the host's mail authentication: keys and signatures are
/// readable text, and the results are what a test sets.
#[derive(Clone)]
pub(crate) struct FakeMailAuth(Arc<Mutex<MailAuthData>>);

struct MailAuthData {
    authentication: fluxmail_proto::MessageAuthentication,
    logo: Option<fluxmail_proto::SenderLogo>,
    logo_error: bool,
    receiving: Vec<Vec<String>>,
    arrivals: Vec<Option<i64>>,
    logo_lookups: usize,
    /// The account scope held at each call that goes to the network.
    scopes: Vec<Option<AccountId>>,
    /// TXT records by name.
    dns: std::collections::HashMap<String, String>,
    keys: u32,
    signed: Vec<Vec<u8>>,
}

impl Default for FakeMailAuth {
    fn default() -> Self {
        Self::answering(Self::authentication(fluxmail_proto::AuthVerdict::None))
    }
}

impl FakeMailAuth {
    pub(crate) fn answering(authentication: fluxmail_proto::MessageAuthentication) -> Self {
        Self(Arc::new(Mutex::new(MailAuthData {
            authentication,
            logo: None,
            logo_error: false,
            receiving: Vec::new(),
            arrivals: Vec::new(),
            logo_lookups: 0,
            scopes: Vec::new(),
            dns: std::collections::HashMap::new(),
            keys: 0,
            signed: Vec::new(),
        })))
    }

    /// Results whose DKIM list is empty and whose DMARC verdict is `dmarc`.
    pub(crate) fn authentication(
        dmarc: fluxmail_proto::AuthVerdict,
    ) -> fluxmail_proto::MessageAuthentication {
        use fluxmail_proto::{ArcResult, AuthVerdict, DmarcAlignment, DmarcResult};
        fluxmail_proto::MessageAuthentication {
            dkim: Vec::new(),
            arc: ArcResult {
                result: AuthVerdict::None,
                instances: 0,
                failed_instance: None,
                reason: None,
                sealers: Vec::new(),
            },
            reported: Vec::new(),
            dmarc: DmarcResult {
                result: dmarc,
                reason: None,
                from_domain: Some("example.org".to_owned()),
                record_domain: None,
                policy: None,
                subdomain_policy: None,
                non_existent_subdomain_policy: None,
                psd: fluxmail_proto::DmarcPsd::Unspecified,
                testing: false,
                organizational_domain: None,
                effective_policy: None,
                percent: None,
                dkim_alignment: DmarcAlignment::Relaxed,
                spf_alignment: DmarcAlignment::Relaxed,
                dkim_aligned: false,
                spf_aligned: false,
                unsigned_tail: false,
                several_from: false,
            },
            spf: None,
            arrived: true,
        }
    }

    pub(crate) fn set_authentication(&self, authentication: fluxmail_proto::MessageAuthentication) {
        locked(&self.0).authentication = authentication;
    }

    pub(crate) fn set_logo(&self, logo: Option<fluxmail_proto::SenderLogo>) {
        locked(&self.0).logo = logo;
    }

    pub(crate) fn fail_logo_lookups(&self, fails: bool) {
        locked(&self.0).logo_error = fails;
    }

    /// The receiving hosts of every `authenticate` call.
    pub(crate) fn receiving_calls(&self) -> Vec<Vec<String>> {
        locked(&self.0).receiving.clone()
    }

    /// The arrival time of every `authenticate` call.
    pub(crate) fn arrivals(&self) -> Vec<Option<i64>> {
        locked(&self.0).arrivals.clone()
    }

    pub(crate) fn logo_lookups(&self) -> usize {
        locked(&self.0).logo_lookups
    }

    /// The account whose scope each `authenticate`, `sender_logo` and
    /// `dkim_publication` call since the last take ran in.
    pub(crate) fn take_scopes(&self) -> Vec<Option<AccountId>> {
        std::mem::take(&mut locked(&self.0).scopes)
    }

    /// Publishes `record` at `name`.
    pub(crate) fn publish(&self, name: &str, record: &str) {
        locked(&self.0)
            .dns
            .insert(name.to_owned(), record.to_owned());
    }

    /// The messages handed to `dkim_sign`, as they were.
    pub(crate) fn signed(&self) -> Vec<Vec<u8>> {
        locked(&self.0).signed.clone()
    }
}

impl crate::MailAuth for FakeMailAuth {
    fn reported_authentication(
        &self,
        _: &[u8],
        _: &[String],
    ) -> Vec<fluxmail_proto::ReportedAuthentication> {
        locked(&self.0).authentication.reported.clone()
    }

    fn authenticate(
        &self,
        _: &[u8],
        receiving: &[String],
        arrived_at: Option<i64>,
    ) -> fluxmail_proto::MessageAuthentication {
        let mut data = locked(&self.0);
        data.scopes.push(held_scope());
        data.receiving.push(receiving.to_vec());
        data.arrivals.push(arrived_at);
        data.authentication.clone()
    }

    fn sender_logo(
        &self,
        _: &[u8],
        _: &fluxmail_proto::MessageAuthentication,
    ) -> Result<Option<fluxmail_proto::SenderLogo>, RemoteError> {
        let mut data = locked(&self.0);
        data.scopes.push(held_scope());
        data.logo_lookups += 1;
        if data.logo_error {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "test: DNS timeout",
            ));
        }
        Ok(data.logo.clone())
    }

    fn create_dkim_key(
        &self,
        source: &fluxmail_proto::DkimKeySource,
    ) -> Result<crate::NewDkimKey, crate::MailAuthError> {
        match source {
            fluxmail_proto::DkimKeySource::Generate(algorithm) => {
                let mut data = locked(&self.0);
                data.keys += 1;
                Ok(crate::NewDkimKey {
                    algorithm: *algorithm,
                    private_key: format!("private-{}", data.keys),
                    record: format!("v=DKIM1; p=public-{}", data.keys),
                })
            }
            fluxmail_proto::DkimKeySource::Import { private_key } => {
                if private_key.trim().is_empty() {
                    return Err(crate::MailAuthError::Invalid(
                        "not a private key".to_owned(),
                    ));
                }
                Ok(crate::NewDkimKey {
                    algorithm: fluxmail_proto::DkimAlgorithm::Ed25519,
                    private_key: private_key.clone(),
                    record: format!("v=DKIM1; p=public-of-{private_key}"),
                })
            }
        }
    }

    fn dkim_sign(
        &self,
        raw: &[u8],
        signer: &crate::DkimSigner<'_>,
    ) -> Result<Vec<u8>, crate::MailAuthError> {
        locked(&self.0).signed.push(raw.to_vec());
        let mut signed = format!(
            "DKIM-Signature: d={}; s={}; a={:?}; k={}\r\n",
            signer.domain, signer.selector, signer.algorithm, signer.private_key
        )
        .into_bytes();
        signed.extend_from_slice(raw);
        Ok(signed)
    }

    fn dkim_publication(
        &self,
        name: &str,
        record: &str,
    ) -> Result<fluxmail_proto::DkimPublication, RemoteError> {
        let mut data = locked(&self.0);
        data.scopes.push(held_scope());
        Ok(match data.dns.get(name) {
            None => fluxmail_proto::DkimPublication::Missing,
            Some(found) if found == record => fluxmail_proto::DkimPublication::Published,
            Some(_) => fluxmail_proto::DkimPublication::Different,
        })
    }
}

// ---------------------------------------------------------------- fixture

pub(crate) const PASSWORD: &str = "app password";

pub(crate) fn imap_settings() -> ImapSettings {
    ImapSettings {
        incoming: Endpoint {
            host: "imap.example.com".to_owned(),
            port: 993,
            security: Security::Tls,
        },
        outgoing: Endpoint {
            host: "smtp.example.com".to_owned(),
            port: 587,
            security: Security::StartTls,
        },
        username: "ada@example.com".to_owned(),
        auth: Auth::Password,
        sieve: None,
    }
}

pub(crate) fn settings() -> ServerSettings {
    ServerSettings::Imap(imap_settings())
}

pub(crate) fn unseen() -> MessageFlags {
    MessageFlags::default()
}

pub(crate) fn seen() -> MessageFlags {
    MessageFlags {
        seen: true,
        ..MessageFlags::default()
    }
}

/// Handles to the engine's configured test services.
pub(crate) struct Fixture {
    pub(crate) storage: MemoryStorage,
    pub(crate) secrets: MemorySecrets,
    pub(crate) server: FakeServer,
    pub(crate) discovery: FakeDiscovery,
    pub(crate) network: FakeNetwork,
    pub(crate) clock: FakeClock,
    pub(crate) mail_auth: FakeMailAuth,
    pub(crate) directory: FakeDirectory,
    pub(crate) certificates: FakeCertificates,
    /// The address book of the accounts whose mail server (JMAP) keeps it.
    pub(crate) mail_book: FakeAddressBook,
    pub(crate) addressbook: FakeAddressBook,
    pub(crate) files: FakeFiles,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            storage: MemoryStorage::default(),
            secrets: MemorySecrets::default(),
            server: FakeServer::new(PASSWORD),
            discovery: FakeDiscovery::default(),
            network: FakeNetwork::default(),
            clock: FakeClock::at(1_764_547_200),
            mail_auth: FakeMailAuth::default(),
            mail_book: FakeAddressBook::default(),
            directory: FakeDirectory::default(),
            certificates: FakeCertificates::default(),
            addressbook: FakeAddressBook::default(),
            files: FakeFiles::default(),
        }
    }

    pub(crate) fn services(&self) -> Services {
        Services {
            storage: Box::new(self.storage.clone()),
            secrets: Box::new(self.secrets.clone()),
            connector: Box::new(self.server.connector()),
            discovery: Box::new(self.discovery.clone()),
            network: Box::new(self.network.clone()),
            clock: Box::new(self.clock.clone()),
            pop3: Box::new(UnusedService),
            jmap: Box::new(MailBook(self.mail_book.clone())),
            graph: Box::new(UnusedService),
            gmail: Box::new(UnusedService),
            submitter: Box::new(UnusedService),
            authorizer: Box::new(UnusedService),
            sieve: Box::new(UnusedService),
            crypto: Box::new(UnusedService),
            unsubscribe_http: Box::new(UnusedService),
            list_verifier: Box::new(UnusedService),
            mail_auth: Box::new(self.mail_auth.clone()),
            certificates: Box::new(self.certificates.clone()),
            directory: Box::new(self.directory.clone()),
            addressbook: Box::new(self.addressbook.clone()),
            files: Box::new(self.files.clone()),
            translator: Box::new(UnusedService),
            scratch: None,
        }
    }

    /// An account without settings.
    pub(crate) fn account(&self, address: &str) -> Account {
        self.storage
            .clone()
            .insert_account(&NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse(address).unwrap(),
            })
            .unwrap()
    }

    /// An account with settings and its password kept, as after a
    /// successful `ConfigureAccount`.
    pub(crate) fn configured_account(&self, address: &str) -> Account {
        let account = self.account(address);
        self.secrets.put_password(account.id, PASSWORD);
        self.storage
            .clone()
            .set_account_settings(account.id, &settings())
            .unwrap()
            .unwrap()
            .0
    }
}

/// Reconfigure a login and, optionally, complete the first JMAP session
/// which establishes the actual mailbox behind its default setting.
pub(crate) fn open_jmap_mailbox(
    storage: &mut impl Storage,
    id: AccountId,
    selected: Option<&str>,
    opened: Option<&str>,
) -> Account {
    let settings = fluxmail_proto::JmapSettings {
        session_url: "https://mail.example.org/jmap".to_owned(),
        username: "ada".to_owned(),
        auth: Auth::Token,
        account_id: selected.map(str::to_owned),
    };
    let account = storage
        .switch_mailbox(id, &ServerSettings::Jmap(settings.clone()), &[])
        .unwrap()
        .unwrap()
        .account;
    if let Some(opened) = opened {
        storage
            .set_opened_mailbox(id, &crate::driver::jmap::mailbox_name(&settings, opened))
            .unwrap();
    }
    account
}

/// Options for tests that trigger syncs by hand: no scheduled one comes
/// within a test's life.
pub(crate) fn manual_sync(sync_window: u32) -> EngineOptions {
    EngineOptions {
        poll_interval: Duration::from_secs(3600),
        inbox_poll_interval: Duration::from_secs(3600),
        sync_window,
        fetch_timeout: Duration::from_secs(30),
        idle: false,
        prefetch_bytes: 0,
        ..EngineOptions::default()
    }
}

/// A `Correspondent` for assertions.
pub(crate) fn person(name: Option<&str>, address: &str) -> Correspondent {
    Correspondent {
        name: name.map(str::to_owned),
        address: address.to_owned(),
    }
}

/// Whether one of the message's header `fields` (lowercase, with the colon)
/// names one of `ids`.
fn names_one_of(raw: &[u8], fields: &[&str], ids: &[String]) -> bool {
    let text = String::from_utf8_lossy(raw);
    let head = text.split("\r\n\r\n").next().unwrap_or_default();
    head.lines().any(|line| {
        let line_lower = line.to_ascii_lowercase();
        fields.iter().any(|name| line_lower.starts_with(name))
            && ids.iter().any(|id| line.contains(&format!("<{id}>")))
    })
}
#[cfg(test)]
mod fake_server_tests {
    use fluxmail_proto::{Quota, QuotaResource, SearchCriteria};

    use super::*;
    use crate::remote::Disposition;

    fn open(server: &FakeServer) -> Box<dyn MailSession> {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Password(PASSWORD),
        };
        server
            .connector()
            .connect(&imap_settings().incoming, &login)
            .unwrap()
    }

    fn server_with(mailboxes: &[&str], offer: impl FnOnce(&mut SessionFeatures)) -> FakeServer {
        let server = FakeServer::new(PASSWORD);
        server.offer(offer);
        for name in mailboxes {
            server.add_mailbox(name, None);
        }
        server
    }

    fn uids(server: &FakeServer, remote: &str) -> Vec<Uid> {
        server.uids_of(remote)
    }

    fn one_range(first: Uid, last: Uid) -> Vec<RangeInclusive<Uid>> {
        std::iter::once(first..=last).collect()
    }

    fn attachment(section: &str, mime_type: &str) -> BodyPart {
        BodyPart {
            section: section.to_owned(),
            mime_type: mime_type.to_owned(),
            params: Vec::new(),
            disposition: Some(Disposition {
                kind: "attachment".to_owned(),
                params: vec![("filename".to_owned(), "report.pdf".to_owned())],
            }),
            content_id: None,
            encoding: PartEncoding::Base64,
            size: 4,
            parts: Vec::new(),
        }
    }

    #[test]
    fn qresync_reports_what_vanished_and_changed_after_the_known_mod_seq() {
        let server = server_with(&["INBOX"], |features| {
            features.condstore = true;
            features.qresync = true;
        });
        for subject in ["a", "b", "c", "d"] {
            server.deliver("INBOX", subject, unseen());
        }
        let mut session = open(&server);
        let first = session.select("INBOX").unwrap();
        let known = QresyncState {
            uid_validity: first.uid_validity,
            mod_seq: first.highest_mod_seq.unwrap(),
            known_uids: None,
        };
        server.expunge("INBOX", 2);
        server.expunge("INBOX", 3);
        server.set_flags("INBOX", 4, seen());

        let resync = session.select_qresync("INBOX", &known).unwrap();
        assert_eq!(resync.vanished, one_range(2, 3));
        assert_eq!(resync.changed.len(), 1);
        assert_eq!(resync.changed[0].uid, 4);
        assert!(resync.changed[0].flags.seen);
        assert!(resync.changed[0].mod_seq.unwrap() > known.mod_seq);
        assert!(resync.mailbox.highest_mod_seq.unwrap() > known.mod_seq);

        // The server reports only expunges of uids the client holds.
        let held = QresyncState {
            known_uids: Some(3..=4),
            ..known.clone()
        };
        let resync = session.select_qresync("INBOX", &held).unwrap();
        assert_eq!(resync.vanished, one_range(3, 3));

        // A mailbox renumbered since is selected like a new one.
        server.renumber("INBOX", 9);
        let resync = session.select_qresync("INBOX", &known).unwrap();
        assert_eq!(resync.mailbox.uid_validity, 9);
        assert!(resync.vanished.is_empty() && resync.changed.is_empty());
        assert!(
            server.calls().iter().any(
                |call| matches!(call, Call::SelectQresync { remote, .. } if remote == "INBOX")
            )
        );
    }

    #[test]
    fn qresync_is_refused_when_the_server_does_not_offer_it() {
        let server = server_with(&["INBOX"], |features| features.condstore = true);
        let mut session = open(&server);
        let known = QresyncState {
            uid_validity: 1,
            mod_seq: 1,
            known_uids: None,
        };
        let error = session.select_qresync("INBOX", &known).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn move_reports_new_uids_only_with_uidplus() {
        let server = server_with(&["INBOX", "Archive"], |features| {
            features.uid_move = true;
            features.uidplus = true;
        });
        for subject in ["a", "b", "c"] {
            server.deliver("INBOX", subject, unseen());
        }
        server.deliver("Archive", "old", unseen());
        let mut session = open(&server);
        session.select("INBOX").unwrap();

        let mapping = session.move_messages(&[1, 3], "Archive").unwrap().unwrap();
        assert_eq!(mapping.uid_validity, 1);
        assert_eq!(mapping.pairs, [(1, 2), (3, 3)]);
        assert_eq!(uids(&server, "INBOX"), [2]);
        assert_eq!(uids(&server, "Archive"), [1, 2, 3]);

        server.offer(|features| {
            features.uid_move = false;
            features.uidplus = false;
        });
        assert!(session.move_messages(&[2], "Archive").unwrap().is_none());
        assert_eq!(uids(&server, "Archive"), [1, 2, 3, 4]);
    }

    #[test]
    fn a_move_without_uidplus_expunges_everything_marked_deleted() {
        let server = server_with(&["INBOX", "Archive"], |_| {});
        for subject in ["a", "b", "c"] {
            server.deliver("INBOX", subject, unseen());
        }
        server.mark_deleted("INBOX", 2);
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        session.move_messages(&[1], "Archive").unwrap();
        assert_eq!(uids(&server, "INBOX"), [3]);

        // With UID EXPUNGE only the moved messages go.
        let server = server_with(&["INBOX", "Archive"], |features| features.uidplus = true);
        for subject in ["a", "b", "c"] {
            server.deliver("INBOX", subject, unseen());
        }
        server.mark_deleted("INBOX", 2);
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        session.move_messages(&[1], "Archive").unwrap();
        assert_eq!(uids(&server, "INBOX"), [2, 3]);
    }

    #[test]
    fn moving_to_a_missing_mailbox_is_a_protocol_error_and_loses_nothing() {
        let server = server_with(&["INBOX"], |_| {});
        server.deliver("INBOX", "a", unseen());
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let error = session.move_messages(&[1], "Nowhere").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("TRYCREATE"), "{error}");
        assert_eq!(uids(&server, "INBOX"), [1]);
    }

    #[test]
    fn copies_keep_flags_and_keywords_and_the_original() {
        let server = server_with(&["INBOX", "Archive"], |features| features.uidplus = true);
        server.deliver("INBOX", "a", seen());
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let update = FlagUpdate {
            uid: 1,
            add_keywords: vec!["$Junk".to_owned()],
            ..FlagUpdate::default()
        };
        session.store_flags(&[update]).unwrap();
        let mapping = session.copy_messages(&[1], "Archive").unwrap().unwrap();
        assert_eq!(mapping.pairs, [(1, 1)]);
        assert_eq!(uids(&server, "INBOX"), [1]);
        assert_eq!(server.flags_of("Archive", 1), Some(seen()));
        assert_eq!(
            server.keywords_of("Archive", 1),
            Some(vec!["$Junk".to_owned()])
        );
    }

    #[test]
    fn store_changes_keywords_and_honors_unchanged_since() {
        let server = server_with(&["INBOX"], |features| features.condstore = true);
        server.deliver("INBOX", "a", unseen());
        let mut session = open(&server);
        let selected = session.select("INBOX").unwrap();
        let at = selected.highest_mod_seq.unwrap();

        let update = FlagUpdate {
            uid: 1,
            seen: Some(true),
            add_keywords: vec!["$Junk".to_owned(), "$label1".to_owned()],
            unchanged_since: Some(at),
            ..FlagUpdate::default()
        };
        assert!(
            session
                .store_flags(std::slice::from_ref(&update))
                .unwrap()
                .changed
                .is_empty()
        );
        assert_eq!(server.flags_of("INBOX", 1), Some(seen()));
        assert_eq!(
            server.keywords_of("INBOX", 1),
            Some(vec!["$Junk".to_owned(), "$label1".to_owned()])
        );

        // The message changed after `at`: the condition fails, nothing is stored.
        let again = FlagUpdate {
            seen: Some(false),
            add_keywords: Vec::new(),
            remove_keywords: vec!["$junk".to_owned()],
            ..update
        };
        assert_eq!(
            session
                .store_flags(std::slice::from_ref(&again))
                .unwrap()
                .changed,
            [1]
        );
        assert_eq!(server.flags_of("INBOX", 1), Some(seen()));

        // Without a condition it applies; keywords match in any case.
        let again = FlagUpdate {
            unchanged_since: None,
            ..again
        };
        assert!(session.store_flags(&[again]).unwrap().changed.is_empty());
        assert_eq!(server.flags_of("INBOX", 1), Some(unseen()));
        assert_eq!(
            server.keywords_of("INBOX", 1),
            Some(vec!["$label1".to_owned()])
        );
        assert!(server.calls().contains(&Call::Keywords {
            remote: "INBOX".to_owned(),
            uid: 1,
            add: vec!["$Junk".to_owned(), "$label1".to_owned()],
            remove: Vec::new(),
        }));
    }

    #[test]
    fn unchanged_since_means_nothing_without_condstore() {
        let server = server_with(&["INBOX"], |_| {});
        server.deliver("INBOX", "a", unseen());
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let update = FlagUpdate {
            uid: 1,
            seen: Some(true),
            unchanged_since: Some(0),
            ..FlagUpdate::default()
        };
        assert!(session.store_flags(&[update]).unwrap().changed.is_empty());
        assert_eq!(server.flags_of("INBOX", 1), Some(seen()));
    }

    #[test]
    fn append_returns_the_new_uid_only_with_uidplus_and_stores_what_was_given() {
        let server = server_with(&["Drafts"], |features| {
            features.uidplus = true;
            features.condstore = true;
        });
        let mut session = open(&server);
        let raw = b"Subject: Draft\r\n\r\nHello\r\n";
        let flags = MessageFlags {
            draft: true,
            ..seen()
        };
        let stored = session
            .append(
                "Drafts",
                raw,
                flags,
                &["$label1".to_owned()],
                Some(1_700_000_123),
            )
            .unwrap();
        assert_eq!(stored, Some((1, 1)));
        session.select("Drafts").unwrap();
        let listed = session.fetch_newest(10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].flags, flags);
        assert_eq!(listed[0].keywords, ["$label1"]);
        assert_eq!(listed[0].internal_date, Some(1_700_000_123));
        assert_eq!(listed[0].size, u32::try_from(raw.len()).unwrap());
        assert!(listed[0].mod_seq.is_some());
        assert_eq!(
            session.fetch_raw(1).unwrap().as_deref(),
            Some(raw.as_slice())
        );

        server.offer(|features| features.uidplus = false);
        assert_eq!(
            session
                .append("Drafts", raw, MessageFlags::default(), &[], None)
                .unwrap(),
            None
        );
        let error = session
            .append("Nowhere", raw, MessageFlags::default(), &[], None)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn older_pages_walk_back_from_the_oldest_known_uid() {
        let server = server_with(&["INBOX"], |_| {});
        for subject in ["a", "b", "c", "d", "e"] {
            server.deliver("INBOX", subject, unseen());
        }
        server.expunge("INBOX", 3);
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let page = |session: &mut Box<dyn MailSession>, before, count| -> Vec<Uid> {
            session
                .fetch_older(before, count)
                .unwrap()
                .iter()
                .map(|message| message.uid)
                .collect()
        };
        assert_eq!(page(&mut session, 5, 2), [2, 4]);
        assert_eq!(page(&mut session, 2, 10), [1]);
        assert!(page(&mut session, 1, 10).is_empty());
    }

    #[test]
    fn folders_are_created_renamed_subscribed_and_deleted() {
        let server = server_with(&["INBOX"], |_| {});
        let mut session = open(&server);
        assert_eq!(session.create("Work").unwrap(), "Work");
        assert_eq!(session.create("Work/Old").unwrap(), "Work/Old");
        let error = session.create("Work").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);

        assert_eq!(session.rename("Work", "Projects").unwrap(), "Projects");
        assert_eq!(
            server.mailbox_names(),
            ["INBOX", "Projects", "Projects/Old"]
        );
        let error = session.rename("Work", "Elsewhere").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);

        // A renamed folder has to be subscribed to anew.
        assert_eq!(server.is_subscribed("Projects"), Some(false));
        session.subscribe("Projects/Old").unwrap();
        let listing = session.list().unwrap();
        let subscribed: Vec<_> = listing
            .iter()
            .map(|mailbox| (mailbox.remote.as_str(), mailbox.subscribed))
            .collect();
        assert_eq!(
            subscribed,
            [
                ("INBOX", Some(true)),
                ("Projects", Some(false)),
                ("Projects/Old", Some(true))
            ]
        );
        assert_eq!(listing[2].path, ["Projects", "Old"]);
        assert_eq!(listing[2].delimiter, Some('/'));
        session.subscribe("Projects").unwrap();
        assert_eq!(server.is_subscribed("Projects"), Some(true));

        session.delete("Projects/Old").unwrap();
        assert_eq!(server.mailbox_names(), ["INBOX", "Projects"]);
        assert_eq!(
            session.delete("Projects/Old").unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            session.subscribe("Gone").unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            session.namespace().unwrap().personal,
            [Namespace {
                prefix: String::new(),
                delimiter: Some('/'),
            }]
        );
    }

    #[test]
    fn deleting_or_renaming_the_selected_mailbox_leaves_nothing_selected() {
        let server = server_with(&["INBOX", "Work"], |_| {});
        let mut session = open(&server);
        session.select("Work").unwrap();
        session.rename("Work", "Projects").unwrap();
        assert_eq!(
            session.fetch_newest(1).unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
        session.select("Projects").unwrap();
        session.delete("Projects").unwrap();
        assert_eq!(
            session.fetch_newest(1).unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
    }

    #[test]
    fn search_applies_every_criterion() {
        let server = server_with(&["INBOX"], |_| {});
        let raw = |from: &str, to: &str, subject: &str, body: &str| {
            format!("From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\n\r\n{body}\r\n").into_bytes()
        };
        server.deliver_raw(
            "INBOX",
            &raw(
                "Bob <bob@example.org>",
                "ada@example.com",
                "Invoice",
                "Pay by Friday",
            ),
            unseen(),
        );
        server.deliver_raw(
            "INBOX",
            &raw(
                "carol@example.net",
                "ada@example.com, dave@example.net",
                "Lunch",
                "Noon?",
            ),
            seen(),
        );
        let flagged = MessageFlags {
            flagged: true,
            ..unseen()
        };
        server.deliver_raw(
            "INBOX",
            &raw(
                "bob@example.org",
                "eve@example.net",
                "invoice again",
                "Pay now",
            ),
            flagged,
        );
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let mut search = |criteria: SearchCriteria| session.search(&criteria).unwrap();
        let text = |text: &str| SearchCriteria {
            text: Some(text.to_owned()),
            ..SearchCriteria::default()
        };
        assert_eq!(search(text("INVOICE")), [1, 3]);
        assert_eq!(search(text("noon")), [2]);
        assert_eq!(
            search(SearchCriteria {
                from: Some("bob".to_owned()),
                unread: Some(true),
                ..SearchCriteria::default()
            }),
            [1, 3]
        );
        assert_eq!(
            search(SearchCriteria {
                to: Some("dave".to_owned()),
                ..SearchCriteria::default()
            }),
            [2]
        );
        assert_eq!(
            search(SearchCriteria {
                body: Some("pay".to_owned()),
                flagged: Some(true),
                ..SearchCriteria::default()
            }),
            [3]
        );
        // Messages are dated 1_700_000_000 plus their uid: all on one day,
        // which is as finely as a server tells dates apart.
        let moment = 1_700_000_002;
        let two_days = 2 * 24 * 60 * 60;
        let mut since = |since| {
            search(SearchCriteria {
                since: Some(since),
                ..SearchCriteria::default()
            })
        };
        assert_eq!(since(moment), [1, 2, 3]);
        assert_eq!(since(moment + two_days), Vec::<Uid>::new());
        let mut before = |before| {
            search(SearchCriteria {
                before: Some(before),
                ..SearchCriteria::default()
            })
        };
        assert_eq!(before(moment), [1, 2, 3]);
        assert_eq!(before(moment - two_days), Vec::<Uid>::new());
        assert_eq!(
            search(SearchCriteria {
                subject: Some("lunch".to_owned()),
                unread: Some(true),
                ..SearchCriteria::default()
            }),
            Vec::<Uid>::new()
        );
    }

    #[test]
    fn structures_sections_and_attachments_follow_what_the_test_sets() {
        let server = server_with(&["INBOX"], |_| {});
        let plain = server.deliver("INBOX", "plain", unseen());
        let with_file = server.deliver("INBOX", "report", unseen());
        let multipart = BodyPart {
            section: String::new(),
            mime_type: "multipart/mixed".to_owned(),
            params: Vec::new(),
            disposition: None,
            content_id: None,
            encoding: PartEncoding::SevenBit,
            size: 0,
            parts: vec![
                BodyPart {
                    section: "1".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    ..attachment("1", "text/plain")
                },
                attachment("2", "application/pdf"),
            ],
        };
        let pdf = attachment("2", "application/pdf");
        server.set_structure(
            "INBOX",
            with_file,
            multipart.clone(),
            vec![("2".to_owned(), b"%PDF".to_vec())],
        );
        let mut session = open(&server);
        session.select("INBOX").unwrap();

        let listed = session.fetch_newest(10).unwrap();
        assert!(!listed[0].has_attachments);
        assert!(listed[1].has_attachments);
        assert_eq!(session.fetch_structure(with_file).unwrap(), Some(multipart));
        assert_eq!(session.fetch_structure(99).unwrap(), None);

        let body = session.fetch_structure(plain).unwrap().unwrap();
        assert_eq!(
            (body.section.as_str(), body.mime_type.as_str()),
            ("1", "text/plain")
        );
        let contents = session.fetch_sections(plain, &[&body]).unwrap();
        assert_eq!(contents, [Some(b"Body of plain\r\n".to_vec())]);
        let contents = session.fetch_sections(with_file, &[&pdf, &body]).unwrap();
        assert_eq!(contents, [Some(b"%PDF".to_vec()), None]);
        assert!(server.calls().contains(&Call::FetchSections {
            uid: with_file,
            sections: vec!["2".to_owned(), "1".to_owned()],
        }));

        let with_attachments = SearchCriteria {
            has_attachments: Some(true),
            ..SearchCriteria::default()
        };
        assert_eq!(session.search(&with_attachments).unwrap(), [with_file]);
    }

    #[test]
    fn gmail_fields_and_mod_sequences_appear_only_when_offered() {
        let server = server_with(&["INBOX"], |_| {});
        let uid = server.deliver("INBOX", "a", unseen());
        server.set_gmail("INBOX", uid, 4242, &["\\Inbox", "Receipts"]);
        let mut session = open(&server);
        session.select("INBOX").unwrap();
        let plain = session.fetch_newest(1).unwrap();
        assert_eq!(plain[0].gmail_thread, None);
        assert!(plain[0].gmail_labels.is_empty());
        assert_eq!(plain[0].mod_seq, None);

        server.offer(|features| {
            features.gmail = true;
            features.condstore = true;
        });
        let gmail = session.fetch_newest(1).unwrap();
        assert_eq!(gmail[0].gmail_thread, Some(4242));
        assert_eq!(gmail[0].gmail_labels, ["\\Inbox", "Receipts"]);
        assert!(gmail[0].mod_seq.is_some());
    }

    #[test]
    fn quota_needs_the_extension_and_an_existing_mailbox() {
        let server = server_with(&["INBOX"], |_| {});
        let mut session = open(&server);
        assert_eq!(
            session.quota_roots("INBOX").unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
        let storage = Quota {
            root: String::new(),
            resource: QuotaResource::Storage,
            used: 10 * 1024,
            limit: Some(512 * 1024),
        };
        server.offer(|features| features.quota = true);
        server.set_quotas(vec![storage.clone()]);
        assert_eq!(session.quota_roots("INBOX").unwrap()[0].quotas, [storage]);
        assert_eq!(
            session.quota_roots("Nowhere").unwrap_err().kind,
            RemoteErrorKind::Protocol
        );
    }

    #[test]
    fn notify_reports_each_changed_mailbox_once() {
        let server = server_with(&["INBOX", "Archive", "Other"], |features| {
            features.notify = true;
        });
        let mut session = open(&server);
        assert_eq!(
            session
                .wait_changes(Duration::from_millis(5))
                .unwrap_err()
                .kind,
            RemoteErrorKind::Protocol,
            "no NOTIFY was set"
        );
        session
            .notify(Some("INBOX"), &["Archive".to_owned()])
            .unwrap();
        assert_eq!(server.selected(), ["INBOX"]);
        assert!(
            session
                .wait_changes(Duration::from_millis(20))
                .unwrap()
                .is_empty()
        );

        server.deliver("Archive", "a", unseen());
        server.deliver("Other", "not watched", unseen());
        assert_eq!(
            session
                .wait_changes(Duration::from_secs(30))
                .unwrap()
                .mailboxes,
            ["Archive"]
        );
        assert!(
            session
                .wait_changes(Duration::from_millis(20))
                .unwrap()
                .is_empty()
        );

        server.deliver("INBOX", "b", unseen());
        server.set_flags("Archive", 1, seen());
        assert_eq!(
            session
                .wait_changes(Duration::from_secs(30))
                .unwrap()
                .mailboxes,
            ["INBOX", "Archive"]
        );
    }

    #[test]
    fn notify_reports_a_change_of_the_folder_tree_once() {
        let server = server_with(&["INBOX", "Archive"], |features| {
            features.notify = true;
        });
        let mut session = open(&server);
        session
            .notify(Some("INBOX"), &["Archive".to_owned()])
            .unwrap();
        assert!(
            session
                .wait_changes(Duration::from_millis(20))
                .unwrap()
                .is_empty()
        );

        server.add_mailbox("Projects", None);
        let news = session.wait_changes(Duration::from_secs(30)).unwrap();
        assert_eq!(
            news,
            Notified {
                mailboxes: Vec::new(),
                folders: true
            }
        );
        assert!(
            session
                .wait_changes(Duration::from_millis(20))
                .unwrap()
                .is_empty()
        );

        server.remove_mailbox("Projects");
        assert!(
            session
                .wait_changes(Duration::from_secs(30))
                .unwrap()
                .folders
        );
    }

    #[test]
    fn notify_is_refused_without_the_extension_and_ended_by_an_interrupt() {
        let server = server_with(&["INBOX"], |_| {});
        let mut session = open(&server);
        assert_eq!(
            session.notify(Some("INBOX"), &[]).unwrap_err().kind,
            RemoteErrorKind::Protocol
        );

        server.offer(|features| features.notify = true);
        session.notify(Some("INBOX"), &[]).unwrap();
        let interrupt = session.interrupter().unwrap();
        let waiter = std::thread::spawn(move || {
            let outcome = session.wait_changes(Duration::from_secs(30));
            outcome.unwrap_err().kind
        });
        server.wait_for_calls("the wait to begin", |calls| {
            calls.contains(&Call::WaitChanges)
        });
        interrupt.interrupt();
        assert_eq!(waiter.join().unwrap(), RemoteErrorKind::Unreachable);
    }

    #[test]
    fn bearer_tokens_sign_in_only_when_the_server_accepts_them() {
        let server = FakeServer::new(PASSWORD);
        let login = |token| Login {
            username: "ada@example.com",
            credential: Credential::Bearer(token),
        };
        let connector = server.connector();
        let endpoint = imap_settings().incoming;
        let error = connector
            .connect(&endpoint, &login("ya29.token"))
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        server.set_bearer("ya29.token");
        assert!(connector.connect(&endpoint, &login("ya29.token")).is_ok());
        let error = connector.connect(&endpoint, &login("stale")).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }

    #[test]
    fn expunge_removes_marked_messages_and_reports_them_to_idle_and_qresync() {
        let server = server_with(&["INBOX"], |features| {
            features.uidplus = true;
            features.qresync = true;
            features.condstore = true;
        });
        for subject in ["a", "b", "c"] {
            server.deliver("INBOX", subject, unseen());
        }
        server.mark_deleted("INBOX", 3);
        let mut session = open(&server);
        let selected = session.select("INBOX").unwrap();
        session.expunge(&[1]).unwrap();
        // UID EXPUNGE leaves other deleted messages alone.
        assert_eq!(uids(&server, "INBOX"), [2, 3]);
        let known = QresyncState {
            uid_validity: selected.uid_validity,
            mod_seq: selected.highest_mod_seq.unwrap(),
            known_uids: None,
        };
        let resync = session.select_qresync("INBOX", &known).unwrap();
        assert_eq!(resync.vanished, one_range(1, 1));

        server.offer(|features| features.uidplus = false);
        session.expunge(&[2]).unwrap();
        assert!(uids(&server, "INBOX").is_empty());
    }
}
