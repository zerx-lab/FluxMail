//! What the engine needs from a mail server, independent of the library
//! that speaks IMAP. The host passes a [`Connector`]; tests pass a fake one.

use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{Endpoint, MailboxRole, MessageFlags, Quota, SearchCriteria};

use crate::Login;

/// An IMAP UID: a message's number within one UIDVALIDITY of its mailbox.
pub type Uid = u32;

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

    /// The uids of the messages of the selected mailbox that match
    /// `criteria`, ascending. Text outside ASCII is sent as UTF-8; on Gmail
    /// the `text` criterion is Gmail's own search (`X-GM-RAW`).
    fn search(&mut self, criteria: &SearchCriteria) -> Result<Vec<Uid>, RemoteError>;

    /// The raw RFC 5322 bytes of a message of the selected mailbox, without
    /// marking it seen; `None` when it is gone.
    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError>;

    /// The MIME structure of a message of the selected mailbox (the
    /// `BODYSTRUCTURE`), without any content; `None` when it is gone.
    fn fetch_structure(&mut self, uid: Uid) -> Result<Option<BodyPart>, RemoteError>;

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

    /// Changes flags and keywords of messages of the selected mailbox.
    /// Messages needing the same change share one command. Returns the uids
    /// the server refused to change because they changed after their
    /// [`FlagUpdate::unchanged_since`] (CONDSTORE servers only; others
    /// ignore it).
    fn store_flags(&mut self, updates: &[FlagUpdate]) -> Result<Vec<Uid>, RemoteError>;

    /// Moves messages of the selected mailbox to mailbox `to` (a server
    /// name). Uses MOVE when offered, or COPY followed by UID EXPUNGE.
    /// When neither can target these messages exactly, refuses before
    /// copying. Returns the `(old uid, new uid)` pairs reported by the server.
    fn move_messages(&mut self, uids: &[Uid], to: &str) -> Result<Vec<(Uid, Uid)>, RemoteError>;

    /// Copies messages of the selected mailbox to mailbox `to`. Returns the
    /// `(old uid, new uid)` pairs the server reported (UIDPLUS).
    fn copy_messages(&mut self, uids: &[Uid], to: &str) -> Result<Vec<(Uid, Uid)>, RemoteError>;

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

    /// The quotas that apply to mailbox `remote` (a server name), with their
    /// roots (RFC 9208). Servers without QUOTA refuse it with
    /// [`RemoteErrorKind::Protocol`].
    fn quota(&mut self, remote: &str) -> Result<Vec<Quota>, RemoteError>;

    /// Asks the server to report changes (NOTIFY, RFC 5465): in `selected`
    /// (which becomes the selected mailbox) as it happens, in each of
    /// `others` as a status. Replaces an earlier request; a session that
    /// uses it does not use [`idle`](Self::idle). Servers without NOTIFY
    /// refuse it with [`RemoteErrorKind::Protocol`].
    fn notify(&mut self, selected: Option<&str>, others: &[String]) -> Result<(), RemoteError>;

    /// Waits until the server reports a change after [`notify`](Self::notify)
    /// or `timeout` passes. Returns the server names of the mailboxes that
    /// changed (none when the timeout passed), each once. Ended from outside
    /// by the [`interrupter`](Self::interrupter) like an IDLE.
    fn wait_changes(&mut self, timeout: Duration) -> Result<Vec<String>, RemoteError>;

    /// Waits in IDLE (RFC 2177) on the selected mailbox until the server
    /// reports a change or `timeout` passes. Servers without IDLE refuse it
    /// with [`RemoteErrorKind::Protocol`].
    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError>;

    /// A handle that ends this session from another thread; `None` when the
    /// transport cannot be interrupted.
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;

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
    /// Whether the account subscribes to it.
    pub subscribed: bool,
    /// Its status, when the listing carried it (LIST-STATUS).
    pub status: Option<MailboxStatus>,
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

    /// Whether a list should show a paperclip: some leaf is a file rather
    /// than the message's text. Counted: parts marked `attachment`, and
    /// parts that are neither text, signatures, reports nor inline content
    /// of the HTML (`inline` with a content id). Not counted: the text
    /// bodies (`text/plain`, `text/html` and `text/calendar` without a file
    /// name), OpenPGP and S/MIME signatures and encryption envelopes, and
    /// delivery reports.
    pub fn has_attachments(&self) -> bool {
        self.leaves().into_iter().any(BodyPart::is_attachment)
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
            "text/plain" | "text/html" | "text/calendar" => named,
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
}

impl RemoteError {
    pub fn new(kind: RemoteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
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
            RemoteErrorKind::Protocol | RemoteErrorKind::Unsupported
        )
    }
}

/// What a [`RemoteError`] means for the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteErrorKind {
    /// No connection: DNS, TCP, TLS (certificates included) or a timeout.
    /// Retrying later may help.
    Unreachable,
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
            vec![part("text/plain"), part("text/html")],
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
