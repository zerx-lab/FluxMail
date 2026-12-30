//! The listener thread: one per account whose server can push, running the
//! driver's [`Listen`] function on a connection of its own, which asks the
//! account's sync worker to sync a mailbox as soon as the server reports a
//! change.
//!
//! It is a hint, never the only way mail arrives: the worker's rounds
//! still sync the inbox with everything else, so a listener that fails,
//! gives up or never starts costs latency, not mail.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use fluxmail_proto::AccountId;

use crate::driver::Listen;
use crate::retry;
use crate::shared::{Ctx, Shared, Signals};
use crate::{Error, Interrupt, RemoteErrorKind};

/// Ends one listener thread, even while it waits on the server.
pub(crate) struct IdleStop {
    state: Mutex<StopState>,
    stopped: Condvar,
}

struct StopState {
    stopped: bool,
    /// A wait for news held on the current connection.
    held: bool,
    /// The listener's connection while it has one: stopping interrupts it.
    connection: Option<Arc<dyn Interrupt>>,
    /// Listeners that end with this one, for as long as someone runs them.
    linked: Vec<Weak<IdleStop>>,
}

impl IdleStop {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(StopState {
                stopped: false,
                held: false,
                connection: None,
                linked: Vec::new(),
            }),
            stopped: Condvar::new(),
        }
    }

    // The state stays valid whatever panicked while it was held.
    fn state(&self) -> MutexGuard<'_, StopState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the listener: interrupts the call it is blocked in and wakes
    /// its pauses. Idempotent.
    pub(crate) fn stop(&self) {
        let (connection, linked) = {
            let mut state = self.state();
            state.stopped = true;
            (state.connection.take(), std::mem::take(&mut state.linked))
        };
        self.stopped.notify_all();
        if let Some(connection) = connection {
            connection.interrupt();
        }
        for other in linked.iter().filter_map(Weak::upgrade) {
            other.stop();
        }
    }

    /// Has stopping this listener stop `other` as well; `false` when it was
    /// stopped already.
    pub(crate) fn link(&self, other: &Arc<IdleStop>) -> bool {
        let mut state = self.state();
        if state.stopped {
            return false;
        }
        // The handles of listeners that ended go here, or each reconnect
        // would add its own for as long as this one runs.
        state.linked.retain(|linked| linked.strong_count() > 0);
        state.linked.push(Arc::downgrade(other));
        true
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// Makes `connection` the one [`stop`](Self::stop) interrupts; `false`
    /// when the listener was stopped already.
    pub(crate) fn attach(&self, connection: Option<Arc<dyn Interrupt>>) -> bool {
        let mut state = self.state();
        if state.stopped {
            return false;
        }
        state.connection = connection;
        true
    }

    pub(crate) fn detach(&self) {
        self.state().connection = None;
    }

    /// Notes that a wait for news held on the current connection: when it is
    /// lost later, the failures before it are over.
    pub(crate) fn wait_held(&self) {
        self.state().held = true;
    }

    /// Whether a wait held on the connection that just ended.
    fn take_held(&self) -> bool {
        std::mem::take(&mut self.state().held)
    }

    /// Waits up to `pause` for the stop; `true` when it came.
    fn sleep(&self, pause: Duration) -> bool {
        let state = self.state();
        let (state, _timeout) = self
            .stopped
            .wait_timeout_while(state, pause, |state| !state.stopped)
            .unwrap_or_else(PoisonError::into_inner);
        state.stopped
    }
}

/// Starts a listener for the account and registers it with `signals`, which
/// end it with the account. Returns its handle, which counts as stopped once
/// the thread has ended, for whatever reason; `None` when no thread started.
pub(crate) fn start(
    shared: &Arc<Shared>,
    account: AccountId,
    signals: &Arc<Signals>,
    listen: Listen,
) -> Option<Arc<IdleStop>> {
    let stop = Arc::new(IdleStop::new());
    let thread_shared = Arc::clone(shared);
    let thread_signals = Arc::clone(signals);
    let thread_stop = Arc::clone(&stop);
    let spawned = thread::Builder::new()
        .name(format!("fluxmail-idle-{account}"))
        .spawn(move || {
            run(
                &thread_shared,
                account,
                &thread_signals,
                &thread_stop,
                listen,
            );
            thread_stop.stop();
        });
    match spawned {
        Ok(_detached) => {
            signals.set_idler(Arc::clone(&stop));
            Some(stop)
        }
        Err(error) => {
            log::error!("cannot start the listener thread of account {account}: {error}");
            None
        }
    }
}

/// Listens until stopped or until the server refuses the credentials. A
/// connection that fails is retried after a wait (see [`retry`]) that grows
/// until a wait for news holds again (see [`IdleStop::wait_held`]); one that
/// ends cleanly, after the poll interval.
pub(crate) fn run(
    shared: &Shared,
    account: AccountId,
    signals: &Signals,
    stop: &IdleStop,
    listen: Listen,
) {
    let _scope = shared.network.enter(account);
    let ctx = Ctx {
        shared,
        account,
        signals,
    };
    let mut failures = 0_u32;
    loop {
        let outcome = listen(&ctx, stop);
        if stop.is_stopped() {
            return;
        }
        let held = stop.take_held();
        let pause = match outcome {
            Ok(()) => {
                failures = 0;
                shared.options.poll_interval
            }
            Err(Error::SyncStopped) => return,
            Err(Error::Remote(refused)) if refused.kind == RemoteErrorKind::Rejected => {
                // The worker logs in with the same credentials: it starts a
                // new listener after a round that they were good for.
                log::warn!("account {account}: the server refused the listener login: {refused}");
                return;
            }
            Err(error) => {
                log::warn!("account {account}: listening failed: {error}");
                if held {
                    failures = 0;
                }
                failures = failures.saturating_add(1);
                let seed = retry::seed(account, failures, shared.clock.now());
                retry::delay(&shared.options, failures, retry::requested_by(&error), seed)
            }
        };
        if stop.sleep(pause) {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
