//! ManageSieve sessions kept between operations, so that a burst of them (a
//! person editing rules, saving, reading the scripts again) signs in once.
//!
//! A kept session may have been dropped by the server in the meantime, which
//! nothing here sees until it is used again. So a session is probed with
//! `NOOP` (RFC 5804) before it is reused, and signed in again when the probe
//! fails. A server that predates RFC 5804 has no `NOOP` to probe with: its
//! sessions are never kept.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use fluxmail_proto::{AccountId, Endpoint};

use crate::SieveSession;

/// How long, in seconds, a session waits for the next operation before it is
/// signed in again instead: servers close idle connections after some
/// minutes, and the probe only catches the ones that did.
const KEEP_FOR: i64 = 60;

struct Idle {
    session: Box<dyn SieveSession>,
    server: Endpoint,
    username: String,
    /// When the session finished its last operation, in Unix seconds.
    since: i64,
}

/// The session each account's last operation left, if it kept one.
#[derive(Default)]
pub(crate) struct Pool(Mutex<HashMap<AccountId, Idle>>);

impl Pool {
    /// The session kept for the account, when it is signed in to `server` as
    /// `username` and was left no more than a minute before `now`. Not yet
    /// probed: see [`probed`](Self::probed).
    fn take(
        &self,
        account: AccountId,
        server: &Endpoint,
        username: &str,
        now: i64,
    ) -> Option<Box<dyn SieveSession>> {
        let idle = self.entries().remove(&account)?;
        if idle.server == *server
            && idle.username == username
            && now.saturating_sub(idle.since) <= KEEP_FOR
        {
            Some(idle.session)
        } else {
            let mut session = idle.session;
            session.logout();
            None
        }
    }

    /// The session kept for the account (see [`take`](Self::take)), alive: a
    /// session that does not answer `NOOP` is signed out and not returned.
    pub(crate) fn probed(
        &self,
        account: AccountId,
        server: &Endpoint,
        username: &str,
        now: i64,
    ) -> Option<Box<dyn SieveSession>> {
        let mut session = self.take(account, server, username, now)?;
        match session.noop() {
            Ok(()) => Some(session),
            Err(error) => {
                log::debug!("account {account}: the kept ManageSieve session is gone: {error}");
                session.logout();
                None
            }
        }
    }

    /// Keeps `session`, which finished an operation at `now`, for the
    /// account's next one; a session kept before is signed out.
    pub(crate) fn keep(
        &self,
        account: AccountId,
        server: Endpoint,
        username: String,
        session: Box<dyn SieveSession>,
        now: i64,
    ) {
        let replaced = self.entries().insert(
            account,
            Idle {
                session,
                server,
                username,
                since: now,
            },
        );
        if let Some(mut earlier) = replaced {
            earlier.session.logout();
        }
    }

    /// Lets go of the account's session: its servers changed or it is gone.
    /// The connection closes without a goodbye, which a caller holding the
    /// storage lock cannot afford to wait for.
    pub(crate) fn forget(&self, account: AccountId) {
        self.entries().remove(&account);
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<AccountId, Idle>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
