//! The IDLE listener: a thread per account that keeps a connection of its
//! own waiting on the inbox, and asks the account's sync worker to sync it
//! as soon as the server reports a change.
//!
//! It is a hint, never the only way mail arrives: the worker's rounds
//! still sync the inbox with everything else, so a listener that fails,
//! gives up or never starts costs latency, not mail.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use fluxmail_proto::{AccountId, MailboxId, MailboxRole};

use crate::shared::{Ctx, Shared, Signals};
use crate::{Error, IdleOutcome, Interrupt, MailSession, RemoteErrorKind};

/// Ends one listener thread, even while it waits on the server.
pub(crate) struct IdleStop {
    state: Mutex<StopState>,
    stopped: Condvar,
}

struct StopState {
    stopped: bool,
    /// The listener's connection while it has one: stopping interrupts it.
    connection: Option<Arc<dyn Interrupt>>,
}

impl IdleStop {
    fn new() -> Self {
        Self {
            state: Mutex::new(StopState {
                stopped: false,
                connection: None,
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
        let connection = {
            let mut state = self.state();
            state.stopped = true;
            state.connection.take()
        };
        self.stopped.notify_all();
        if let Some(connection) = connection {
            connection.interrupt();
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// Makes `connection` the one [`stop`](Self::stop) interrupts; `false`
    /// when the listener was stopped already.
    fn attach(&self, connection: Option<Arc<dyn Interrupt>>) -> bool {
        let mut state = self.state();
        if state.stopped {
            return false;
        }
        state.connection = connection;
        true
    }

    fn detach(&self) {
        self.state().connection = None;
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
/// end it with the account. Returns whether the thread started.
pub(crate) fn start(shared: &Arc<Shared>, account: AccountId, signals: &Arc<Signals>) -> bool {
    let stop = Arc::new(IdleStop::new());
    let thread_shared = Arc::clone(shared);
    let thread_signals = Arc::clone(signals);
    let thread_stop = Arc::clone(&stop);
    let spawned = thread::Builder::new()
        .name(format!("fluxmail-idle-{account}"))
        .spawn(move || run(&thread_shared, account, &thread_signals, &thread_stop));
    match spawned {
        Ok(_detached) => {
            signals.set_idler(stop);
            true
        }
        Err(error) => {
            log::error!("cannot start the IDLE thread of account {account}: {error}");
            false
        }
    }
}

/// Listens until stopped or until the server refuses the credentials; a
/// connection that fails is retried after the poll interval.
pub(crate) fn run(shared: &Shared, account: AccountId, signals: &Signals, stop: &IdleStop) {
    let ctx = Ctx {
        shared,
        account,
        signals,
    };
    loop {
        let outcome = listen(&ctx, stop);
        if stop.is_stopped() {
            return;
        }
        match outcome {
            Ok(()) => {}
            Err(Error::SyncStopped) => return,
            Err(Error::Remote(refused)) if refused.kind == RemoteErrorKind::Rejected => {
                // Retrying cannot succeed before new credentials arrive,
                // and then the worker starts a new listener.
                log::warn!("account {account}: the server refused the IDLE login: {refused}");
                return;
            }
            Err(error) => log::warn!("account {account}: IDLE failed: {error}"),
        }
        if stop.sleep(shared.options.poll_interval) {
            return;
        }
    }
}

/// One connection's worth of listening: from login until it fails or the
/// listener is stopped. `Ok` also when there is no inbox to listen on yet.
fn listen(ctx: &Ctx<'_>, stop: &IdleStop) -> Result<(), Error> {
    let Some((mailbox, remote)) = inbox(ctx)? else {
        log::debug!("account {}: no inbox to listen on yet", ctx.account);
        return Ok(());
    };
    let mut session = ctx.connect()?;
    if !stop.attach(session.interrupter()) {
        session.logout();
        return Ok(());
    }
    let outcome = wait_for_mail(ctx, stop, session.as_mut(), mailbox, &remote);
    stop.detach();
    session.logout();
    outcome
}

fn wait_for_mail(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn MailSession,
    mailbox: MailboxId,
    remote: &str,
) -> Result<(), Error> {
    session.enter(remote)?;
    // Mail that came between the worker's last look and this selection is
    // announced by nobody: have the worker look once more.
    ctx.shared.request_mailbox(ctx.account, mailbox);
    while !stop.is_stopped() {
        if session.idle(ctx.shared.options.idle_timeout)? == IdleOutcome::Changed {
            ctx.shared.request_mailbox(ctx.account, mailbox);
        }
    }
    Ok(())
}

/// The account's inbox: its id and its name on the server.
fn inbox(ctx: &Ctx<'_>) -> Result<Option<(MailboxId, String)>, Error> {
    Ok(ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .find(|stored| stored.mailbox.role == MailboxRole::Inbox)
        .map(|stored| (stored.mailbox.id, stored.remote)))
}

#[cfg(test)]
mod tests;
