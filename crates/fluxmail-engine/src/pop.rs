//! What the engine needs from a POP3 server: one inbox, downloaded by
//! message number and tracked by the server's unique ids. Also how the
//! storage names a maildrop, and what a change of its address does to that.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{AccountId, Endpoint, MailboxId, Pop3Settings, ServerSettings};

use crate::{Error, Interrupt, Login, RemoteError, Storage, StorageError};

/// Opens logged-in sessions to POP3 servers.
pub trait PopConnector: Send + Sync {
    /// Connects to `server` (TLS or STLS as it says) and signs in. Blocks
    /// for at most the implementation's own connect and read timeouts.
    ///
    /// A server without `UIDL` (RFC 1939) is refused with
    /// [`RemoteErrorKind::Protocol`](crate::RemoteErrorKind::Protocol):
    /// without stable ids the engine cannot tell which messages it has
    /// already downloaded. A connector that cannot sign in with the kind of
    /// credential given fails the same way.
    ///
    /// A refused sign-in whose words leave open that it was not about the
    /// credentials (too many sign-ins, a busy server) is
    /// [`RemoteErrorKind::Rejected`](crate::RemoteErrorKind::Rejected) with
    /// the wait before trying them again.
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError>;
}

/// One signed-in POP3 connection (RFC 1939 transaction state). Message
/// numbers are valid for this session only; the unique id is what lasts.
/// A call that fails with [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable)
/// leaves the session unusable. Dropping a session without [`quit`](Self::quit)
/// forgets its deletions.
pub trait PopSession: Send {
    /// What the server offers beyond the basic commands.
    fn features(&self) -> PopFeatures;

    /// Every message in the inbox, ascending by number, with the unique id
    /// from `UIDL` and the size from `LIST`. Messages marked by
    /// [`delete`](Self::delete) in this session are not listed.
    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError>;

    /// Whether the last [`list`](Self::list) left a message out because the
    /// server gave no usable unique id for it. A stored id that the listing
    /// lacks may then still be in the maildrop.
    fn listing_is_partial(&self) -> bool {
        false
    }

    /// The header block of each message (`TOP n 0`), blank line included,
    /// in the order of `numbers`. Without [`PopFeatures::top`] the call
    /// fails with [`RemoteErrorKind::Protocol`](crate::RemoteErrorKind::Protocol).
    fn headers(&mut self, numbers: &[u32]) -> Result<Vec<(u32, Vec<u8>)>, RemoteError>;

    /// The raw RFC 5322 bytes of a message.
    fn retrieve(&mut self, number: u32) -> Result<Vec<u8>, RemoteError>;

    /// Marks messages for deletion. The server removes them when the session
    /// ends with [`quit`](Self::quit). When the call fails, nothing is
    /// marked any more: the session has reset (`RSET`) the marks of the
    /// messages that were accepted, so a [`quit`](Self::quit) after the
    /// failure removes nothing.
    fn delete(&mut self, numbers: &[u32]) -> Result<(), RemoteError>;

    /// Ends the session (RFC 1939 update state): the server removes the
    /// messages marked by [`delete`](Self::delete). The session is unusable
    /// afterwards. When the call fails with
    /// [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable),
    /// the server may or may not have removed them.
    fn quit(&mut self) -> Result<(), RemoteError>;

    /// A handle that ends this session from another thread; `None` when the
    /// transport cannot be interrupted.
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;
}

/// What a [`PopSession`]'s server offers, as announced after sign-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PopFeatures {
    /// `PIPELINING` (RFC 2449): [`PopSession::headers`], [`PopSession::delete`]
    /// and [`PopSession::list`] send their commands in one batch.
    pub pipelining: bool,
    /// `TOP` (RFC 1939): [`PopSession::headers`] works.
    pub top: bool,
    /// `LOGIN-DELAY` (RFC 2449): the least time the server wants between two
    /// sign-ins of this account. A poll more often than this is refused.
    pub login_delay: Option<Duration>,
    /// `EXPIRE` (RFC 2449): how long the server keeps messages.
    pub expire: Option<PopExpire>,
}

/// How long a server keeps a message, as it announces with `EXPIRE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopExpire {
    /// `EXPIRE NEVER`: messages stay until deleted.
    Never,
    /// `EXPIRE n`: the server deletes a message `n` days after it arrived.
    /// `Days(0)` means a message may not stay on the server after it is
    /// retrieved.
    Days(u32),
}

/// A maildrop that is reached another way than before (see
/// [`Storage::move_maildrop`]): what is stored under its old name goes on
/// under the new one, or its messages would be downloaded a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaildropRename {
    /// The prefix its UIDLs and remote ids have in the storage.
    pub from: String,
    /// The prefix they get.
    pub to: String,
    /// The mailbox whose sync state names the maildrop, with its new state.
    pub sync_state: Option<(MailboxId, String)>,
}

/// UIDLs belong to one maildrop. A new server or username can assign the
/// same UIDL to unrelated bytes, so neither deduplication nor DELE can use it.
pub(crate) fn maildrop_prefix(settings: &Pop3Settings) -> String {
    let host = settings.incoming.host.to_ascii_lowercase();
    let username = &settings.username;
    format!(
        "{}:{host}:{}:{}:{username}:",
        host.len(),
        settings.incoming.port,
        username.len(),
    )
}

/// What the change from `previous` to `next` renames: the port is part of a
/// maildrop's name, but the same user on the same host has the same maildrop
/// on another port. `None` when the name stays or the maildrop is another.
pub(crate) fn maildrop_rename(
    storage: &dyn Storage,
    account: AccountId,
    previous: &ServerSettings,
    next: &ServerSettings,
) -> Result<Option<MaildropRename>, Error> {
    let (ServerSettings::Pop3(previous), ServerSettings::Pop3(next)) = (previous, next) else {
        return Ok(None);
    };
    if !previous
        .incoming
        .host
        .eq_ignore_ascii_case(&next.incoming.host)
        || previous.username != next.username
        || previous.incoming.port == next.incoming.port
    {
        return Ok(None);
    }
    let (from, to) = (maildrop_prefix(previous), maildrop_prefix(next));
    let mut sync_state = None;
    for row in storage.mailboxes(Some(account))? {
        if let Some(mut history) = History::read(row.sync_state.as_deref())?
            && history.maildrop == from
        {
            history.maildrop.clone_from(&to);
            sync_state = Some((row.mailbox.id, history.sync_state()?));
        }
    }
    Ok(Some(MaildropRename {
        from,
        to,
        sync_state,
    }))
}

/// Marks a [`History`] among the sync states.
const HISTORY: &str = "pop3:";

/// What an inbox's sync state keeps about its maildrop: the initial
/// snapshot's deferred history and outstanding first-page downloads, neither
/// of which is news, and what has gone wrong with it. Keep this independent
/// of the download ledger: a search can load isolated old messages, and
/// retention can remove every downloaded UIDL from the next snapshot.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct History {
    /// The [prefix](maildrop_prefix) of the maildrop it is about.
    pub(crate) maildrop: String,
    pub(crate) deferred: HashSet<String>,
    pub(crate) initial: HashSet<String>,
    /// The messages whose download ended the connection, by UIDL.
    #[serde(default)]
    pub(crate) stalled: HashMap<String, Stall>,
    /// Since when (Unix seconds) sign-ins have been refused in words that
    /// may not be about the password, with none taken in between.
    #[serde(default)]
    pub(crate) refused_since: Option<i64>,
    /// When the last of those refusals came.
    #[serde(default)]
    pub(crate) refused_at: Option<i64>,
    /// Whether the last sync ended with the connection, over a message tried
    /// again: what it was to delete on the server comes before another try.
    #[serde(default)]
    pub(crate) unsettled: bool,
}

/// How the downloads of one message have failed.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stall {
    /// How many in a row ended the connection.
    pub(crate) failures: u32,
    /// When the last one did (Unix seconds).
    pub(crate) at: i64,
}

impl History {
    /// The history an inbox's sync state holds, if it holds one.
    pub(crate) fn read(state: Option<&str>) -> Result<Option<Self>, StorageError> {
        state
            .and_then(|state| state.strip_prefix(HISTORY))
            .map(|encoded| serde_json::from_str(encoded).map_err(StorageError::backend))
            .transpose()
    }

    /// The sync state that holds this history.
    pub(crate) fn sync_state(&self) -> Result<String, StorageError> {
        let state = serde_json::to_string(self).map_err(StorageError::backend)?;
        Ok(format!("{HISTORY}{state}"))
    }
}

/// A message in the inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopEntry {
    /// Its number in this session, from 1.
    pub number: u32,
    /// The server's unique id for it (`UIDL`): the same in every session for
    /// as long as the message stays.
    pub uid: String,
    /// Its size in octets (`LIST`).
    pub size: u32,
}
