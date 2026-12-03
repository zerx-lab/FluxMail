//! What the engine needs from a POP3 server: one inbox, downloaded by
//! message number and tracked by the server's unique ids.

use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::Endpoint;

use crate::{Interrupt, Login, RemoteError};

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
    /// `UIDL` (RFC 1939). Always set: a server without it is refused at
    /// connect.
    pub uidl: bool,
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
