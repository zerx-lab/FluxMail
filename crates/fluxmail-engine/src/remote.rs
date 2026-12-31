//! What the engine needs from a mail server, independent of the library
//! that speaks IMAP. The host passes a [`Connector`]; tests pass a fake one.

use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{
    AclEntry, AclRights, Endpoint, MailboxColor, MailboxRights, MailboxRole, MessageFlags,
    QuotaLimit, QuotaRoot, SearchCriteria,
};

use crate::Login;

/// An IMAP UID: a message's number within one UIDVALIDITY of its mailbox.
pub type Uid = u32;

/// The destination UIDVALIDITY and the (source, destination) UID pairs
/// reported by an IMAP COPYUID response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyUid {
    pub uid_validity: u32,
    pub pairs: Vec<(Uid, Uid)>,
}

/// Opens logged-in sessions to IMAP servers.
pub trait Connector: Send + Sync {
    /// Connects to `server` (TLS or STARTTLS as it says) and logs in. Blocks
    /// for at most the implementation's own connect and read timeouts. A
    /// connector that cannot sign in with the kind of credential given
    /// (a bearer token at a server without XOAUTH2 or OAUTHBEARER) fails
    /// with [`RemoteErrorKind::Protocol`].
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError>;
}

/// One logged-in IMAP connection. Calls block on the network; a call that
/// fails with [`RemoteErrorKind::Unreachable`] leaves the session unusable.
///
/// Calls that act on messages (`fetch_*`, `search*`, `store_flags`,
/// `move_messages`, `copy_messages`, `expunge`) act on the selected mailbox:
/// [`select`](Self::select) or [`enter`](Self::enter) it first. A capability
/// the server lacks makes the call that needs it fail with
/// [`RemoteErrorKind::Protocol`], unless the call says it falls back.
pub trait MailSession: Send {
    /// What the server offers beyond IMAP4rev1, as announced after login.
    fn features(&self) -> SessionFeatures;

    /// Every mailbox on the server, with its status when the server answers
    /// LIST-STATUS (RFC 5819) in the same round trip, and whether the
    /// account subscribes to it.
    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError>;

    /// The namespaces of the account (RFC 2342). Servers without NAMESPACE
    /// answer one personal namespace with the hierarchy delimiter of the
    /// listing.
    fn namespace(&mut self) -> Result<Namespaces, RemoteError>;

    /// The status of a mailbox by its server name, without selecting it.
    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError>;

    /// Selects a mailbox (read-write, with CONDSTORE when the server has it)
    /// by its server name, always asking the server; later calls act on it.
    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError>;

    /// Selects a mailbox and asks the server what changed since the client
    /// last synchronized it (QRESYNC, RFC 7162): the uids expunged and the
    /// messages whose flags changed after `known.mod_seq`. A server that
    /// does not know `known.uid_validity` any more answers like
    /// [`select`](Self::select): the caller compares the UIDVALIDITY of
    /// [`QresyncSelect::mailbox`] with its own.
    fn select_qresync(
        &mut self,
        remote: &str,
        known: &QresyncState,
    ) -> Result<QresyncSelect, RemoteError>;

    /// Makes `remote` the selected mailbox, without a round trip when it is
    /// already, and returns its UIDVALIDITY: the one the last `SELECT` of it
    /// reported.
    fn enter(&mut self, remote: &str) -> Result<u32, RemoteError>;

    /// The newest `count` messages of the selected mailbox, uid ascending.
    fn fetch_newest(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError>;

    /// The messages of the selected mailbox whose uid is `from` or above,
    /// uid ascending. (IMAP answers `from:*` with the last message even when
    /// its uid is lower; implementations drop it.)
    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError>;

    /// Up to `count` messages of the selected mailbox with the highest uids
    /// below `before`, uid ascending: the next page of older mail.
    fn fetch_older(&mut self, before: Uid, count: u32) -> Result<Vec<RemoteMessage>, RemoteError>;

    /// The messages of the selected mailbox with these `uids` (any order),
    /// uid ascending; a uid the mailbox no longer holds is left out. How the
    /// engine stores what a server-side search found.
    fn fetch_uids(&mut self, uids: &[Uid]) -> Result<Vec<RemoteMessage>, RemoteError>;

    /// The flags and keywords of the selected mailbox's messages with uids
    /// in `uids` that are still on the server, uid ascending. With
    /// `changed_since` (a HIGHESTMODSEQ, CONDSTORE servers only) only
    /// messages whose flags changed after it are listed; otherwise a uid
    /// missing from the answer was expunged.
    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<FlagState>, RemoteError>;

    /// The uids in `uids` the selected mailbox still holds, ascending.
    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError>;

    /// The uids of the messages of the selected mailbox whose `Message-ID`
    /// header has this id (without angle brackets), ascending. One plain
    /// header search, unlike [`search_thread`](Self::search_thread).
    fn search_message_id(&mut self, message_id: &str) -> Result<Vec<Uid>, RemoteError>;

    /// The uids of the messages of the selected mailbox that are one of the
    /// messages with these `Message-ID`s (without angle brackets) or name
    /// one in their `References` or `In-Reply-To`, ascending.
    fn search_thread(&mut self, message_ids: &[String]) -> Result<Vec<Uid>, RemoteError>;

    /// The uids of the messages of the selected mailbox that match
    /// `criteria`, ascending. Text outside ASCII is sent as UTF-8; on Gmail
    /// the `text` criterion is Gmail's own search (`X-GM-RAW`).
    fn search(&mut self, criteria: &SearchCriteria) -> Result<Vec<Uid>, RemoteError>;

    /// The uids of the newest `count` messages of the selected mailbox that
    /// match `criteria`, ascending, without the server listing the others
    /// when it can avoid it: `ESEARCH` with `PARTIAL` (RFC 9394) when
    /// offered, else `SORT` by reverse date (RFC 5256), else the whole
    /// [`search`](Self::search) cut to its highest uids. "Newest" is the
    /// highest uids on the first and last paths, the latest dates on the
    /// second. A criterion the server cannot search for itself (attachments
    /// outside Gmail) takes the last path.
    fn search_newest(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
    ) -> Result<Vec<Uid>, RemoteError>;

    /// Like [Self::search_newest]. A session that pages the search checks
    /// whether the caller is still waiting before sending another command.
    /// The engine discards the answer once the caller stops waiting.
    fn search_newest_while(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<Uid>, RemoteError> {
        if !waiting() {
            return Ok(Vec::new());
        }
        self.search_newest(criteria, count)
    }

    /// The envelopes of the newest `count` messages of the selected mailbox
    /// that match `criteria`, uid ascending, in one round trip and without
    /// a uid list in either direction: the server saves the hits of a
    /// `PARTIAL` search (`SEARCHRES`, RFC 5182) and the `FETCH` names them
    /// by that. `None` when the session cannot chain them (the server
    /// lacks [`SessionFeatures::searchres`], [`SessionFeatures::partial`]
    /// or ESEARCH, or a criterion needs a filter the server cannot apply):
    /// nothing was sent, and [`search_newest`](Self::search_newest) with
    /// [`fetch_uids`](Self::fetch_uids) gets the same answer.
    fn search_fetch(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
    ) -> Result<Option<Vec<RemoteMessage>>, RemoteError>;

    /// The raw RFC 5322 bytes of a message of the selected mailbox, without
    /// marking it seen; `None` when it is gone.
    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError>;

    /// The MIME structure of a message of the selected mailbox (the
    /// `BODYSTRUCTURE`), without any content; `None` when it is gone.
    fn fetch_structure(&mut self, uid: Uid) -> Result<Option<BodyPart>, RemoteError>;

    /// [`fetch_structure`](Self::fetch_structure) of several messages in one
    /// round trip, in no particular order. A message that is gone, or whose
    /// structure cannot be read, is left out.
    fn fetch_structures(&mut self, uids: &[Uid]) -> Result<Vec<(Uid, BodyPart)>, RemoteError>;

    /// The decoded content of leaf `parts` of a message of the selected
    /// mailbox, in the order asked: the server decodes (BINARY, RFC 3516)
    /// when it can, otherwise the content is decoded here from the part's
    /// [`encoding`](BodyPart::encoding). `None` for a part the server did
    /// not return (the message is gone).
    fn fetch_sections(
        &mut self,
        uid: Uid,
        parts: &[&BodyPart],
    ) -> Result<Vec<Option<Vec<u8>>>, RemoteError>;

    /// At most `length` bytes from `offset` of the decoded content of the
    /// leaf `part` of a message of the selected mailbox; fewer, or none,
    /// when the content ends sooner. The server cuts the range itself
    /// (`BINARY.PEEK[part]<offset.length>`, RFC 3516) when it decodes the
    /// part's encoding or the encoding is the identity; otherwise the whole
    /// part is read, decoded here and cut. `None` when the message is gone.
    fn fetch_section_range(
        &mut self,
        uid: Uid,
        part: &BodyPart,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError>;

    /// Changes flags and keywords of messages of the selected mailbox.
    /// Messages needing the same change share one command, and a command the
    /// server refuses or puts off does not keep the others from going out.
    /// Returns what was not changed; an error is one that ends them all.
    fn store_flags(&mut self, updates: &[FlagUpdate]) -> Result<FlagsLeft, RemoteError>;

    /// Marks every message of the selected mailbox whose uid lies in `uids`
    /// read, in one command. It only adds the flag, so no `UNCHANGEDSINCE`
    /// condition (CONDSTORE) guards it: a message another client changed
    /// meanwhile cannot be overwritten.
    fn mark_seen(&mut self, uids: RangeInclusive<Uid>) -> Result<(), RemoteError>;

    /// Moves messages of the selected mailbox to mailbox `to` (a server
    /// name). Uses MOVE when offered, or COPY followed by UID EXPUNGE.
    /// When neither can target these messages exactly, refuses before
    /// copying. Returns the UID mapping when the server reports one.
    fn move_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError>;

    /// Copies messages of the selected mailbox to mailbox `to`. Returns the
    /// UID mapping when the server reports one.
    fn copy_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError>;

    /// Removes exactly these UIDs for good. Refuses before marking any
    /// message deleted when the server lacks targeted expunge.
    fn expunge(&mut self, uids: &[Uid]) -> Result<(), RemoteError>;

    /// Stores a message in mailbox `remote` (a server name) with `flags`,
    /// `keywords` and, when given, `internal_date` (seconds since the Unix
    /// epoch). Returns the `(UIDVALIDITY, uid)` of the stored message when
    /// the server reports it (UIDPLUS).
    fn append(
        &mut self,
        remote: &str,
        raw: &[u8],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError>;

    /// The largest message mailbox `remote` (a server name) takes
    /// (APPENDLIMIT, RFC 7889): the server's own limit, or the mailbox's
    /// when the server states limits per mailbox. `None` when there is no
    /// limit stated. [`append`](Self::append) and the calls like it refuse
    /// a larger message before sending any of it.
    fn append_limit(&mut self, remote: &str) -> Result<Option<u64>, RemoteError>;

    /// Stores `messages` in mailbox `remote` (a server name), in order: one
    /// `APPEND` when the server offers MULTIAPPEND, else one after the
    /// other. A message over the limit of [`append_limit`](Self::append_limit)
    /// is refused with [`RemoteErrorKind::Protocol`], before it is sent.
    fn append_many(
        &mut self,
        remote: &str,
        messages: &[AppendMessage<'_>],
    ) -> Result<Appended, RemoteError>;

    /// Replaces message `uid` of the selected mailbox with `message`,
    /// stored in mailbox `remote` (a server name): the server adds the new
    /// message and removes the old one in one step (REPLACE, RFC 8508).
    /// Returns the `(UIDVALIDITY, uid)` of the new message when the server
    /// reports it (UIDPLUS). Servers without REPLACE refuse it with
    /// [`RemoteErrorKind::Unsupported`]; the caller appends and deletes.
    fn replace(
        &mut self,
        uid: Uid,
        remote: &str,
        message: &AppendMessage<'_>,
    ) -> Result<Option<(u32, Uid)>, RemoteError>;

    /// Creates the mailbox `name`: its whole name, with the server's
    /// hierarchy delimiter between the levels, in UTF-8. Returns the name to
    /// send back to the server for it (modified UTF-7 unless the server
    /// takes UTF-8).
    fn create(&mut self, name: &str) -> Result<String, RemoteError>;

    /// Renames mailbox `remote` (a server name) to `name`, given like in
    /// [`create`](Self::create); returns the new server name.
    fn rename(&mut self, remote: &str, name: &str) -> Result<String, RemoteError>;

    /// Deletes mailbox `remote` (a server name) with its messages.
    fn delete(&mut self, remote: &str) -> Result<(), RemoteError>;

    /// Subscribes the account to mailbox `remote` (a server name).
    fn subscribe(&mut self, remote: &str) -> Result<(), RemoteError>;

    /// Ends the subscription to mailbox `remote` (a server name).
    fn unsubscribe(&mut self, remote: &str) -> Result<(), RemoteError>;

    /// The quota roots of mailbox `remote` (a server name) that the server
    /// reports, each once, with every limit it holds: those on the known
    /// resources (STORAGE, MESSAGE, MAILBOX, ANNOTATION-STORAGE; RFC 9208)
    /// and those on others. Servers without QUOTA refuse it with
    /// [`RemoteErrorKind::Protocol`].
    fn quota_roots(&mut self, remote: &str) -> Result<Vec<QuotaRoot>, RemoteError>;

    /// Sets the limits of quota root `root` to `limits`: each resource named
    /// there gets its limit, and one left out loses the one it had
    /// (`SETQUOTA`, RFC 9208). The command replaces all limits of a root, so
    /// the session sends those on resources
    /// [`QuotaResource`](fluxmail_proto::QuotaResource) does not name along
    /// as they are, and changes nothing when the server does not tell them.
    /// A server without QUOTA refuses with [`RemoteErrorKind::Unsupported`],
    /// one that does not let the account set limits with
    /// [`RemoteErrorKind::Denied`].
    fn set_quota(&mut self, _root: &str, _limits: &[QuotaLimit]) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "the server does not offer QUOTA",
        ))
    }

    /// Searches mailboxes `remotes` (server names) for `criteria` with one
    /// command, none of them selected (MULTISEARCH, RFC 7377): for each
    /// mailbox with hits, its UIDVALIDITY and its newest `count` hits, uid
    /// ascending. Mailboxes without hits are left out. `None` when the
    /// session cannot answer it that way (the server lacks
    /// [`SessionFeatures::multisearch`] or ESEARCH, or a criterion needs a
    /// filter that runs on each mailbox's hits): nothing was sent, and
    /// [`enter`](Self::enter) with [`search_newest`](Self::search_newest)
    /// gets the same answer.
    fn search_mailboxes(
        &mut self,
        _remotes: &[String],
        _criteria: &SearchCriteria,
        _count: u32,
    ) -> Result<Option<Vec<MailboxHits>>, RemoteError> {
        Ok(None)
    }

    /// Asks the server to report changes (NOTIFY, RFC 5465): in `selected`
    /// (which becomes the selected mailbox) as it happens, in each of
    /// `others` as a status, and, where the server has the events, in the
    /// folder tree (`MailboxName` and `SubscriptionChange`: a mailbox made,
    /// deleted, renamed, subscribed or unsubscribed). Replaces an earlier
    /// request; a session that uses it does not use [`idle`](Self::idle).
    /// Servers without NOTIFY refuse it with [`RemoteErrorKind::Protocol`].
    fn notify(&mut self, selected: Option<&str>, others: &[String]) -> Result<(), RemoteError>;

    /// Waits until the server reports a change after [`notify`](Self::notify)
    /// or `timeout` passes; nothing is reported when the timeout passed.
    /// Ended from outside by the [`interrupter`](Self::interrupter) like an
    /// IDLE.
    fn wait_changes(&mut self, timeout: Duration) -> Result<Notified, RemoteError>;

    /// Waits in IDLE (RFC 2177) on the selected mailbox until the server
    /// reports a change or `timeout` passes. Servers without IDLE refuse it
    /// with [`RemoteErrorKind::Protocol`].
    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError>;

    /// A handle that ends this session from another thread; `None` when the
    /// transport cannot be interrupted.
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;

    /// Creates the mailbox `name` like [`create`](Self::create) and, where
    /// the server takes it (CREATE-SPECIAL-USE, RFC 6154), marks it as the
    /// special-use mailbox of `role` (`\Sent`, `\Drafts`, `\Trash`, `\Junk`,
    /// `\Archive`) in the same command. A role without such an attribute
    /// makes a plain mailbox.
    fn create_special(&mut self, name: &str, _role: MailboxRole) -> Result<String, RemoteError> {
        self.create(name)
    }

    /// Sets the color of mailbox `remote` (a server name) as the account's
    /// own annotation of it (METADATA, RFC 5464), or removes it with
    /// `None`. Servers without METADATA refuse with
    /// [`RemoteErrorKind::Unsupported`].
    fn set_mailbox_color(
        &mut self,
        _remote: &str,
        _color: Option<&MailboxColor>,
    ) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "the server does not support mailbox colors",
        ))
    }

    /// The access control list of mailbox `remote` (a server name), as the
    /// server lists it (ACL, RFC 4314). Servers without ACL refuse with
    /// [`RemoteErrorKind::Unsupported`].
    fn acl(&mut self, _remote: &str) -> Result<Vec<AclEntry>, RemoteError> {
        Err(no_acl())
    }

    /// What the server lets `identifier` have in mailbox `remote`
    /// (`LISTRIGHTS`). Refused like [`acl`](Self::acl).
    fn list_rights(&mut self, _remote: &str, _identifier: &str) -> Result<AclRights, RemoteError> {
        Err(no_acl())
    }

    /// Gives `identifier` the rights `rights` in mailbox `remote` (`SETACL`;
    /// a leading `+` or `-` adds or removes just those). Refused like
    /// [`acl`](Self::acl).
    fn set_acl(
        &mut self,
        _remote: &str,
        _identifier: &str,
        _rights: &str,
    ) -> Result<(), RemoteError> {
        Err(no_acl())
    }

    /// Removes the entry of `identifier` from the access list of mailbox
    /// `remote` (`DELETEACL`). Refused like [`acl`](Self::acl).
    fn delete_acl(&mut self, _remote: &str, _identifier: &str) -> Result<(), RemoteError> {
        Err(no_acl())
    }

    /// Stores a message in mailbox `remote` that the server builds from
    /// `parts`: texts the client sends, and sections of messages the server
    /// already holds, which are not sent again (`APPEND ... CATENATE`, RFC
    /// 4469). Returns the `(UIDVALIDITY, uid)` of the stored message when
    /// the server reports it (UIDPLUS). Refused with
    /// [`RemoteErrorKind::Unsupported`] before anything is sent when the
    /// server lacks the capability ([`SessionFeatures::catenate`]).
    fn append_catenated(
        &mut self,
        _remote: &str,
        _parts: &[CatenatePart<'_>],
        _flags: MessageFlags,
        _keywords: &[String],
        _internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        Err(no_urlauth("CATENATE"))
    }

    /// Has the server authorize URLs of messages in this account (`GENURLAUTH`,
    /// RFC 4467): for each of `urls`, the URL with the access it names and
    /// the server's token, which gives whoever holds it that access to the
    /// content (what a submission server fetches for `BURL`, RFC 4468).
    /// The answers come in the order asked. Refused with
    /// [`RemoteErrorKind::Unsupported`] when the server lacks URLAUTH
    /// ([`SessionFeatures::urlauth`]) or the session does not know the
    /// account's user name.
    fn authorize_urls(
        &mut self,
        _urls: &[(MessageUrl<'_>, UrlAccess)],
    ) -> Result<Vec<String>, RemoteError> {
        Err(no_urlauth("URLAUTH"))
    }

    /// The content a URL authorized by [`authorize_urls`](Self::authorize_urls)
    /// names, as the server resolves it (`URLFETCH`, RFC 4467); `None` when
    /// the server cannot resolve it (expired, key reset, wrong access,
    /// stale UIDVALIDITY). Only an access that includes the signed-in user
    /// resolves.
    fn fetch_url(&mut self, _url: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        Err(no_urlauth("URLAUTH"))
    }

    /// Makes every URL authorized for mailbox `remote` (a server name), or
    /// for all the account's mailboxes with `None`, stop resolving
    /// (`RESETKEY`, RFC 4467): the server forgets the key the tokens were
    /// made with.
    fn reset_url_key(&mut self, _remote: Option<&str>) -> Result<(), RemoteError> {
        Err(no_urlauth("URLAUTH"))
    }

    /// Takes the texts the server said must be shown to the person (an
    /// `[ALERT]` response code, RFC 3501) since the last call, in the order
    /// received.
    fn take_alerts(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Ends the session politely; errors are of no interest any more.
    fn logout(&mut self);
}

/// Ends a session from outside: a call blocked on it, and every later one,
/// fails with [`RemoteErrorKind::Unreachable`] at once.
pub trait Interrupt: Send + Sync {
    fn interrupt(&self);
}

/// Extensions a session can use. Each is `true` when the server offered the
/// capability after login, except where it says the session enabled it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionFeatures {
    /// CONDSTORE (RFC 7162): mod-sequences and `CHANGEDSINCE`. QRESYNC
    /// implies it.
    pub condstore: bool,
    /// IDLE (RFC 2177).
    pub idle: bool,
    /// MOVE (RFC 6851).
    pub uid_move: bool,
    /// UIDPLUS (RFC 4315): `APPENDUID`, `COPYUID`, `UID EXPUNGE`.
    pub uidplus: bool,
    /// QRESYNC (RFC 7162), enabled by the session after login:
    /// [`MailSession::select_qresync`] works.
    pub qresync: bool,
    /// ESEARCH (RFC 4731): compact search answers.
    pub esearch: bool,
    /// LIST-EXTENDED (RFC 5258): `RETURN` options of `LIST`.
    pub list_extended: bool,
    /// LIST-STATUS (RFC 5819): statuses inside the mailbox list.
    pub list_status: bool,
    /// SPECIAL-USE (RFC 6154): mailbox roles.
    pub special_use: bool,
    /// NAMESPACE (RFC 2342).
    pub namespace: bool,
    /// COMPRESS=DEFLATE (RFC 4978), active: the session compresses the
    /// connection.
    pub compress: bool,
    /// NOTIFY (RFC 5465): [`MailSession::notify`] works.
    pub notify: bool,
    /// QUOTA (RFC 9208, 2087): [`MailSession::quota`] works.
    pub quota: bool,
    /// UTF8=ACCEPT (RFC 6855), enabled by the session: mailbox names and
    /// search text are UTF-8.
    pub utf8_accept: bool,
    /// BINARY (RFC 3516): the server decodes transfer encodings.
    pub binary: bool,
    /// Gmail's `X-GM-EXT-1`: thread ids, labels and `X-GM-RAW` search.
    pub gmail: bool,
    /// LITERAL+ (RFC 7888): messages are sent without waiting for the
    /// server's go-ahead.
    pub literal_plus: bool,
    /// LITERAL- (RFC 7888): messages and names up to 4096 bytes are sent
    /// without waiting for the server's go-ahead. LITERAL+ implies it.
    pub literal_minus: bool,
    /// UNSELECT (RFC 3691): the session leaves a mailbox without expunging.
    pub unselect: bool,
    /// STATUS=SIZE (RFC 8438): [`MailboxStatus::size`].
    pub status_size: bool,
    /// APPENDLIMIT (RFC 7889): the largest message the server takes into
    /// any mailbox. `None` when it names none, or names one per mailbox:
    /// [`MailSession::append_limit`] asks for that.
    pub max_upload: Option<u64>,
    /// MULTIAPPEND (RFC 3502): [`MailSession::append_many`] stores
    /// messages with one command.
    pub multiappend: bool,
    /// REPLACE (RFC 8508): [`MailSession::replace`] works.
    pub replace: bool,
    /// PREVIEW (RFC 8970): [`RemoteMessage::preview`] is filled.
    pub preview: bool,
    /// OBJECTID (RFC 8474): messages and threads have object ids
    /// (`EMAILID`, `THREADID`), which survive a move.
    pub objectid: bool,
    /// PARTIAL (RFC 9394): a search returns a window of its hits.
    pub partial: bool,
    /// SEARCHRES (RFC 5182): a search's hits can be saved and named in the
    /// next command.
    pub searchres: bool,
    /// SORT (RFC 5256): the server orders search hits.
    pub sort: bool,
    /// ACL (RFC 4314): [`RemoteMailbox::rights`] of shared folders are
    /// known.
    pub acl: bool,
    /// The server's access lists are those of RFC 2086, before RFC 4314
    /// split `c` and `d` into finer rights: it has ACL but no `RIGHTS=`.
    pub acl_rfc2086: bool,
    /// THREAD=REFERENCES (RFC 5256): the server threads a mailbox itself.
    pub thread: bool,
    /// ESORT (RFC 5267): `SORT` takes return options.
    pub esort: bool,
    /// CONTEXT=SORT (RFC 5267): sorted windows (`PARTIAL`) of a result.
    pub context_sort: bool,
    /// CATENATE (RFC 4469): a message is built on the server from parts
    /// of messages it already holds.
    pub catenate: bool,
    /// SAVEDATE (RFC 8514): when a message was saved to its mailbox
    /// ([`RemoteMessage::saved`]), and searches by it.
    pub savedate: bool,
    /// CREATE-SPECIAL-USE (RFC 6154): [`MailSession::create_special`] marks
    /// the mailbox it makes.
    pub create_special_use: bool,
    /// METADATA (RFC 5464): mailbox annotations, which carry the colors.
    pub metadata: bool,
    /// WITHIN (RFC 5032): a search takes ages (`OLDER`, `YOUNGER`) as they
    /// are.
    pub within: bool,
    /// SEARCH=FUZZY (RFC 6203): a search matches text approximately when
    /// asked to.
    pub fuzzy_search: bool,
    /// MULTISEARCH (RFC 7377): [`MailSession::search_mailboxes`] searches
    /// several mailboxes with one command.
    pub multisearch: bool,
    /// UIDONLY (RFC 9586), enabled by the session: the server numbers
    /// messages by uid alone, and the session never sends a message number.
    pub uidonly: bool,
    /// LIST-METADATA (RFC 9590): the mailbox list carries the colors.
    pub list_metadata: bool,
    /// LIST-MYRIGHTS (RFC 8440): the mailbox list carries the account's
    /// rights in each mailbox.
    pub list_myrights: bool,
    /// URLAUTH (RFC 4467): [`MailSession::authorize_urls`],
    /// [`fetch_url`](MailSession::fetch_url) and
    /// [`reset_url_key`](MailSession::reset_url_key) work.
    pub urlauth: bool,
}

/// How an [`MailSession::idle`] wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOutcome {
    /// The server reported new, expunged or changed messages.
    Changed,
    /// The timeout passed without news.
    TimedOut,
}

/// A mailbox as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMailbox {
    /// The name to send back to the server, exactly as listed.
    pub remote: String,
    /// The name decoded from IMAP's modified UTF-7 and split at the server's
    /// hierarchy delimiter, outermost first; never empty.
    pub path: Vec<String>,
    /// The hierarchy delimiter; `None` for a flat namespace.
    pub delimiter: Option<char>,
    /// From the server: `INBOX`, or a special-use attribute (RFC 6154,
    /// `\All` included). `None` leaves the engine to recognize it by name.
    pub role: Option<MailboxRole>,
    /// `false` for `\Noselect` / `\NonExistent` folders that only hold others.
    pub selectable: bool,
    /// Whether the account subscribes to it; `None` when the server did not
    /// tell (it refused `LSUB`): what is stored of a known mailbox stands
    /// then, and a new one counts as subscribed.
    pub subscribed: Option<bool>,
    /// Its status, when the listing carried it (LIST-STATUS).
    pub status: Option<MailboxStatus>,
    /// It lies in the namespace of another user's or a shared mailboxes
    /// (RFC 2342).
    pub shared: bool,
    /// What the account may do in it (`MYRIGHTS`, RFC 4314), asked of
    /// shared mailboxes when the server offers ACL; `None` when unknown.
    pub rights: Option<MailboxRights>,
    /// The mailbox's color as the account's own annotation has it
    /// (METADATA), when the server offers it and the mailbox has one.
    pub color: Option<MailboxColor>,
}

/// The namespaces of an account (RFC 2342).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Namespaces {
    /// The account's own mailboxes.
    pub personal: Vec<Namespace>,
    /// Mailboxes of other users it can reach.
    pub other_users: Vec<Namespace>,
    /// Mailboxes shared with it.
    pub shared: Vec<Namespace>,
}

/// One namespace: the prefix of its mailbox names and their hierarchy
/// delimiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Namespace {
    /// As the server sends it (modified UTF-7 unless the session enabled
    /// UTF8=ACCEPT); may be empty.
    pub prefix: String,
    /// `None` for a flat namespace.
    pub delimiter: Option<char>,
}

/// What `STATUS` reports of a mailbox: enough to tell whether it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxStatus {
    pub uid_validity: u32,
    /// The uid the next message will get; `None` when the server omits it.
    pub uid_next: Option<Uid>,
    /// Messages in the mailbox.
    pub exists: u32,
    /// Messages without `\Seen`.
    pub unseen: u32,
    /// HIGHESTMODSEQ, CONDSTORE servers only.
    pub highest_mod_seq: Option<u64>,
    /// `SIZE` (RFC 8438): the bytes of all its messages; `None` when the
    /// server does not report it.
    pub size: Option<u64>,
}

/// What selecting a mailbox reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectedMailbox {
    pub uid_validity: u32,
    /// Messages in the mailbox.
    pub exists: u32,
    /// The uid the next message will get; `None` when the server omits it.
    pub uid_next: Option<Uid>,
    /// HIGHESTMODSEQ, CONDSTORE servers only.
    pub highest_mod_seq: Option<u64>,
}

/// What a client knows of a mailbox when it resynchronizes it with
/// [`MailSession::select_qresync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QresyncState {
    /// The UIDVALIDITY the client's copy belongs to.
    pub uid_validity: u32,
    /// The HIGHESTMODSEQ the client's copy is current to.
    pub mod_seq: u64,
    /// The uids the client holds, to keep the server from listing expunged
    /// uids the client never had; `None` asks for all of them.
    pub known_uids: Option<RangeInclusive<Uid>>,
}

/// What [`MailSession::select_qresync`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QresyncSelect {
    pub mailbox: SelectedMailbox,
    /// The uids expunged since [`QresyncState::mod_seq`], as the server sent
    /// them (`VANISHED (EARLIER)`): sets of uids, which may be huge.
    pub vanished: Vec<RangeInclusive<Uid>>,
    /// The messages whose flags changed since [`QresyncState::mod_seq`].
    pub changed: Vec<FlagState>,
}

/// What a wait for NOTIFY news (RFC 5465) reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notified {
    /// The server names of the mailboxes whose messages changed, each once.
    pub mailboxes: Vec<String>,
    /// The folder tree changed: a mailbox was made, deleted, renamed,
    /// subscribed or unsubscribed. The mailbox list is out of date.
    pub folders: bool,
}

impl Notified {
    /// Whether the wait ended with nothing to report.
    pub fn is_empty(&self) -> bool {
        self.mailboxes.is_empty() && !self.folders
    }
}

/// The flags and keywords of one message as the server reports them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagState {
    pub uid: Uid,
    pub flags: MessageFlags,
    /// Every flag that is not one of the five system flags FluxMail shows
    /// (`$Junk`, `$label1`, ...), in the server's order; the others
    /// (`\Deleted`, `\Recent`) are left out.
    pub keywords: Vec<String>,
    /// The message's MODSEQ, when the answer carried it (CONDSTORE).
    pub mod_seq: Option<u64>,
}

/// What [`MailSession::store_flags`] did not change.
#[derive(Debug, Default)]
pub struct FlagsLeft {
    /// The messages that changed after their
    /// [`FlagUpdate::unchanged_since`] (CONDSTORE servers only; others
    /// ignore it).
    pub changed: Vec<Uid>,
    /// The messages of each command the server refused
    /// ([`RemoteError::is_refusal`]) or put off
    /// ([`RemoteErrorKind::Deferred`]), with its answer. Part of their
    /// change may have been made.
    pub failed: Vec<(Vec<Uid>, RemoteError)>,
}

/// A change to the flags and keywords of one message. `None` leaves a flag
/// as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagUpdate {
    pub uid: Uid,
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    pub draft: Option<bool>,
    /// `$Forwarded` (RFC 5550).
    pub forwarded: Option<bool>,
    /// Keywords to set; each must be an IMAP atom.
    pub add_keywords: Vec<String>,
    /// Keywords to clear.
    pub remove_keywords: Vec<String>,
    /// Apply the change only if the message did not change after this
    /// mod-sequence (`UNCHANGEDSINCE`, RFC 7162).
    pub unchanged_since: Option<u64>,
}

impl FlagUpdate {
    /// Sets `\Seen` and `\Flagged` of message `uid` to what `flags` say,
    /// leaving everything else of the message.
    pub fn seen_and_flagged(uid: Uid, flags: MessageFlags) -> Self {
        Self {
            uid,
            seen: Some(flags.seen),
            flagged: Some(flags.flagged),
            ..Self::default()
        }
    }
}

/// A message's envelope as the server reports it: what lists need, the
/// body left on the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteMessage {
    pub uid: Uid,
    pub flags: MessageFlags,
    /// Every flag that is not one of the five system flags FluxMail shows,
    /// as in [`FlagState::keywords`].
    pub keywords: Vec<String>,
    /// When the server received it, seconds since the Unix epoch.
    pub internal_date: Option<i64>,
    /// `RFC822.SIZE`.
    pub size: u32,
    /// Raw header lines holding `Date`, `From`, `To`, `Cc`, `Subject`,
    /// `Message-ID`, `In-Reply-To`, `References`, `Content-Type`,
    /// `List-Unsubscribe`, `List-Unsubscribe-Post`,
    /// `Disposition-Notification-To` and `Autocrypt`
    /// (`BODY.PEEK[HEADER.FIELDS (...)]`), for the engine to parse.
    pub header: Vec<u8>,
    /// Whether the message's structure holds an attachment.
    pub has_attachments: bool,
    /// The message's MODSEQ, CONDSTORE servers only.
    pub mod_seq: Option<u64>,
    /// Gmail's thread id (`X-GM-THRID`), Gmail only.
    pub gmail_thread: Option<u64>,
    /// Gmail's labels (`X-GM-LABELS`), Gmail only.
    pub gmail_labels: Vec<String>,
    /// The server's own preview of the body (`PREVIEW`, RFC 8970): a few
    /// words of its text, for lists. `None` when the server has no
    /// extension for it or had none ready.
    pub preview: Option<String>,
    /// The message's object id (`EMAILID`, RFC 8474): the same for the
    /// message wherever it lies in the account, and after a move.
    pub email_id: Option<String>,
    /// The object id of its thread (`THREADID`, RFC 8474).
    pub thread_id: Option<String>,
    /// When the server saved the message to its mailbox (`SAVEDATE`,
    /// RFC 8514), seconds since the Unix epoch.
    pub saved: Option<i64>,
}

fn no_acl() -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::Unsupported,
        "the server does not offer access control lists",
    )
}

fn no_urlauth(capability: &str) -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::Unsupported,
        format!("the server does not offer {capability}"),
    )
}

/// Where a message, or one section of it, lies on an IMAP server: what an
/// IMAP URL (RFC 5092) names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageUrl<'a> {
    /// The mailbox's name as the server lists it.
    pub mailbox: &'a str,
    /// The UIDVALIDITY the uid belongs to: the server finds the URL stale
    /// when it differs.
    pub uid_validity: u32,
    pub uid: Uid,
    /// The section as `BODY[section]` names it (`1.2`); `None` is the whole
    /// message.
    pub section: Option<&'a str>,
    /// `(offset, length)`: only these bytes of it.
    pub partial: Option<(u32, u32)>,
}

/// Who may resolve a URL a server authorizes (RFC 4467 section 3): the
/// signed-in user's own name goes with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlAccess {
    /// Any submission server the user has granted the submit role
    /// (`submit+<user>`): what `BURL` needs.
    Submit,
    /// Only a session signed in as the user (`user+<user>`).
    User,
}

/// One piece of a message that [`MailSession::append_catenated`] builds.
#[derive(Debug, Clone, Copy)]
pub enum CatenatePart<'a> {
    /// Bytes the client sends.
    Text(&'a [u8]),
    /// A section of a message the server holds, as it stores it
    /// (transfer-encoded).
    Url(MessageUrl<'a>),
}

/// A message to store on the server with [`MailSession::append_many`] or
/// [`MailSession::replace`].
#[derive(Debug, Clone, Copy)]
pub struct AppendMessage<'a> {
    /// The finished RFC 5322 message.
    pub raw: &'a [u8],
    pub flags: MessageFlags,
    /// Keywords besides the system flags.
    pub keywords: &'a [String],
    /// The date the server records as its arrival, seconds since the Unix
    /// epoch.
    pub internal_date: Option<i64>,
}

/// What [`MailSession::append_many`] stored.
#[derive(Debug)]
pub struct Appended {
    /// For each message stored, in the order given, its `(UIDVALIDITY,
    /// uid)` when the server reports it (UIDPLUS).
    pub stored: Vec<Option<(u32, Uid)>>,
    /// Why the messages after `stored` were not stored: a server with
    /// MULTIAPPEND stores all or none, one without it stores the messages
    /// before the one it refused.
    pub failure: Option<RemoteError>,
}

/// The hits of one mailbox of a [`MailSession::search_mailboxes`] search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxHits {
    /// The mailbox, by the server name the search was given.
    pub remote: String,
    /// Its UIDVALIDITY, which the uids belong to.
    pub uid_validity: u32,
    /// The newest hits, uid ascending.
    pub uids: Vec<Uid>,
}

/// The bytes of `data` from `offset` on, at most `length` of them; fewer
/// when `data` ends sooner, none when `offset` lies past its end. What a
/// range of a decoded part reads, for a server that cannot cut it itself.
pub fn cut(mut data: Vec<u8>, offset: u64, length: u64) -> Vec<u8> {
    let start = usize::try_from(offset).map_or(data.len(), |offset| offset.min(data.len()));
    let end = usize::try_from(length).map_or(data.len(), |length| {
        start.saturating_add(length).min(data.len())
    });
    data.truncate(end);
    data.drain(..start);
    data
}

/// One part of a message's MIME structure, with its IMAP section number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyPart {
    /// The IMAP section number (`1`, `2.1`); empty for the root of a
    /// multipart message, whose children are `1`, `2`, ... The only part of
    /// a single-part message is `1`.
    pub section: String,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// The `Content-Type` parameters (`charset`, `name`, `boundary`), names
    /// lowercase, values as the server sent them (RFC 2231 encodings and
    /// RFC 2047 words undecoded).
    pub params: Vec<(String, String)>,
    pub disposition: Option<Disposition>,
    /// The `Content-ID` without angle brackets.
    pub content_id: Option<String>,
    pub encoding: PartEncoding,
    /// The size of the encoded content in bytes; 0 for a multipart.
    pub size: u32,
    /// The parts of a multipart; for a `message/rfc822`, the structure of
    /// the message it holds (its own sections continue under this one's:
    /// `2.1`, `2.2`).
    pub parts: Vec<BodyPart>,
}

/// A part's `Content-Disposition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposition {
    /// `inline` or `attachment`, lowercase.
    pub kind: String,
    /// Its parameters (`filename`), as in [`BodyPart::params`].
    pub params: Vec<(String, String)>,
}

/// A part's `Content-Transfer-Encoding` (RFC 2045).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PartEncoding {
    /// `7bit`, and what a missing header means.
    #[default]
    SevenBit,
    EightBit,
    Binary,
    Base64,
    QuotedPrintable,
    /// Any other value: the content is taken as it is.
    Other,
}

impl BodyPart {
    /// The value of parameter `name` (lowercase), looking at the
    /// `Content-Type` first, then the `Content-Disposition`.
    pub fn param(&self, name: &str) -> Option<&str> {
        fn find<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
            params
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }
        find(&self.params, name).or_else(|| {
            self.disposition
                .as_ref()
                .and_then(|disposition| find(&disposition.params, name))
        })
    }

    /// The leaf parts under this one (itself, when it is one), in order.
    pub fn leaves(&self) -> Vec<&BodyPart> {
        let mut leaves = Vec::new();
        self.collect_leaves(&mut leaves);
        leaves
    }

    fn collect_leaves<'a>(&'a self, leaves: &mut Vec<&'a BodyPart>) {
        if self.parts.is_empty() {
            leaves.push(self);
        } else {
            for part in &self.parts {
                part.collect_leaves(leaves);
            }
        }
    }

    /// Whether a list should show a paperclip. An attached message is a
    /// file in its own right, even when its only child is plain text.
    /// Counted: parts marked `attachment`, and
    /// parts that are neither text, signatures, reports nor inline content
    /// of the HTML (`inline` with a content id). Not counted: the text
    /// bodies (`text/plain`, `text/html`, its AMP and watch forms, and
    /// `text/calendar` without a file name), OpenPGP and S/MIME signatures
    /// and encryption envelopes, and delivery reports.
    pub fn has_attachments(&self) -> bool {
        if self.parts.is_empty()
            || matches!(self.mime_type.as_str(), "message/rfc822" | "message/global")
        {
            self.is_attachment()
        } else {
            self.parts.iter().any(BodyPart::has_attachments)
        }
    }

    fn is_attachment(&self) -> bool {
        const SIGNATURES: [&str; 4] = [
            "application/pgp-signature",
            "application/pgp-encrypted",
            "application/pkcs7-signature",
            "application/x-pkcs7-signature",
        ];
        const REPORTS: [&str; 3] = [
            "message/delivery-status",
            "message/disposition-notification",
            "text/rfc822-headers",
        ];
        let mime_type = self.mime_type.as_str();
        if SIGNATURES.contains(&mime_type) || REPORTS.contains(&mime_type) {
            return false;
        }
        let kind = self
            .disposition
            .as_ref()
            .map(|disposition| disposition.kind.as_str());
        if kind == Some("attachment") {
            return true;
        }
        let named = self.param("filename").is_some()
            || self.param("filename*").is_some()
            || self.param("name").is_some();
        if kind == Some("inline") && self.content_id.is_some() && mime_type.starts_with("image/") {
            return false;
        }
        match mime_type {
            "text/plain" | "text/html" | "text/x-amp-html" | "text/watch-html"
            | "text/calendar" => named,
            _ => true,
        }
    }
}

/// Why talking to a mail server failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RemoteError {
    pub kind: RemoteErrorKind,
    /// Detail for logs and error states, in English.
    pub message: String,
    /// How long the server asked the client to wait before trying again
    /// (HTTP `Retry-After`, a throttling reply); `None` when it did not say.
    pub retry_after: Option<Duration>,
    /// The enhanced status code (RFC 3463, such as `5.1.1`) the server's
    /// refusal carried, when it gave one; `None` for a protocol that has
    /// none and for a refusal without one.
    pub status: Option<String>,
    /// Whether an [`Unreachable`](RemoteErrorKind::Unreachable) error is the
    /// server's own answer, that it failed (HTTP 5xx): the connection works,
    /// and the failure can be of the one thing asked for.
    pub answered: bool,
}

impl RemoteError {
    pub fn new(kind: RemoteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
            status: None,
            answered: false,
        }
    }

    /// The same error, as one the server answered with.
    #[must_use]
    pub const fn as_answer(mut self) -> Self {
        self.answered = true;
        self
    }

    /// Whether only what was asked for has to wait, and the rest can go on:
    /// the server put it off, or failed at it without asking for a pause.
    pub fn is_put_off(&self) -> bool {
        match self.kind {
            RemoteErrorKind::Deferred => true,
            RemoteErrorKind::Unreachable => self.answered && self.retry_after.is_none(),
            _ => false,
        }
    }

    /// The same error, carrying the server's enhanced status code.
    #[must_use]
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    /// The same error, carrying the server's requested wait.
    #[must_use]
    pub fn with_retry_after(mut self, wait: Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }

    /// Whether the server refused the request itself (as opposed to the
    /// connection or the login failing): retrying the same request will not
    /// help, and a change made here ahead of it is reverted.
    pub const fn is_refusal(&self) -> bool {
        matches!(
            self.kind,
            RemoteErrorKind::Protocol
                | RemoteErrorKind::Unsupported
                | RemoteErrorKind::InvalidInput
                | RemoteErrorKind::Denied
                | RemoteErrorKind::OverQuota
                | RemoteErrorKind::MailboxUnavailable
        )
    }
}

/// What a [`RemoteError`] means for the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteErrorKind {
    /// No connection: DNS, TCP, TLS (certificates included) or a timeout.
    /// Retrying later may help.
    Unreachable,
    /// The server's request rate limit refused the operation.
    RateLimited,
    /// The local request budget held the operation until quota replenishes.
    Paced,
    /// The server refused the login. Only new credentials help.
    Rejected,
    /// The server answered something unexpected or refused a command.
    Protocol,
    /// The server, or the protocol the account uses, cannot do what was
    /// asked at all (no QUOTA, no ManageSieve, folders that cannot be
    /// subscribed to). Neither retrying nor new credentials help.
    Unsupported,
    /// The server's certificate is not trusted, so nothing was sent. The
    /// message ends with the certificate's SHA-256, which a person pins (or
    /// whose authority they add) to trust the server. Only that helps.
    UntrustedCertificate,
    /// The server found something in the request wrong, such as an address
    /// it cannot deliver to; the message names it. Retrying the same
    /// request will not help, and no new credentials will either: the
    /// request has to change.
    InvalidInput,
    /// The server answered that it cannot take the request now (an SMTP
    /// 4yz reply, a greylisting): it did nothing, and the same request may
    /// be tried again later.
    Deferred,
    /// The server refused this request because the account lacks the right
    /// to it (IMAP NOPERM, an ACL): the login is fine and retrying will not
    /// help.
    Denied,
    /// The server's storage or sending limit is reached (IMAP OVERQUOTA,
    /// SMTP 552): retrying will not help until space is freed.
    OverQuota,
    /// The login is fine, but the mailbox the account opens with it is not
    /// among those it may open (any more): a JMAP account that was shared
    /// and no longer is. Only choosing another one helps.
    MailboxUnavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(mime_type: &str) -> BodyPart {
        BodyPart {
            section: String::from("1"),
            mime_type: mime_type.to_owned(),
            params: Vec::new(),
            disposition: None,
            content_id: None,
            encoding: PartEncoding::SevenBit,
            size: 10,
            parts: Vec::new(),
        }
    }

    fn named(mut part: BodyPart, kind: &str, file: &str) -> BodyPart {
        part.disposition = Some(Disposition {
            kind: kind.to_owned(),
            params: vec![(String::from("filename"), file.to_owned())],
        });
        part
    }

    fn multipart(mime_type: &str, parts: Vec<BodyPart>) -> BodyPart {
        BodyPart {
            section: String::new(),
            parts,
            ..part(mime_type)
        }
    }

    #[test]
    fn text_bodies_are_not_attachments() {
        let alternative = multipart(
            "multipart/alternative",
            vec![
                part("text/plain"),
                part("text/x-amp-html"),
                part("text/watch-html"),
                part("text/html"),
            ],
        );
        assert!(!alternative.has_attachments());
        assert!(!part("text/plain").has_attachments());
    }

    #[test]
    fn files_are_attachments_however_they_are_typed() {
        let with_pdf = multipart(
            "multipart/mixed",
            vec![part("text/plain"), part("application/pdf")],
        );
        assert!(with_pdf.has_attachments());
        let named_text = multipart(
            "multipart/mixed",
            vec![
                part("text/plain"),
                named(part("text/plain"), "attachment", "notes.txt"),
            ],
        );
        assert!(named_text.has_attachments());
        let forwarded = multipart(
            "multipart/mixed",
            vec![part("text/plain"), part("message/rfc822")],
        );
        assert!(forwarded.has_attachments());
    }

    #[test]
    fn inline_images_signatures_and_reports_are_not() {
        let mut logo = named(part("image/png"), "inline", "logo.png");
        logo.content_id = Some(String::from("logo@example.org"));
        let related = multipart("multipart/related", vec![part("text/html"), logo]);
        assert!(!related.has_attachments());

        let signed = multipart(
            "multipart/signed",
            vec![part("text/plain"), part("application/pgp-signature")],
        );
        assert!(!signed.has_attachments());
        let smime = multipart(
            "multipart/signed",
            vec![part("text/plain"), part("application/pkcs7-signature")],
        );
        assert!(!smime.has_attachments());
        let report = multipart(
            "multipart/report",
            vec![
                part("text/plain"),
                part("message/delivery-status"),
                part("text/rfc822-headers"),
            ],
        );
        assert!(!report.has_attachments());
    }

    #[test]
    fn parameters_come_from_the_type_then_the_disposition() {
        let mut file = named(part("application/pdf"), "attachment", "a.pdf");
        file.params
            .push((String::from("name"), String::from("b.pdf")));
        assert_eq!(file.param("name"), Some("b.pdf"));
        assert_eq!(file.param("filename"), Some("a.pdf"));
        assert_eq!(file.param("charset"), None);
    }

    #[test]
    fn leaves_are_listed_in_order() {
        let tree = multipart(
            "multipart/mixed",
            vec![
                multipart(
                    "multipart/alternative",
                    vec![part("text/plain"), part("text/html")],
                ),
                part("application/pdf"),
            ],
        );
        let types: Vec<&str> = tree
            .leaves()
            .into_iter()
            .map(|leaf| leaf.mime_type.as_str())
            .collect();
        assert_eq!(types, ["text/plain", "text/html", "application/pdf"]);
    }
}
