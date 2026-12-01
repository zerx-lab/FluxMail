//! What the engine needs from a mail server, independent of the library
//! that speaks IMAP. The host passes a [`Connector`]; tests pass a fake one.

use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{Endpoint, MailboxRole, MessageFlags};

/// An IMAP UID: a message's number within one UIDVALIDITY of its mailbox.
pub type Uid = u32;

/// Opens logged-in sessions to IMAP servers.
pub trait Connector: Send + Sync {
    /// Connects to `server` (TLS or STARTTLS as it says) and logs in. Blocks
    /// for at most the implementation's own connect and read timeouts.
    fn connect(
        &self,
        server: &Endpoint,
        username: &str,
        password: &str,
    ) -> Result<Box<dyn MailSession>, RemoteError>;
}

/// One logged-in IMAP connection. Calls block on the network; a call that
/// fails with [`RemoteErrorKind::Unreachable`] leaves the session unusable.
pub trait MailSession: Send {
    /// What the server offers beyond IMAP4rev1, as announced after login.
    fn features(&self) -> SessionFeatures;

    /// Every mailbox on the server, with its status when the server answers
    /// LIST-STATUS (RFC 5819) in the same round trip.
    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError>;

    /// The status of a mailbox by its server name, without selecting it.
    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError>;

    /// Selects a mailbox (read-write, with CONDSTORE when the server has it)
    /// by its server name, always asking the server; later calls act on it.
    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError>;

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

    /// The flags of the selected mailbox's messages with uids in `uids` that
    /// are still on the server, uid ascending. With `changed_since` (a
    /// HIGHESTMODSEQ, CONDSTORE servers only) only messages whose flags
    /// changed after it are listed; otherwise a uid missing from the answer
    /// was expunged.
    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<(Uid, MessageFlags)>, RemoteError>;

    /// The uids in `uids` the selected mailbox still holds, ascending.
    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError>;

    /// The raw RFC 5322 bytes of a message of the selected mailbox, without
    /// marking it seen; `None` when it is gone.
    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError>;

    /// Sets `\Seen` and `\Flagged` of each message of the selected mailbox
    /// to its flags (adding or removing each), leaving their other flags.
    /// Messages needing the same change share one command.
    fn store_flags(&mut self, changes: &[(Uid, MessageFlags)]) -> Result<(), RemoteError>;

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

/// Extensions a session can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionFeatures {
    /// CONDSTORE (RFC 7162): mod-sequences and `CHANGEDSINCE`.
    pub condstore: bool,
    /// IDLE (RFC 2177).
    pub idle: bool,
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
    /// From the server: `INBOX`, or a special-use attribute (RFC 6154).
    /// `None` leaves the engine to recognize it by name.
    pub role: Option<MailboxRole>,
    /// `false` for `\Noselect` / `\NonExistent` folders that only hold others.
    pub selectable: bool,
    /// Its status, when the listing carried it (LIST-STATUS).
    pub status: Option<MailboxStatus>,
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

/// A message's envelope as the server reports it: what lists need, the
/// body left on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMessage {
    pub uid: Uid,
    pub flags: MessageFlags,
    /// When the server received it, seconds since the Unix epoch.
    pub internal_date: Option<i64>,
    /// `RFC822.SIZE`.
    pub size: u32,
    /// Raw header lines holding `Date`, `From`, `To` and `Subject`
    /// (`BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT)]`), for the engine
    /// to parse.
    pub header: Vec<u8>,
}

/// Why talking to a mail server failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RemoteError {
    pub kind: RemoteErrorKind,
    /// Detail for logs and error states, in English.
    pub message: String,
}

impl RemoteError {
    pub fn new(kind: RemoteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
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
}
