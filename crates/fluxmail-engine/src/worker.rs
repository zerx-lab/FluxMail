//! One account's sync worker: a thread that keeps a driver connected to the
//! account's server, syncs on a schedule and on request, and answers the
//! engine's requests (message bodies, older mail, server-side search).
//!
//! The worker is protocol-blind: everything that talks to the server goes
//! through the account's [`Driver`] (see [`crate::driver`]).
//!
//! Between the steps of a round the worker looks at its inbox: a request
//! somebody waits for is answered at once over the connection the round
//! uses, and mail to send leaves at once over connections of its own; other
//! requests are noted and answered when the round is over.

use std::mem;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use fluxmail_proto::{
    AccountId, Event, Failure, FailureKind, MailboxId, MailboxRole, MessageId, SyncState,
};

use crate::driver::{
    self, Connected, Driver, Job, Reply, Request, Scope, SearchTarget, Serve, Structures,
};
use crate::engine::{
    accounts, authentication, authorize, contacts, outgoing, reminders, rules, senders, site_icons,
};
use crate::idle::{self, IdleStop};
use crate::shared::{Control, Ctx, Shared, Signals};
use crate::{
    AuthError, AuthErrorKind, CopyState, Error, OutboxEntry, OutboxPhase, RemoteError,
    RemoteErrorKind, retry,
};

type Connection = Option<Connected>;

/// How many bodies one step of the index backfill reads.
const INDEX_BATCH: u32 = 100;

/// How long to wait before checking a delayed submission again after its
/// deadline or after a cancellation request.
const SERVER_PENDING_RETRY: Duration = Duration::from_secs(30);

/// Runs until the engine stops the worker or drops its end of the inbox:
/// syncs, waits for the next poll or request, syncs again.
///
/// A failed round retries after a growing wait (see [`retry`]); a success
/// goes back to the poll interval. An authentication failure stops periodic
/// polling until an explicit request. Outbox deadlines can still wake the
/// worker to process or reconcile delayed sends.
pub(crate) fn run(
    shared: &Arc<Shared>,
    account: AccountId,
    inbox: &Receiver<Control>,
    signals: &Arc<Signals>,
) {
    // Everything this thread connects to belongs to the account, so that
    // its own proxy applies.
    let _scope = shared.network.enter(account);
    let mut worker = Worker {
        ctx: Ctx {
            shared,
            account,
            signals,
        },
        shared,
        signals,
        inbox,
        driver: None,
        pending: Pending {
            sync: true,
            ..Pending::default()
        },
        rounds: 0,
        failed: false,
        failures: 0,
        transient_limits: 0,
        next_poll: None,
        next_inbox_poll: None,
        quota_retry: None,
        resend: Resend::default(),
        refetch: Resend::default(),
        refiling: senders::Refiling::default(),
        listener: None,
        index_due: true,
    };
    worker.run();
}

struct Worker<'a> {
    ctx: Ctx<'a>,
    shared: &'a Arc<Shared>,
    signals: &'a Arc<Signals>,
    inbox: &'a Receiver<Control>,
    driver: Connection,
    pending: Pending,
    /// Full rounds started, to tell when flags are due for a check.
    rounds: u32,
    /// The last round failed.
    failed: bool,
    /// Rounds that failed in a row, for the wait before the next retry.
    failures: u32,
    /// Consecutive short server rate-limit waits retried without surfacing a failure.
    transient_limits: u32,
    /// When the next full round is due; never, while waiting for new
    /// credentials.
    next_poll: Option<Instant>,
    /// When the next lightweight inbox-only check is due between full rounds.
    next_inbox_poll: Option<Instant>,
    /// The earliest time a quota-limited round can resume.
    quota_retry: Option<Instant>,
    /// The next attempt at the queued operations the server put off.
    resend: Resend,
    /// The next attempt at the folders, or their listing, that the server
    /// failed at (see [`Driver::unsynced`]).
    refetch: Resend,
    /// The blocked mail that is yet to reach the junk folder.
    refiling: senders::Refiling,
    /// The listener started last; it may have ended by itself.
    listener: Option<Arc<IdleStop>>,
    /// Stored bodies may lack their search text: read it once a full round
    /// has succeeded.
    index_due: bool,
}

/// What the worker found in its inbox and has not acted on yet.
#[derive(Default)]
struct Pending {
    sync: bool,
    /// An explicit sync request (e.g. user refresh) asks non-CONDSTORE
    /// mailboxes to bypass `STATUS` short-circuiting.
    force_check: bool,
    push: bool,
    /// The outbox has something to do now.
    outbox: bool,
    /// When the outbox next needs processing or reconciliation.
    next_outbox: Option<Instant>,
    /// The next attempt at the mail whose server could not be reached.
    outbox_retry: Resend,
    /// An outbox entry waits for the queued operations to be replayed: a
    /// full round does that, then drains the outbox.
    replay_first: bool,
    /// The address books are free again for the sync that found them in use.
    contacts: bool,
    reschedule: bool,
    mailboxes: Vec<MailboxId>,
    /// Requests a lost connection left unanswered.
    requests: Vec<Job>,
    /// A read interrupted by rejection of a live OAuth access token.
    oauth_request: Option<Job>,
    end: Option<End>,
}

/// Waiting to try again what an attempt that was otherwise complete left
/// behind: the operations a server put off (a temporary failure), or the
/// mail whose server could not be reached.
#[derive(Default)]
struct Resend {
    /// The attempts in a row that left some behind.
    rounds: u32,
    at: Option<Instant>,
}

impl Resend {
    /// Schedules the next attempt, after a wait that grows with each and is
    /// at least what the server `asked` for. Returns the wait.
    fn later(&mut self, ctx: &Ctx<'_>, asked: Option<Duration>) -> Duration {
        self.rounds = self.rounds.saturating_add(1);
        let seed = retry::seed(ctx.account, self.rounds, ctx.shared.clock.now());
        let wait = retry::delay(&ctx.shared.options, self.rounds, asked, seed);
        self.at = after(wait);
        wait
    }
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
    /// Notes what `control` asks; a request comes back, to be answered.
    fn note(&mut self, control: Control) -> Option<Job> {
        match control {
            Control::Sync => {
                self.sync = true;
                self.force_check = true;
            }
            Control::PushFlags => self.push = true,
            Control::Outbox => self.outbox = true,
            Control::SyncMailbox(mailbox) => {
                if !self.mailboxes.contains(&mailbox) {
                    self.mailboxes.push(mailbox);
                }
            }
            Control::SyncContacts => self.contacts = true,
            Control::Reschedule => self.reschedule = true,
            Control::Reconnect => {
                self.end.get_or_insert(End::Reconnect);
            }
            Control::Stop => self.end = Some(End::Stop),
            Control::Request(job) => return Some(*job),
        }
        None
    }

    /// Whether the notes ask for a round, a look at the outbox or an end.
    fn has_work(&self) -> bool {
        self.sync
            || self.push
            || self.replay_first
            || !self.mailboxes.is_empty()
            || self.end.is_some()
            || self.outbox_due()
    }

    /// Whether the outbox was asked for, or one of its deadlines passed.
    fn outbox_due(&self) -> bool {
        let deadline = self.next_outbox.into_iter().chain(self.outbox_retry.at);
        self.outbox || deadline.min().is_some_and(|due| now() >= due)
    }

    /// The round the notes ask for, if any. A worker whose last round
    /// failed answers every request with a full round: its connection is
    /// gone or its state is `Failed`, and only a full round can mend that.
    /// `flag_check` tells whether a full round is due to check flags.
    fn take_scope(&mut self, failed: bool, flag_check: impl FnOnce() -> bool) -> Option<Scope> {
        let partial = self.push || !self.mailboxes.is_empty();
        if self.sync || self.replay_first || (failed && partial) {
            let forced = mem::take(&mut self.force_check);
            self.sync = false;
            self.replay_first = false;
            self.push = false;
            self.mailboxes.clear();
            return Some(Scope::Full {
                flag_check: forced || flag_check(),
                force_fetch: forced,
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
            // Mail to send waits for no round, nor for the end of a quota
            // wait of the sync.
            if self.pending.outbox_due() {
                if drain_outbox(&self.ctx, self.inbox, &mut self.pending, Turn::Ahead) {
                    self.serve_deferred();
                }
                continue;
            }
            let now = now();
            let quota_wait = self.quota_retry.is_some_and(|ready| now < ready);
            if !quota_wait {
                if self.quota_retry.take().is_some() {
                    self.pending.sync = true;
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
            }
            if self.pending.contacts {
                self.sync_contacts();
            }
            if mem::take(&mut self.pending.reschedule)
                && !self.failed
                && self.quota_retry.is_none()
                && self.next_poll.is_some()
            {
                self.schedule_polls();
            }
            let deadline = self
                .next_poll
                .into_iter()
                .chain(self.next_inbox_poll)
                .chain(self.pending.next_outbox)
                .chain(self.pending.outbox_retry.at)
                .chain(self.resend.at)
                .chain(self.refetch.at)
                .min();
            match wait(self.inbox, deadline) {
                Wake::Elapsed if !quota_wait => self.on_elapsed(),
                Wake::Elapsed => {}
                Wake::Request(control) => self.take(control),
                Wake::Closed => break,
            }
            self.gather();
        }
        self.hang_up();
        self.signals.clear_idler();
    }

    /// Acts on one request that is not a round: notes it, or answers the
    /// request it carries.
    fn take(&mut self, control: Control) {
        if let Some(job) = self.pending.note(control) {
            self.serve(job);
        }
    }

    /// Handles a wake deadline: triggers a full round when `next_poll` is
    /// due, else queues a lightweight inbox-only check. The outbox's own
    /// deadline is seen to before the next round.
    fn on_elapsed(&mut self) {
        let current = now();
        if self.resend.at.is_some_and(|due| current >= due) {
            self.resend.at = None;
            self.pending.push = true;
        }
        if self.refetch.at.is_some_and(|due| current >= due) {
            self.refetch.at = None;
            // Only a full round lists the folders.
            match self
                .driver
                .as_ref()
                .and_then(|driver| driver.live.unsynced())
            {
                Some(unsynced) if !unsynced.listing => {
                    self.pending.mailboxes.extend(unsynced.mailboxes);
                }
                _ => self.pending.sync = true,
            }
        }
        if self.next_poll.is_some_and(|due| current >= due) {
            self.pending.sync = true;
            return;
        }
        if self.next_inbox_poll.is_some_and(|due| current >= due) {
            self.next_inbox_poll = self.schedule_next_inbox_poll();
            if let Some(inbox) = inbox_id(&self.ctx)
                && !self.pending.mailboxes.contains(&inbox)
            {
                self.pending.mailboxes.push(inbox);
            }
        }
    }

    /// Computes `next_poll` and `next_inbox_poll` from the account's sync
    /// interval override (when set) and the engine defaults.
    fn schedule_polls(&mut self) {
        let (full_wait, inbox_wait) = self.poll_cadence();
        self.next_poll = after(full_wait);
        self.next_inbox_poll = self
            .next_poll
            .and_then(|next_full| inbox_wait.and_then(after).filter(|next| *next < next_full));
    }

    /// Schedules the next inbox-only check when it falls strictly before the
    /// next full round.
    fn schedule_next_inbox_poll(&self) -> Option<Instant> {
        let next_full = self.next_poll?;
        let (_, inbox_wait) = self.poll_cadence();
        let next = after(inbox_wait?)?;
        (next < next_full).then_some(next)
    }

    fn poll_cadence(&self) -> (Duration, Option<Duration>) {
        let min_poll = self
            .driver
            .as_ref()
            .and_then(|driver| driver.live.min_poll_interval());
        let custom = account_sync_interval(&self.ctx);
        poll_cadence(
            self.ctx.shared.options.poll_interval,
            self.ctx.shared.options.inbox_poll_interval,
            custom,
            min_poll,
        )
    }

    /// Takes in whatever else is waiting, so a burst of requests makes one
    /// round. Mail to send goes before what was asked after it.
    fn gather(&mut self) {
        while self.pending.end.is_none() && !self.pending.outbox {
            let Ok(control) = self.inbox.try_recv() else {
                break;
            };
            self.take(control);
        }
    }

    /// Logs in with new credentials: the connection and the listener hold
    /// the old ones.
    fn reconnect(&mut self) {
        self.signals.clear_idler();
        self.listener = None;
        self.index_due = true;
        self.failures = 0;
        self.transient_limits = 0;
        self.quota_retry = None;
        self.next_inbox_poll = None;
        self.hang_up();
        self.pending.sync = true;
        self.serve_deferred();
    }

    /// Whether the round that `refusal` is of was complete but for what the
    /// server put off: a queued operation that failed and was kept, or
    /// changed flags. Flags it refused stay to be sent as well, but sending
    /// them again soon would only have them refused again.
    fn left_behind(&self, refusal: Option<&RemoteError>) -> Result<bool, Error> {
        let Some(refusal) = refusal else {
            return Ok(false);
        };
        let storage = self.ctx.lock()?;
        Ok(storage
            .queued_ops(self.ctx.account)?
            .iter()
            .any(|queued| queued.failure.is_some())
            || (refusal.kind == RemoteErrorKind::Deferred
                && !storage.dirty_messages(self.ctx.account)?.is_empty()))
    }

    /// Schedules the next attempt at the operations left behind, after a
    /// wait that grows with each. Returns when it is due (Unix seconds).
    fn resend_later(&mut self) -> Option<i64> {
        let wall_time = self.shared.clock.now();
        let wait = self.resend.later(&self.ctx, None);
        self.resend
            .at
            .map(|_| wall_time.saturating_add(ceil_seconds(wait)))
    }

    /// Schedules the next try at what the rounds could not sync, after a wait
    /// that grows with each round that failed at it. Returns when it is due
    /// (Unix seconds).
    fn refetch_later(&mut self, tried: bool) -> Option<i64> {
        if tried || self.refetch.at.is_none() {
            self.refetch.later(&self.ctx, None);
        }
        let wall_time = self.shared.clock.now();
        self.refetch
            .at
            .map(|due| wall_time.saturating_add(ceil_seconds(due.saturating_duration_since(now()))))
    }

    fn hang_up(&mut self) {
        if let Some(mut connection) = self.driver.take() {
            connection.live.hang_up();
        }
    }

    /// One round, then what it means for the account's state.
    fn work(&mut self, scope: &Scope) {
        let account = self.ctx.account;
        let full = matches!(scope, Scope::Full { .. });
        let outcome = self.round(scope);
        let refusal = self
            .driver
            .as_mut()
            .filter(|_| outcome.is_ok())
            .and_then(|driver| driver.live.take_refusal());
        let unsynced = self
            .driver
            .as_ref()
            .filter(|_| outcome.is_ok())
            .and_then(|driver| driver.live.unsynced());
        let quota_wait = outcome.as_ref().err().and_then(quota_delay);
        let quota_retry = quota_wait.and_then(after);
        // Being told to stop or to log in again cuts a round short: what it
        // found is of no interest any more.
        if self.pending.end.is_some() || self.signals.is_stopped() {
            return;
        }
        let mut arrivals = self.signals.take_arrivals();
        let unruled = self.run_local_rules(&mut arrivals);
        self.collect_contacts(&arrivals);
        if outcome.is_ok() {
            self.restore_parked();
        }
        self.end_answered_reminders();
        if outcome.is_ok() {
            self.refile_blocked();
        }
        if full && !drain_outbox(&self.ctx, self.inbox, &mut self.pending, Turn::AfterReplay) {
            return;
        }
        if self.pending.end.is_some() || self.signals.is_stopped() {
            return;
        }
        self.serve_deferred();
        let outcome = outcome.and_then(|()| self.left_behind(refusal.as_ref()));
        match outcome {
            Ok(left_behind) => {
                self.failed = false;
                self.failures = 0;
                self.transient_limits = 0;
                // The person hears of a request the server refused and of
                // what a rule could not do, but the round is complete:
                // everything else goes on as usual.
                let mut retry_at = None;
                let mut caught_up = false;
                if left_behind {
                    retry_at = self.resend_later();
                } else {
                    caught_up = mem::take(&mut self.resend).rounds > 0;
                }
                if let Some(unsynced) = unsynced {
                    let due = self.refetch_later(unsynced.tried);
                    retry_at = retry_at.into_iter().chain(due).min();
                    caught_up = false;
                } else {
                    caught_up |= mem::take(&mut self.refetch).rounds > 0;
                }
                let state = match refusal.map(Error::Remote).or(unruled) {
                    Some(error) => Some(SyncState::Failed(error.into())),
                    None => (full || caught_up).then_some(SyncState::Idle),
                };
                if full {
                    self.schedule_polls();
                    self.scan_contacts();
                }
                if let Some(state) = state {
                    // A partial poll, a push update or a failed retry must
                    // not make an account's entire history look current.
                    if full && matches!(state, SyncState::Idle) {
                        let at = self.shared.clock.now();
                        if let Err(error) = self.ctx.lock().and_then(|mut db| {
                            db.record_mail_sync(account, at)?;
                            Ok(())
                        }) && !self.signals.is_stopped()
                        {
                            log::warn!(
                                "account {account}: could not record last mail sync: {error}"
                            );
                        }
                    }
                    self.shared.set_sync(account, state, retry_at, self.signals);
                }
                if full {
                    self.start_listener();
                    self.index();
                    self.prefetch();
                    self.sync_contacts();
                } else if matches!(scope, Scope::Only(mailboxes) if !mailboxes.is_empty()) {
                    // Mail may have arrived in them.
                    self.prefetch();
                }
                self.learn_logos(&arrivals);
                // A round of less may have had nothing to connect for.
                self.learn_site_icons(&arrivals, full);
            }
            Err(error) => {
                // A failed round may stop before consuming the queued flag push.
                // Changes queued after this attempt must still wake the worker.
                self.signals.push_started();
                self.next_inbox_poll = None;
                // The full round that follows sends what is queued.
                self.resend = Resend::default();
                // It also syncs what is left; the waits keep growing until
                // nothing is.
                self.refetch.at = None;
                let transient_limit = matches!(
                    &error,
                    Error::Remote(remote) if remote.kind == RemoteErrorKind::RateLimited
                ) && quota_wait
                    .is_some_and(|wait| wait <= SILENT_RATE_LIMIT_MAX_WAIT)
                    && self.transient_limits < SILENT_RATE_LIMIT_ATTEMPTS;
                if (matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Paced)
                    || transient_limit)
                    && quota_retry.is_some()
                {
                    if transient_limit {
                        self.transient_limits = self.transient_limits.saturating_add(1);
                        if let Some(wait) = quota_wait {
                            log::info!(
                                "sync of account {account} rate-limited transiently ({}/{}), retrying in {wait:?}: {error}",
                                self.transient_limits,
                                SILENT_RATE_LIMIT_ATTEMPTS,
                            );
                        }
                    }
                    self.next_poll = quota_retry;
                    self.quota_retry = quota_retry;
                    return;
                }
                log::warn!("sync of account {account} failed: {error}");
                if matches!(&error, Error::Remote(remote) if invalidates_connection(remote)) {
                    self.hang_up();
                }
                let requested = retry::requested_by(&error);
                let failure = Failure::from(error);
                let credentials_needed = failure.kind == FailureKind::Unauthenticated;
                self.failed = true;
                let mut retry_at = None;
                if credentials_needed {
                    self.failures = 0;
                    self.next_poll = None;
                } else {
                    let wall_time = self.shared.clock.now();
                    let wait = if let Some(deadline) = quota_retry {
                        self.quota_retry = Some(deadline);
                        self.next_poll = Some(deadline);
                        deadline.saturating_duration_since(now())
                    } else {
                        self.failures = self.failures.saturating_add(1);
                        let seed = retry::seed(account, self.failures, wall_time);
                        let wait =
                            retry::delay(&self.ctx.shared.options, self.failures, requested, seed);
                        self.next_poll = after(wait);
                        wait
                    };
                    if self.next_poll.is_some() {
                        retry_at = Some(wall_time.saturating_add(ceil_seconds(wait)));
                    }
                }
                self.shared
                    .set_sync(account, SyncState::Failed(failure), retry_at, self.signals);
            }
        }
    }

    /// Applies the account's own rules and automatic reply (see
    /// [`rules::local`]) to the mail the round found, over the round's
    /// connection when a message has to be read from the server. Returns
    /// what kept the rules from doing all they ask. Mail a held account
    /// keeps for later leaves `arrivals` and stays queued.
    fn run_local_rules(&mut self, arrivals: &mut Vec<MessageId>) -> Option<Error> {
        if arrivals.is_empty() {
            return None;
        }
        let (shared, signals, account) = (self.shared, self.signals, self.ctx.account);
        let mut source = |id, location| {
            self.answer(&Request::Source { id, location })
                .and_then(Reply::source)
        };
        match rules::local::arrival::run(shared, signals, account, arrivals, &mut source) {
            Ok(()) | Err(Error::SyncStopped) => None,
            Err(error) => {
                log::warn!("account {account}: cannot do all its rules ask: {error}");
                Some(error)
            }
        }
    }

    /// Records the people in messages that just arrived as collected
    /// contacts. Bookkeeping: a failure is logged and does not fail the round.
    fn collect_contacts(&mut self, arrivals: &[MessageId]) {
        if arrivals.is_empty() || self.signals.is_stopped() {
            return;
        }
        let account = self.ctx.account;
        let now = self.shared.clock.now();
        if let Err(error) = contacts::collect_arrivals(self.shared, account, arrivals, now) {
            log::warn!("account {account}: cannot record arrived mail as contacts: {error}");
        }
    }

    /// Reads the account's mail history into collected contacts until the
    /// history is caught up. Bookkeeping: a failure is logged and does not
    /// fail the round.
    fn scan_contacts(&mut self) {
        let account = self.ctx.account;
        let now = self.shared.clock.now();
        while !self.signals.is_stopped() {
            match contacts::scan_history(self.shared, account, now) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    log::warn!("account {account}: cannot scan mail history for contacts: {error}");
                    return;
                }
            }
        }
    }

    /// Learns the brand logos of the domains that sent the mail the round
    /// found, after the prefetch stored what it could of it. A courtesy:
    /// a failure is logged and does not fail the round.
    fn learn_logos(&mut self, arrivals: &[MessageId]) {
        if arrivals.is_empty() || self.pending.end.is_some() || self.signals.is_stopped() {
            return;
        }
        let (shared, account) = (self.shared, self.ctx.account);
        let mut source = |id, location| {
            self.answer(&Request::Source { id, location })
                .and_then(Reply::source)
        };
        match authentication::learn_arrivals(shared, account, arrivals, &mut source) {
            Ok(()) | Err(Error::SyncStopped) => {}
            Err(error) => log::warn!("account {account}: cannot learn sender logos: {error}"),
        }
    }

    /// Queues the website icons of the domains that sent the mail the
    /// round found, after their logos were learned: a domain with a logo
    /// needs no icon. Without arrivals too: when the round `reached` its
    /// server, domains whose sites did not answer before may be due again. A
    /// courtesy: a failure is logged.
    fn learn_site_icons(&self, arrivals: &[MessageId], reached: bool) {
        let account = self.ctx.account;
        if let Err(error) = site_icons::learn_arrivals(self.shared, account, arrivals, reached) {
            log::warn!("account {account}: cannot queue site icons: {error}");
        }
    }

    /// Gives messages that are back what was parked of them. A failure is
    /// logged: it stays parked for the next round.
    fn restore_parked(&self) {
        match accounts::restore_parked(&self.ctx) {
            Ok(()) | Err(Error::SyncStopped) => {}
            Err(error) => log::warn!(
                "account {}: cannot restore its snoozes, reminders and tags: {error}",
                self.ctx.account
            ),
        }
    }

    /// Ends the reply reminders of the account that its mail now answers.
    fn end_answered_reminders(&self) {
        match reminders::cancel_answered(&self.ctx) {
            Ok(()) | Err(Error::SyncStopped) => {}
            Err(error) => log::warn!(
                "account {}: cannot end its answered reminders: {error}",
                self.ctx.account
            ),
        }
    }

    /// Moves blocked mail that is still in the inbox to the junk folder. A
    /// failure is logged and does not fail the round.
    fn refile_blocked(&mut self) {
        let account = self.ctx.account;
        match senders::refile(self.shared, account, &mut self.refiling) {
            Ok(()) | Err(Error::SyncStopped) => {}
            Err(error) => {
                log::warn!("account {account}: cannot file blocked mail as junk: {error}");
            }
        }
    }

    /// Starts a sync of the account's address books when it has a server for
    /// them: a CardDAV server, or a mail server that keeps contacts. The
    /// mail neither depends on them nor waits for them: a failure is logged
    /// and nothing else.
    fn sync_contacts(&mut self) {
        self.pending.contacts = false;
        if self.pending.end.is_some() || self.signals.is_stopped() {
            return;
        }
        let account = self.ctx.account;
        if let Err(error) = contacts::start_sync(self.shared, account, self.signals) {
            log::warn!("account {account}: the address books did not sync: {error}");
        }
    }

    /// One round, logging in first when there is no connection. A
    /// connection left over from earlier work may have been dropped by the
    /// server meanwhile: when the round finds it so, it logs in again and
    /// goes on at once.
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
        let reused = self.driver.is_some();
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
            let outcome = self.attempt(scope);
            return self.resume_oauth(outcome);
        }
        self.resume_oauth(outcome)
    }

    /// Reauthenticates a live OAuth session once. A whole sync round can
    /// contain writes, so resume only the interrupted read, when there is one.
    fn resume_oauth(&mut self, outcome: Result<(), Error>) -> Result<(), Error> {
        let request = self.pending.oauth_request.take();
        if self.pending.end.is_some() || self.signals.is_stopped() {
            if let Some(job) = request {
                reply(&self.ctx, job, Err(Error::SyncStopped));
            }
            return outcome;
        }
        let expired = request.is_some()
            || self.driver.is_some()
                && is_rejected(&outcome)
                && authorize::forget_access(&self.ctx)?;
        if !expired {
            return outcome;
        }
        let reconnected = self.reopen_oauth();
        if let Some(job) = request {
            let result = reconnected.and_then(|()| self.dispatch(&job.request));
            reply(&self.ctx, job, result);
        } else {
            reconnected?;
        }
        Err(AuthError::new(
            AuthErrorKind::Unreachable,
            "the sync round was interrupted when the mail server rejected its OAuth access token",
        )
        .into())
    }

    fn reopen_oauth(&mut self) -> Result<(), Error> {
        self.signals.clear_idler();
        self.listener = None;
        self.hang_up();
        connected(&self.ctx, &mut self.driver).map(|_| ())
    }

    fn attempt(&mut self, scope: &Scope) -> Result<(), Error> {
        let Self {
            ctx,
            inbox,
            driver,
            pending,
            ..
        } = self;
        let Connected { live, target } = connected(ctx, driver)?;
        let outcome = live.sync(ctx, scope, &mut |serve| {
            interlude(ctx, inbox, pending, serve, target)
        });
        announce_alerts(ctx, live.as_mut());
        outcome
    }

    /// Starts the account's listener once its server is known to push, and
    /// again when the server refused the last one's login: the round that
    /// just succeeded shows that it takes the credentials.
    fn start_listener(&mut self) {
        let listening = self
            .listener
            .as_ref()
            .is_some_and(|listener| !listener.is_stopped());
        if listening || !self.ctx.shared.options.idle {
            return;
        }
        let Some(listen) = self
            .driver
            .as_ref()
            .and_then(|connection| connection.live.listener())
        else {
            return;
        };
        self.listener = idle::start(self.shared, self.ctx.account, self.signals, listen);
    }

    /// Reads the text of stored bodies that lack it, a batch at a time,
    /// until none are left or something else needs the worker.
    fn index(&mut self) {
        if !mem::take(&mut self.index_due) {
            return;
        }
        loop {
            match driver::index_stored(&self.ctx, INDEX_BATCH) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    log::warn!(
                        "account {}: cannot index stored bodies: {error}",
                        self.ctx.account
                    );
                    return;
                }
            }
            self.gather();
            if self.pending.has_work() {
                self.index_due = true;
                return;
            }
        }
    }

    /// Downloads the bodies the lists lack a preview of, over the account's
    /// connection, until none is left or something else needs the worker:
    /// a request is answered between two downloads, and a round that is
    /// asked for ends the pass (which the next successful round takes up
    /// again). Failing to is logged and costs the round nothing.
    fn prefetch(&mut self) {
        let Self {
            ctx,
            inbox,
            driver,
            pending,
            ..
        } = self;
        let Some(Connected { live, target }) = driver.as_mut() else {
            return;
        };
        let outcome = live.prefetch(ctx, &mut |serve| match interlude(
            ctx, inbox, pending, serve, target,
        ) {
            ControlFlow::Continue(()) if pending.has_work() => ControlFlow::Break(()),
            flow => flow,
        });
        announce_alerts(ctx, live.as_mut());
        match outcome {
            Ok(()) | Err(Error::SyncStopped) => {}
            Err(error) => {
                log::warn!(
                    "account {}: cannot download bodies ahead: {error}",
                    self.ctx.account
                );
                if let Error::Remote(remote) = &error
                    && invalidates_connection(remote)
                {
                    self.hang_up();
                }
            }
        }
        // A request that met a rejected token or a lost connection waits for
        // a connection that works.
        if self.pending.oauth_request.is_some()
            && let Err(error) = self.resume_oauth(Ok(()))
        {
            log::debug!(
                "account {}: the connection was renewed after a request: {error}",
                self.ctx.account
            );
        }
        if self.pending.end.is_none() && !self.signals.is_stopped() {
            self.serve_deferred();
        }
    }

    /// Answers an engine request, unless nobody wants the answer any more.
    fn serve(&mut self, job: Job) {
        if job.is_abandoned() {
            return;
        }
        let mut result = self.answer(&job.request);
        // `answer` logs in again when the connection it found was lost, and
        // a failed login leaves none: one still here was lost over this
        // request, not to an outage that was there before it.
        let dropped = is_unreachable(&result) && self.driver.is_some();
        if let Err(Error::Remote(remote)) = &result
            && invalidates_connection(remote)
        {
            self.hang_up();
        }
        if dropped && matches!(job.request, Request::Structures { .. }) {
            result = Ok(Reply::Structures(Structures::Dropped));
        }
        reply(&self.ctx, job, result);
    }

    /// Answers the requests a lost connection left over.
    fn serve_deferred(&mut self) {
        for job in mem::take(&mut self.pending.requests) {
            self.serve(job);
        }
    }

    /// What the request asks for: kept already, or fetched. A connection
    /// left over from earlier work may be lost: asking logs in again once.
    fn answer(&mut self, request: &Request) -> Result<Reply, Error> {
        if let Some(reply) = stored(&self.ctx, request)? {
            return Ok(reply);
        }
        let reused = self.driver.is_some();
        let result = self.dispatch(request);
        if self.driver.is_some()
            && is_rejected(&result)
            && !self.signals.is_stopped()
            && authorize::forget_access(&self.ctx)?
        {
            self.reopen_oauth()?;
            return self.dispatch(request);
        }
        if reused && is_unreachable(&result) && !self.signals.is_stopped() {
            log::info!(
                "account {}: the connection was lost; logging in again",
                self.ctx.account
            );
            self.hang_up();
            return self.dispatch(request);
        }
        result
    }

    fn dispatch(&mut self, request: &Request) -> Result<Reply, Error> {
        // Don't start a new login for an already obsolete request. Check
        // again after connecting, as a login can span a configuration change.
        if self.driver.is_none() {
            request.check_target(&self.ctx, None)?;
        }
        let Connected { live, target } = connected(&self.ctx, &mut self.driver)?;
        request.check_target(&self.ctx, Some(target))?;
        let result = live.serve(&self.ctx, request);
        announce_alerts(&self.ctx, live.as_mut());
        result
    }
}

/// When a pass over the outbox runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// By itself or between the steps of a round: operations queued for the
    /// server may not have been replayed yet.
    Ahead,
    /// At the end of a full round, which replayed them.
    AfterReplay,
}

/// Attempts what the outbox has to do, again for as long as more is asked of
/// it meanwhile, and works out its next deadline. Other requests are only
/// noted, so a pass never starts another one inside itself. `false` when the
/// worker has to stop or log in again.
fn drain_outbox(
    ctx: &Ctx<'_>,
    inbox: &Receiver<Control>,
    pending: &mut Pending,
    mut turn: Turn,
) -> bool {
    let account = ctx.account;
    loop {
        pending.outbox_retry.at = None;
        if mem::take(&mut pending.outbox) {
            // Mail just queued does not wait for the failures before it.
            pending.outbox_retry.rounds = 0;
        }
        ctx.signals.outbox_started();
        let drain_started = ctx.shared.clock.now();
        let between = || {
            while pending.end.is_none() {
                let Ok(control) = inbox.try_recv() else { break };
                if let Some(job) = pending.note(control) {
                    pending.requests.push(job);
                }
            }
            pending.end.is_none() && !ctx.signals.is_stopped()
        };
        let drained = match turn {
            Turn::Ahead => outgoing::drain_ahead(ctx, between),
            Turn::AfterReplay => outgoing::drain(ctx, between),
        };
        match drained {
            Ok(drained) => {
                pending.push |= drained.changed;
                if let Some(asked) = drained.unreachable {
                    let wait = pending.outbox_retry.later(ctx, Some(asked));
                    log::info!("account {account}: mail could not leave, retrying in {wait:?}");
                } else {
                    pending.outbox_retry = Resend::default();
                }
                match turn {
                    Turn::Ahead => pending.replay_first |= drained.held_back,
                    Turn::AfterReplay => pending.replay_first = false,
                }
            }
            Err(Error::SyncStopped) => {
                pending.next_outbox = None;
                return false;
            }
            Err(error) => log::warn!("account {account}: outbox processing failed: {error}"),
        }
        pending.next_outbox = match next_outbox_wake(ctx, drain_started) {
            Ok(deadline) => deadline,
            Err(error) => {
                log::warn!("account {account}: cannot read outbox deadlines: {error}");
                None
            }
        };
        if pending.end.is_some() || ctx.signals.is_stopped() {
            return false;
        }
        if !pending.outbox {
            return true;
        }
        // Operations may have been queued since the replay.
        turn = Turn::Ahead;
    }
}

/// What the worker does between the steps of a round: sends what waits in
/// the outbox, answers the requests made meanwhile over the round's
/// connection, and notes the others. Breaks when the worker has to stop or
/// log in again.
fn interlude(
    ctx: &Ctx<'_>,
    inbox: &Receiver<Control>,
    pending: &mut Pending,
    serve: &mut dyn Serve,
    target: &SearchTarget,
) -> ControlFlow<()> {
    while pending.end.is_none() {
        if pending.outbox_due() {
            // Those already there wait for a new connection.
            let waiting = mem::take(&mut pending.requests);
            let going_on = drain_outbox(ctx, inbox, pending, Turn::Ahead);
            let mut asked = mem::replace(&mut pending.requests, waiting).into_iter();
            if !going_on {
                pending.requests.extend(asked);
                break;
            }
            while let Some(job) = asked.next() {
                if answer_between(ctx, pending, serve, target, job).is_break() {
                    pending.requests.extend(asked);
                    return ControlFlow::Break(());
                }
            }
            continue;
        }
        let Ok(control) = inbox.try_recv() else {
            break;
        };
        if let Some(job) = pending.note(control) {
            answer_between(ctx, pending, serve, target, job)?;
        }
    }
    if pending.end.is_some() || ctx.signals.is_stopped() {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

/// Answers one request over the round's connection. Breaks when the round's
/// access token was rejected and it has to log in again.
fn answer_between(
    ctx: &Ctx<'_>,
    pending: &mut Pending,
    serve: &mut dyn Serve,
    target: &SearchTarget,
    job: Job,
) -> ControlFlow<()> {
    if job.is_abandoned() {
        return ControlFlow::Continue(());
    }
    let result = match stored(ctx, &job.request) {
        Ok(Some(reply)) => Ok(reply),
        Ok(None) => job
            .request
            .check_target(ctx, Some(target))
            .and_then(|()| serve.serve(ctx, &job.request)),
        Err(error) => Err(error),
    };
    if is_rejected(&result) {
        match authorize::forget_access(ctx) {
            Ok(true) => {
                pending.oauth_request = Some(job);
                return ControlFlow::Break(());
            }
            Ok(false) => {}
            Err(error) => {
                reply(ctx, job, Err(error));
                return ControlFlow::Continue(());
            }
        }
    }
    if is_unreachable(&result) {
        // The round's next call finds the connection lost and logs in
        // again; the request waits for that.
        pending.requests.push(job);
    } else {
        reply(ctx, job, result);
    }
    ControlFlow::Continue(())
}

fn reply(ctx: &Ctx<'_>, job: Job, result: Result<Reply, Error>) {
    if let Err(unread) = job.reply.send(result) {
        log::debug!("an answer arrived after its requester gave up");
        // The scan that asked for these structures would have listed them.
        // Nothing else tells of them, so have it look again.
        if matches!(
            unread.0,
            Ok(Reply::Structures(Structures::Answered { stored: true, .. }))
        ) && let Ok(storage) = ctx.lock()
        {
            storage.publish(Event::AttachmentIndexChanged);
        }
    }
}

/// Whether the connection was lost, which logging in again may mend: not
/// when the server answered that it failed, or asked for a wait.
fn is_unreachable<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::Remote(remote))
        if remote.kind == RemoteErrorKind::Unreachable
            && !remote.answered
            && remote.retry_after.is_none())
}

fn invalidates_connection(error: &RemoteError) -> bool {
    !error.is_refusal()
        && !error.answered
        && !matches!(
            error.kind,
            RemoteErrorKind::Paced | RemoteErrorKind::RateLimited | RemoteErrorKind::Deferred
        )
}

fn quota_delay(error: &Error) -> Option<Duration> {
    let Error::Remote(error) = error else {
        return None;
    };
    if matches!(
        error.kind,
        RemoteErrorKind::Paced | RemoteErrorKind::RateLimited
    ) {
        error.retry_after.map(retry::honored)
    } else {
        None
    }
}

/// Short server rate-limit waits (such as a momentary per-user concurrency
/// spike) are retried silently before surfacing a sync failure to the user.
const SILENT_RATE_LIMIT_MAX_WAIT: Duration = Duration::from_secs(15);
const SILENT_RATE_LIMIT_ATTEMPTS: u32 = 2;

fn is_rejected<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Rejected)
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

fn inbox_id(ctx: &Ctx<'_>) -> Option<MailboxId> {
    match ctx
        .lock()
        .and_then(|storage| storage.mailboxes(Some(ctx.account)).map_err(Error::from))
    {
        Ok(mailboxes) => mailboxes
            .into_iter()
            .find(|stored| stored.mailbox.role == MailboxRole::Inbox)
            .map(|stored| stored.mailbox.id),
        Err(error) => {
            log::warn!(
                "account {}: cannot find inbox for poll: {error}",
                ctx.account
            );
            None
        }
    }
}

fn account_sync_interval(ctx: &Ctx<'_>) -> Option<Duration> {
    match ctx
        .lock()
        .and_then(|storage| storage.account(ctx.account).map_err(Error::from))
    {
        Ok(Some(account)) => account
            .sync_interval_secs
            .map(|secs| Duration::from_secs(u64::from(secs))),
        Ok(None) => None,
        Err(error) => {
            log::warn!(
                "account {}: cannot read sync interval override: {error}",
                ctx.account
            );
            None
        }
    }
}

fn poll_cadence(
    default_full: Duration,
    default_inbox: Duration,
    custom: Option<Duration>,
    min_poll: Option<Duration>,
) -> (Duration, Option<Duration>) {
    let (full, inbox) = match custom {
        Some(chosen) => (default_full.max(chosen), chosen),
        None => (default_full, default_inbox),
    };
    let full_wait = poll_wait(full, min_poll);
    let inbox_wait = poll_wait(inbox, min_poll);
    (full_wait, (inbox_wait < full_wait).then_some(inbox_wait))
}

fn next_outbox_wake(ctx: &Ctx<'_>, drain_started: i64) -> Result<Option<Instant>, Error> {
    let entries = ctx.lock()?.outbox(Some(ctx.account))?;
    let holds = entries.into_iter().flat_map(waits);
    Ok(outbox_wake_delay(holds, drain_started, ctx.shared.clock.now()).and_then(after))
}

/// What an entry may wait for: its phase, and the rate limits its copies ran
/// into, which hold the entry like one of its own.
fn waits(entry: OutboxEntry) -> impl Iterator<Item = OutboxPhase> {
    let copies = entry
        .copies
        .into_iter()
        .filter_map(|copy| match copy.state {
            CopyState::Held { until, limited } => Some(OutboxPhase::LocalHold { until, limited }),
            _ => None,
        });
    copies.chain(std::iter::once(entry.phase))
}

fn outbox_wake_delay(
    phases: impl Iterator<Item = OutboxPhase>,
    drain_started: i64,
    current: i64,
) -> Option<Duration> {
    // A deadline may pass while an earlier message is being processed.
    // Give it one immediate wake if it was still in the future at drain start.
    let cutoff = drain_started.min(current);
    phases
        .filter_map(|phase| {
            let until = match phase {
                OutboxPhase::UndoWindow { until }
                | OutboxPhase::LocalHold { until, .. }
                | OutboxPhase::ServerHeld { until }
                | OutboxPhase::ServerPending {
                    until,
                    cancel: false,
                    ..
                } if until > cutoff => until,
                OutboxPhase::ServerPending { .. }
                | OutboxPhase::HoldSubmitting { retry: true, .. } => {
                    return Some(SERVER_PENDING_RETRY);
                }
                _ => return None,
            };
            Some(Duration::from_secs(until.abs_diff(current.min(until))))
        })
        .min()
}

/// The deadline `interval` from now; none when it is beyond the clock's
/// range.
fn after(interval: Duration) -> Option<Instant> {
    now().checked_add(interval)
}

/// The wait between two polls: the configured interval, or the least the
/// server asked for if that is longer.
fn poll_wait(configured: Duration, least: Option<Duration>) -> Duration {
    least.map_or(configured, |least| least.max(configured))
}

/// `wait` in whole seconds, rounded up, so a retry is never announced
/// before it is due.
fn ceil_seconds(wait: Duration) -> i64 {
    let seconds = wait
        .as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0));
    i64::try_from(seconds).unwrap_or(i64::MAX)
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

/// The live driver, logging in when there is none.
fn connected<'s>(
    ctx: &Ctx<'_>,
    connection: &'s mut Connection,
) -> Result<&'s mut Connected, Error> {
    let live = match connection.take() {
        Some(live) => live,
        None => driver::connect(ctx)?,
    };
    Ok(connection.insert(live))
}

/// Announces the texts the server said must be shown, in the order it said
/// them, and that it fails to provide some messages.
fn announce_alerts(ctx: &Ctx<'_>, driver: &mut dyn Driver) {
    publish_alerts(ctx, driver.take_alerts());
    if driver.take_incomplete() {
        match ctx.lock() {
            Ok(locked) => locked.publish(Event::MailIncomplete {
                account: ctx.account,
            }),
            Err(error) => log::warn!(
                "account {}: cannot announce that mail is missing: {error}",
                ctx.account
            ),
        }
    }
}

/// Publishes `alerts` as [`Event::ServerAlert`]s.
pub(crate) fn publish_alerts(ctx: &Ctx<'_>, alerts: Vec<String>) {
    if alerts.is_empty() {
        return;
    }
    match ctx.lock() {
        Ok(locked) => {
            for message in alerts {
                locked.publish(Event::ServerAlert {
                    account: ctx.account,
                    message,
                });
            }
        }
        Err(error) => log::warn!(
            "account {}: cannot announce a server alert: {error}",
            ctx.account
        ),
    }
}

/// What storage already has of what `request` asks for.
fn stored(ctx: &Ctx<'_>, request: &Request) -> Result<Option<Reply>, Error> {
    driver::stored_reply(&*ctx.lock()?, request)
}

#[cfg(test)]
fn test_connection(shared: &Shared, account: AccountId, live: Box<dyn Driver>) -> Connected {
    let row = shared.lock().unwrap().account(account).unwrap().unwrap();
    Connected {
        live,
        target: SearchTarget {
            account,
            address: row.address,
            settings: row.settings.unwrap_or_else(crate::testing::settings),
        },
    }
}

#[cfg(test)]
mod alert_tests;

#[cfg(test)]
mod oauth_tests;

#[cfg(test)]
mod poll_tests {
    use super::*;

    #[test]
    fn a_server_that_wants_more_time_between_polls_gets_it() {
        let minute = Duration::from_secs(60);
        let quarter_hour = Duration::from_secs(15 * 60);
        assert_eq!(poll_wait(minute, None), minute);
        assert_eq!(poll_wait(minute, Some(quarter_hour)), quarter_hour);
        // The configured interval is never shortened.
        assert_eq!(poll_wait(quarter_hour, Some(minute)), quarter_hour);
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn outbox_deadline_selects_the_nearest_future_entry() {
        let phases = [
            OutboxPhase::LocalHold {
                until: 101,
                limited: 0,
            },
            OutboxPhase::UndoWindow { until: 100 },
            OutboxPhase::ServerPending {
                submission: "server".into(),
                until: 104,
                cancel: false,
                return_to_editor: false,
            },
        ];
        assert_eq!(
            outbox_wake_delay(phases.into_iter(), 100, 100),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn outbox_deadline_counts_the_copies_a_rate_limit_holds() {
        use crate::Storage as _;

        let fixture = crate::testing::Fixture::new();
        let account = fixture.configured_account("ada@example.com").id;
        let mut storage = fixture.storage.clone();
        let entry = storage
            .enqueue_outbox_copies(
                crate::NewOutbox {
                    compose: fluxmail_proto::ComposeId(1),
                    account,
                    kind: fluxmail_proto::OutboxKind::Send,
                    phase: OutboxPhase::Filed(None),
                    raw: Vec::new(),
                    envelope: crate::Envelope::new("ada@example.com", Vec::new()),
                    subject: String::new(),
                    to: Vec::new(),
                    replaces: None,
                    reply_of: None,
                    forward_of: None,
                    receipt_for: None,
                    queued_at: 0,
                    schedule: None,
                },
                vec![crate::NewCopy {
                    recipient: "carol@example.net".to_owned(),
                    raw: Vec::new(),
                }],
            )
            .unwrap();
        assert_eq!(outbox_wake_delay(waits(entry.clone()), 100, 100), None);

        let held = CopyState::Held {
            until: 107,
            limited: 1,
        };
        let entry = storage
            .set_outbox_copy(entry.item.id, "carol@example.net", &held)
            .unwrap()
            .unwrap();
        assert_eq!(
            outbox_wake_delay(waits(entry), 100, 100),
            Some(Duration::from_secs(7))
        );
    }

    #[test]
    fn outbox_deadline_wakes_once_when_a_hold_expires_mid_drain() {
        let hold = OutboxPhase::LocalHold {
            until: 101,
            limited: 0,
        };
        assert_eq!(
            outbox_wake_delay(std::iter::once(hold.clone()), 100, 102),
            Some(Duration::ZERO)
        );
        assert_eq!(outbox_wake_delay(std::iter::once(hold), 102, 102), None);
    }

    #[test]
    fn outbox_deadline_rechecks_expired_submissions_and_cancellation() {
        for (until, cancel) in [(99, false), (101, true)] {
            let pending = OutboxPhase::ServerPending {
                submission: "server".into(),
                until,
                cancel,
                return_to_editor: false,
            };
            assert_eq!(
                outbox_wake_delay(std::iter::once(pending), 100, 100),
                Some(Duration::from_secs(30))
            );
        }
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::*;

    #[test]
    fn default_cadence_uses_engine_full_and_inbox_intervals() {
        let (full, inbox) = poll_cadence(
            Duration::from_secs(120),
            Duration::from_secs(60),
            None,
            None,
        );
        assert_eq!(full, Duration::from_secs(120));
        assert_eq!(inbox, Some(Duration::from_secs(60)));
    }

    #[test]
    fn custom_interval_shorter_than_full_poll_drives_inbox_poll() {
        let (full, inbox) = poll_cadence(
            Duration::from_secs(120),
            Duration::from_secs(60),
            Some(Duration::from_secs(30)),
            None,
        );
        assert_eq!(full, Duration::from_secs(120));
        assert_eq!(inbox, Some(Duration::from_secs(30)));
    }

    #[test]
    fn custom_interval_longer_than_full_poll_stretches_full_poll_without_extra_inbox_poll() {
        let (full, inbox) = poll_cadence(
            Duration::from_secs(120),
            Duration::from_secs(60),
            Some(Duration::from_secs(300)),
            None,
        );
        assert_eq!(full, Duration::from_secs(300));
        assert_eq!(inbox, None);
    }

    #[test]
    fn driver_minimum_poll_interval_clamps_custom_override() {
        let (full, inbox) = poll_cadence(
            Duration::from_secs(120),
            Duration::from_secs(60),
            Some(Duration::from_secs(30)),
            Some(Duration::from_secs(180)),
        );
        assert_eq!(full, Duration::from_secs(180));
        assert_eq!(inbox, None);
    }
}
