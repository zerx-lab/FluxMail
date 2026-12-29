//! What the engine needs from a ManageSieve server (RFC 5804): the account's
//! Sieve filter scripts. The host passes a [`SieveConnector`]; tests pass a
//! fake one.

use std::sync::Arc;

use fluxmail_proto::Endpoint;

use crate::{Interrupt, Login, RemoteError};

/// Opens logged-in sessions to ManageSieve servers.
pub trait SieveConnector: Send + Sync {
    /// Connects to `server` (TLS or STARTTLS as it says) and signs in with
    /// `login`. Blocks for at most the implementation's own connect and
    /// read timeouts. A server that offers no way to sign in with the kind
    /// of credential given fails with [`RemoteErrorKind::Protocol`]; one that
    /// refuses the credential, with [`RemoteErrorKind::Rejected`].
    ///
    /// [`RemoteErrorKind::Protocol`]: crate::RemoteErrorKind::Protocol
    /// [`RemoteErrorKind::Rejected`]: crate::RemoteErrorKind::Rejected
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError>;
}

/// One logged-in ManageSieve connection. Calls block on the network; a call
/// that fails with [`RemoteErrorKind::Unreachable`] leaves the session
/// unusable. A command the server refuses (`NO`) fails with
/// [`RemoteErrorKind::Protocol`] carrying the server's message and leaves the
/// session usable.
///
/// [`RemoteErrorKind::Unreachable`]: crate::RemoteErrorKind::Unreachable
/// [`RemoteErrorKind::Protocol`]: crate::RemoteErrorKind::Protocol
pub trait SieveSession: Send {
    /// The scripts on the server, in its order, each with whether it is the
    /// active one. At most one is.
    fn list(&mut self) -> Result<Vec<(String, bool)>, RemoteError>;

    /// The text of script `name`.
    fn get(&mut self, name: &str) -> Result<String, RemoteError>;

    /// Has the server validate `content` without storing it. A script it
    /// refuses fails with [`RemoteErrorKind::InvalidInput`] carrying the
    /// server's message, which names the offending lines. A server that
    /// predates `CHECKSCRIPT` (no `VERSION` capability) fails with
    /// [`RemoteErrorKind::Unsupported`]: storing the script is then the only
    /// way to have it validated. A script the server takes but warns about
    /// (`WARNINGS`) returns the warnings, one per line of the server's
    /// message; empty when there are none.
    ///
    /// [`RemoteErrorKind::InvalidInput`]: crate::RemoteErrorKind::InvalidInput
    /// [`RemoteErrorKind::Unsupported`]: crate::RemoteErrorKind::Unsupported
    fn check(&mut self, content: &str) -> Result<Vec<String>, RemoteError>;

    /// Asks whether the server has room for script `name` of `size` bytes
    /// (`HAVESPACE`), so that a full quota costs no upload. A server that
    /// is out of room fails with [`RemoteErrorKind::OverQuota`]; one that
    /// does not know the command, with [`RemoteErrorKind::Unsupported`]:
    /// storing the script is then the only way to find out.
    ///
    /// [`RemoteErrorKind::OverQuota`]: crate::RemoteErrorKind::OverQuota
    /// [`RemoteErrorKind::Unsupported`]: crate::RemoteErrorKind::Unsupported
    fn have_space(&mut self, name: &str, size: usize) -> Result<(), RemoteError>;

    /// Stores `content` as script `name`, replacing the script of that name.
    /// Which script is active does not change, unless this replaces the
    /// active one. A script the server refuses is not stored and fails with
    /// [`RemoteErrorKind::Protocol`] carrying the server's message (a
    /// full quota with [`RemoteErrorKind::OverQuota`], a server that cannot
    /// take it now with [`RemoteErrorKind::Deferred`]). Asks for no room:
    /// see [`have_space`](Self::have_space). A script the server stores but
    /// warns about returns the warnings, as [`check`](Self::check) does.
    ///
    /// [`RemoteErrorKind::Protocol`]: crate::RemoteErrorKind::Protocol
    /// [`RemoteErrorKind::OverQuota`]: crate::RemoteErrorKind::OverQuota
    /// [`RemoteErrorKind::Deferred`]: crate::RemoteErrorKind::Deferred
    fn put(&mut self, name: &str, content: &str) -> Result<Vec<String>, RemoteError>;

    /// Deletes script `name`. Servers refuse to delete the active script:
    /// [`activate(None)`](Self::activate) first.
    fn delete(&mut self, name: &str) -> Result<(), RemoteError>;

    /// Renames script `from` to `to`; the script stays active if it was. Fails
    /// when `from` does not exist or `to` does.
    fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError>;

    /// Makes script `name` the active one, or with `None` leaves none active.
    fn activate(&mut self, name: Option<&str>) -> Result<(), RemoteError>;

    /// What the server announced about itself when the session signed in:
    /// the Sieve extensions it supports, among others. Answered from the
    /// session's memory, without a round trip.
    fn capabilities(&self) -> &SieveCapabilities;

    /// Ends the session from another thread: a call blocked on it, and every
    /// later one, fails with [`RemoteErrorKind::Unreachable`] at once.
    ///
    /// [`RemoteErrorKind::Unreachable`]: crate::RemoteErrorKind::Unreachable
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;

    /// Takes the session back to the state before sign-in (`UNAUTHENTICATE`,
    /// RFC 5804 section 2.14), so that the connection can sign in as another
    /// user; no script command works until it does. A server that does not
    /// announce the command fails with [`RemoteErrorKind::Unsupported`].
    ///
    /// [`RemoteErrorKind::Unsupported`]: crate::RemoteErrorKind::Unsupported
    fn unauthenticate(&mut self) -> Result<(), RemoteError>;

    /// Asks the server whether it is still there (`NOOP`, RFC 5804): a
    /// session that sat idle may have been dropped by the server, and the
    /// answer says so before a script command is lost to it. A server that
    /// predates RFC 5804 (no `VERSION` capability) fails with
    /// [`RemoteErrorKind::Unsupported`]: there is nothing to ask, and the
    /// next script command finds out.
    ///
    /// [`RemoteErrorKind::Unsupported`]: crate::RemoteErrorKind::Unsupported
    fn noop(&mut self) -> Result<(), RemoteError>;

    /// Says goodbye to the server and closes the connection. Never fails; the
    /// session is unusable afterwards.
    fn logout(&mut self);
}

/// What a ManageSieve server announces about itself (RFC 5804 section 1.7)
/// beyond how to sign in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SieveCapabilities {
    /// `IMPLEMENTATION`: the server's name and version.
    pub implementation: Option<String>,
    /// `SIEVE`: the Sieve extensions the server supports (`fileinto`,
    /// `vacation`, `comparator-i;unicode-casemap`), as it names them.
    pub extensions: Vec<String>,
    /// `MAXREDIRECTS`: the most `redirect` actions one script run may take.
    pub max_redirects: Option<u32>,
    /// `NOTIFY`: the notification method URI schemes the `enotify`
    /// extension takes.
    pub notify: Vec<String>,
    /// `OWNER`: the user the server signed in as.
    pub owner: Option<String>,
    /// `LANGUAGE`: the language of the server's messages (RFC 5646).
    pub language: Option<String>,
    /// `VERSION`: the ManageSieve version; servers that predate RFC 5804
    /// announce none and lack `CHECKSCRIPT`, `RENAMESCRIPT` and `NOOP`.
    pub version: Option<String>,
}

impl SieveCapabilities {
    /// Whether the server supports Sieve extension `name`. Extension names
    /// are matched without regard to letter case.
    pub fn supports(&self, name: &str) -> bool {
        self.extensions
            .iter()
            .any(|extension| extension.eq_ignore_ascii_case(name))
    }

    /// Whether `mailboxexists` takes a folder's name in the form `fileinto`
    /// does. Cyrus 3.0 converts it for `fileinto` alone, so that what the
    /// test finds is not where the action files.
    pub(crate) fn tests_mailbox_names(&self) -> bool {
        self.supports("mailbox")
            && !self.implementation.as_deref().is_some_and(|name| {
                name.contains("Cyrus")
                    && name
                        .split_ascii_whitespace()
                        .any(|word| word.trim_start_matches('v').starts_with("3.0."))
            })
    }

    /// Whether a script can notify through `method` (a URI scheme such as
    /// `mailto`): the server runs the `enotify` extension and, when it
    /// announces the methods it takes, lists this one.
    pub fn notifies(&self, method: &str) -> bool {
        self.supports("enotify")
            && (self.notify.is_empty()
                || self
                    .notify
                    .iter()
                    .any(|scheme| scheme.eq_ignore_ascii_case(method)))
    }
}
