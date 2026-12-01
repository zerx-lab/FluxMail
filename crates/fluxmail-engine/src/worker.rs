//! One account's sync worker: a thread that keeps a session to the
//! account's server, syncs on a schedule and on request, and fetches
//! message bodies for the engine.
//!
//! Between the steps of a round the worker looks at its inbox: a body
//! somebody waits for is fetched at once over the session the round uses;
//! other requests are noted and answered when the round is over.

use std::mem;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use fluxmail_proto::{AccountId, Event, Failure, FailureKind, MailboxId, MessageBody, SyncState};

use crate::shared::{Control, Ctx, FetchBody, Shared, Signals};
use crate::sync::{self, Scope};
use crate::{Error, MailSession, RemoteErrorKind, idle, parse};

type Session = Option<Box<dyn MailSession>>;

/// Runs until the engine stops the worker or drops its end of the inbox:
/// syncs, waits for the next poll or request, syncs again.
///
/// A failed round retries at the next poll, except one the server refused
/// the credentials of: that waits for an explicit request, since retrying
/// cannot succeed before new credentials arrive.
pub(crate) fn run(
    shared: &Arc<Shared>,
    account: AccountId,
    inbox: &Receiver<Control>,
    signals: &Arc<Signals>,
) {
    let mut worker = Worker {
        ctx: Ctx {
            shared,
            account,
            signals,
        },
        shared,
        signals,
        inbox,
        session: None,
        pending: Pending {
            sync: true,
            ..Pending::default()
        },
        rounds: 0,
        failed: false,
        next_poll: None,
        idling: false,
    };
    worker.run();
}

struct Worker<'a> {
    ctx: Ctx<'a>,
    shared: &'a Arc<Shared>,
    signals: &'a Arc<Signals>,
    inbox: &'a Receiver<Control>,
    session: Session,
    pending: Pending,
    /// Full rounds started, to tell when flags are due for a check.
    rounds: u32,
    /// The last round failed.
    failed: bool,
    /// When the next full round is due; never, while waiting for new
    /// credentials.
    next_poll: Option<Instant>,
    /// An IDLE listener was started since the last login with new
    /// credentials.
    idling: bool,
}

/// What the worker found in its inbox and has not acted on yet.
#[derive(Default)]
struct Pending {
    sync: bool,
    push: bool,
    mailboxes: Vec<MailboxId>,
    /// Body requests a lost session left unanswered.
    fetches: Vec<FetchBody>,
    end: Option<End>,
}

/// What ends the worker's current work.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// Log in again, then sync.
    Reconnect,
    /// Leave.
    Stop,
}

impl Pending {
    /// Notes what `control` asks; a body request comes back, to be served.
    fn note(&mut self, control: Control) -> Option<FetchBody> {
        match control {
            Control::Sync => self.sync = true,
            Control::PushFlags => self.push = true,
            Control::SyncMailbox(mailbox) => {
                if !self.mailboxes.contains(&mailbox) {
                    self.mailboxes.push(mailbox);
                }
            }
            Control::Reconnect => {
                self.end.get_or_insert(End::Reconnect);
            }
            Control::Stop => self.end = Some(End::Stop),
            Control::FetchBody(job) => return Some(job),
        }
        None
    }

    /// The round the notes ask for, if any. A worker whose last round
    /// failed answers every request with a full round: its session is gone
    /// or its state is `Failed`, and only a full round can mend that.
    /// `flag_check` tells whether a full round is due to check flags.
    fn take_scope(&mut self, failed: bool, flag_check: impl FnOnce() -> bool) -> Option<Scope> {
        let partial = self.push || !self.mailboxes.is_empty();
        if self.sync || (failed && partial) {
            self.sync = false;
            self.push = false;
            self.mailboxes.clear();
            return Some(Scope::Full {
                flag_check: flag_check(),
            });
        }
        if partial {
            self.push = false;
            return Some(Scope::Only(mem::take(&mut self.mailboxes)));
        }
        None
    }
}

impl Worker<'_> {
    fn run(&mut self) {
        loop {
            match self.pending.end.take() {
                Some(End::Stop) => break,
                Some(End::Reconnect) => self.reconnect(),
                None => {}
            }
            if self.signals.is_stopped() {
                break;
            }
            let rounds = &mut self.rounds;
            let every = self.ctx.shared.options.flag_check_rounds.max(1);
            let scope = self.pending.take_scope(self.failed, || {
                *rounds = rounds.wrapping_add(1);
                rounds.checked_rem(every) == Some(0)
            });
            if let Some(scope) = scope {
                self.work(&scope);
                continue;
            }
            match wait(self.inbox, self.next_poll) {
                Wake::Elapsed => self.pending.sync = true,
                Wake::Request(control) => self.take(control),
                Wake::Closed => break,
            }
            self.gather();
        }
        self.hang_up();
        self.signals.clear_idler();
    }

    /// Acts on one request that is not a round: notes it, or serves the
    /// body it asks for.
    fn take(&mut self, control: Control) {
        if let Some(job) = self.pending.note(control) {
            self.serve(job);
        }
    }

    /// Takes in whatever else is waiting, so a burst of requests makes one
    /// round.
    fn gather(&mut self) {
        while self.pending.end.is_none() {
            let Ok(control) = self.inbox.try_recv() else {
                break;
            };
            self.take(control);
        }
    }

    /// Logs in with new credentials: the session and the IDLE listener
    /// hold the old ones.
    fn reconnect(&mut self) {
        self.signals.clear_idler();
        self.idling = false;
        self.hang_up();
        self.pending.sync = true;
        self.serve_deferred();
    }

    fn hang_up(&mut self) {
        if let Some(mut live) = self.session.take() {
            live.logout();
        }
    }

    /// One round, then what it means for the account's state.
    fn work(&mut self, scope: &Scope) {
        let account = self.ctx.account;
        let full = matches!(scope, Scope::Full { .. });
        let outcome = self.round(scope);
        // Being told to stop or to log in again cuts a round short: what it
        // found is of no interest any more.
        if self.pending.end.is_some() || self.signals.is_stopped() {
            return;
        }
        self.serve_deferred();
        match outcome {
            Ok(()) => {
                self.failed = false;
                if full {
                    self.next_poll = after(self.ctx.shared.options.poll_interval);
                    self.shared
                        .set_state(account, SyncState::Idle, self.signals);
                    self.start_idler();
                }
            }
            Err(error) => {
                log::warn!("sync of account {account} failed: {error}");
                if matches!(&error, Error::Remote(remote) if remote.kind != RemoteErrorKind::Protocol)
                {
                    self.hang_up();
                }
                let failure = Failure::from(error);
                let credentials_needed = failure.kind == FailureKind::Unauthenticated;
                self.shared
                    .set_state(account, SyncState::Failed(failure), self.signals);
                self.failed = true;
                self.next_poll = if credentials_needed {
                    None
                } else {
                    after(self.ctx.shared.options.poll_interval)
                };
            }
        }
    }

    /// One round, logging in first when there is no session. A session left
    /// over from earlier work may have been dropped by the server meanwhile:
    /// when the round finds it so, it logs in again and goes on at once.
    fn round(&mut self, scope: &Scope) -> Result<(), Error> {
        match scope {
            Scope::Full { .. } => {
                self.signals.round_started();
                self.shared
                    .set_state(self.ctx.account, SyncState::Syncing, self.signals);
            }
            Scope::Only(mailboxes) => {
                for &mailbox in mailboxes {
                    self.signals.mailbox_started(mailbox);
                }
            }
        }
        let reused = self.session.is_some();
        let outcome = self.attempt(scope);
        if reused
            && is_unreachable(&outcome)
            && self.pending.end.is_none()
            && !self.signals.is_stopped()
        {
            log::info!(
                "account {}: the connection was lost; logging in again",
                self.ctx.account
            );
            self.hang_up();
            return self.attempt(scope);
        }
        outcome
    }

    fn attempt(&mut self, scope: &Scope) -> Result<(), Error> {
        let Self {
            ctx,
            inbox,
            session,
            pending,
            ..
        } = self;
        let live = connected(ctx, session)?;
        sync::sync_account(ctx, live, scope, &mut |live| {
            interlude(ctx, inbox, pending, live)
        })
    }

    /// Starts the account's IDLE listener once its server is known to offer
    /// IDLE.
    fn start_idler(&mut self) {
        if self.idling
            || !self.ctx.shared.options.idle
            || !self
                .session
                .as_ref()
                .is_some_and(|live| live.features().idle)
        {
            return;
        }
        self.idling = idle::start(self.shared, self.ctx.account, self.signals);
    }

    /// Answers an engine request for a message's content.
    fn serve(&mut self, job: FetchBody) {
        let result = self.fetch(&job);
        if let Err(Error::Remote(remote)) = &result
            && remote.kind != RemoteErrorKind::Protocol
        {
            self.hang_up();
        }
        reply(job, result);
    }

    /// Answers the requests a lost session left over.
    fn serve_deferred(&mut self) {
        for job in mem::take(&mut self.pending.fetches) {
            self.serve(job);
        }
    }

    /// The message's content: kept already, or fetched. A session left over
    /// from earlier work may be lost: fetching logs in again once.
    fn fetch(&mut self, job: &FetchBody) -> Result<MessageBody, Error> {
        if let Some(body) = cached(&self.ctx, job)? {
            return Ok(body);
        }
        let reused = self.session.is_some();
        let result = self.download(job);
        if reused && is_unreachable(&result) && !self.signals.is_stopped() {
            log::info!(
                "account {}: the connection was lost; logging in again",
                self.ctx.account
            );
            self.hang_up();
            return self.download(job);
        }
        result
    }

    fn download(&mut self, job: &FetchBody) -> Result<MessageBody, Error> {
        let live = connected(&self.ctx, &mut self.session)?;
        download(&self.ctx, live, job)
    }
}

/// What the worker does between the steps of a round: serves the bodies
/// asked for meanwhile over the round's session, and notes the other
/// requests. Breaks when the worker has to stop or log in again.
fn interlude(
    ctx: &Ctx<'_>,
    inbox: &Receiver<Control>,
    pending: &mut Pending,
    session: &mut dyn MailSession,
) -> ControlFlow<()> {
    while pending.end.is_none() {
        let Ok(control) = inbox.try_recv() else {
            break;
        };
        let Some(job) = pending.note(control) else {
            continue;
        };
        let result = match cached(ctx, &job) {
            Ok(Some(body)) => Ok(body),
            Ok(None) => download(ctx, session, &job),
            Err(error) => Err(error),
        };
        if is_unreachable(&result) {
            // The round's next call finds the session lost and logs in
            // again; the request waits for that.
            pending.fetches.push(job);
        } else {
            reply(job, result);
        }
    }
    if pending.end.is_some() || ctx.signals.is_stopped() {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

fn reply(job: FetchBody, result: Result<MessageBody, Error>) {
    if job.reply.send(result).is_err() {
        log::debug!("message {} arrived after its requester gave up", job.id);
    }
}

fn is_unreachable<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Unreachable)
}

enum Wake {
    Request(Control),
    /// The deadline passed.
    Elapsed,
    /// The engine dropped its end.
    Closed,
}

/// Waits for a request until `deadline`; for ever without one.
fn wait(inbox: &Receiver<Control>, deadline: Option<Instant>) -> Wake {
    let received = match deadline {
        Some(at) => inbox.recv_timeout(at.saturating_duration_since(now())),
        None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    match received {
        Ok(control) => Wake::Request(control),
        Err(RecvTimeoutError::Timeout) => Wake::Elapsed,
        Err(RecvTimeoutError::Disconnected) => Wake::Closed,
    }
}

/// The deadline `interval` from now; none when it is beyond the clock's
/// range.
fn after(interval: Duration) -> Option<Instant> {
    now().checked_add(interval)
}

// The wait budget is real elapsed time. The engine runs natively only (see
// AGENTS.md), and tests drive sync rounds directly instead of waiting.
#[expect(
    clippy::disallowed_methods,
    reason = "the poll interval is measured on the monotonic clock; the engine never targets wasm32"
)]
fn now() -> Instant {
    Instant::now()
}

/// The live session, logging in when there is none.
fn connected<'s>(
    ctx: &Ctx<'_>,
    session: &'s mut Session,
) -> Result<&'s mut dyn MailSession, Error> {
    let live = match session.take() {
        Some(live) => live,
        None => ctx.connect()?,
    };
    Ok(&mut **session.insert(live))
}

/// The message's content when an earlier request kept it.
fn cached(ctx: &Ctx<'_>, job: &FetchBody) -> Result<Option<MessageBody>, Error> {
    Ok(ctx
        .lock()?
        .message_body(job.id)?
        .map(|raw| parse::body(job.id, &raw)))
}

/// Fetches the message over `session` (no new selection when its mailbox
/// is the selected one), keeps its raw bytes with a preview, announces the
/// updated message and returns its content.
fn download(
    ctx: &Ctx<'_>,
    session: &mut dyn MailSession,
    job: &FetchBody,
) -> Result<MessageBody, Error> {
    session.enter(&job.location.remote)?;
    let raw = session
        .fetch_raw(job.location.uid)?
        .ok_or(Error::MessageGone(job.id))?;
    let body = parse::body(job.id, &raw);
    let preview = parse::preview(body.text.as_deref().unwrap_or_default());
    let mut storage = ctx.lock()?;
    let summary = storage
        .set_message_body(job.id, raw, preview)?
        .ok_or(Error::MessageGone(job.id))?;
    storage.publish(Event::MessagesUpserted(vec![summary]));
    Ok(body)
}
