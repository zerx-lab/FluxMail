//! Runs queued work. Checkpoint every operation that can succeed despite a lost reply.

use std::time::Duration;

use fluxmail_proto::{
    Account, EmailAddress, Event, Failure, FailureKind, MailboxId, MailboxRole, MessageFlags,
    MessageId, OutboxId, OutboxKind, OutboxState, ReceiptKind, ReplySource, ServerSettings,
};

use super::invitation::{dispatch, organizer, remember_sent_invitation};
use super::relay::{Failed, Relay, Route};
use super::{
    MDN_SENT, announce_outbox, answer_lost, cannot_hide_recipients, configured, delivers_copies,
    finish_cancel,
};
use crate::compose::{self, receipt_note};
use crate::driver::imap::structure;
use crate::driver::{self, credentials};
use crate::engine::place::announce_mailboxes;
use crate::engine::{contacts, moves, notify};
use crate::ops::{self, Op, Origin};
use crate::shared::{Ctx, Locked};
use crate::{
    AuthErrorKind, BodyPart, CatenatePart, CopyState, Envelope, Error, HiddenCopy, Login,
    MailSession, MailboxRecord, MessageUrl, NewMessage, OutboxCopy, OutboxEntry, OutboxPhase,
    PartEncoding, RemoteError, RemoteErrorKind, RemoteReceipt, StoreSession, StoredMailbox,
    SubmissionStatus, ThreadLinks, TokenPurpose, Uid, UrlAccess, parse, retry,
};

struct Delivery {
    entry: OutboxEntry,
    account: Account,
}

/// What a pass over the outbox leaves to the sync.
#[derive(Default)]
pub(crate) struct Drained {
    /// Changes were queued that a replay should send at once.
    pub(crate) changed: bool,
    /// An entry waits until what is queued for the draft it replaces has
    /// been replayed.
    pub(crate) held_back: bool,
    /// An entry could not reach its server and no deadline of its own says
    /// when to try again: the least wait a server asked for, if any did.
    pub(crate) unreachable: Option<Duration>,
}

/// Attempts each eligible entry once. Call it after the queued operations
/// were replayed; [`drain_ahead`] runs at any other time.
pub(crate) fn drain(ctx: &Ctx<'_>, between: impl FnMut() -> bool) -> Result<Drained, Error> {
    pass(ctx, false, between)
}

/// [`drain`] without a replay before it: an entry that replaces a draft with
/// a change still queued (a move, say) is left for a later pass, as the
/// server knows the draft by its old place until then.
pub(crate) fn drain_ahead(ctx: &Ctx<'_>, between: impl FnMut() -> bool) -> Result<Drained, Error> {
    pass(ctx, true, between)
}

fn pass(ctx: &Ctx<'_>, ahead: bool, mut between: impl FnMut() -> bool) -> Result<Drained, Error> {
    let entries = ctx.lock()?.outbox(Some(ctx.account))?;
    let mut drained = Drained::default();
    // One SMTP session serves the round, and ends with it.
    let mut relay = Relay::default();
    for entry in entries {
        if !between() {
            break;
        }
        if ahead && is_due(&entry, ctx.shared.clock.now()) && follows_queued_change(ctx, &entry)? {
            drained.held_back = true;
            continue;
        }
        let id = entry.item.id;
        let Some(Delivery { entry, account }) = claim(ctx, id)? else {
            continue;
        };
        match deliver(ctx, &account, &entry, &mut relay) {
            Ok(delivered) => drained.changed |= delivered,
            Err(Error::SyncStopped) => break,
            Err(error) => {
                let unreachable = is_unreachable(&error);
                let asked = retry::requested_by(&error);
                mark_failed(ctx, &entry, error)?;
                if unreachable && waits_for_a_pass(ctx, id)? {
                    let asked = Some(asked.unwrap_or_default());
                    drained.unreachable = drained.unreachable.max(asked);
                }
            }
        }
    }
    Ok(drained)
}

fn is_unreachable(error: &Error) -> bool {
    match error {
        Error::Remote(remote) => remote.kind == RemoteErrorKind::Unreachable,
        Error::Auth(auth) => auth.kind == AuthErrorKind::Unreachable,
        _ => false,
    }
}

/// Whether the next pass tries the entry again, whenever that is: it did not
/// fail for good, and no hold or check of the server sets a time.
fn waits_for_a_pass(ctx: &Ctx<'_>, id: OutboxId) -> Result<bool, Error> {
    let entry = ctx.lock()?.outbox_entry(id)?;
    Ok(entry.is_some_and(|entry| {
        !matches!(
            entry.phase,
            OutboxPhase::ServerPending { .. } | OutboxPhase::HoldSubmitting { retry: true, .. }
        ) && is_due(&entry, ctx.shared.clock.now())
    }))
}

/// Whether the draft `entry` replaces has a change queued for the server.
/// Taking a message back touches no draft and never waits.
fn follows_queued_change(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<bool, Error> {
    let Some(replaces) = entry.replaces else {
        return Ok(false);
    };
    if matches!(entry.phase, OutboxPhase::ServerPending { cancel: true, .. }) {
        return Ok(false);
    }
    let storage = ctx.lock()?;
    Ok(ops::busy(&*storage, ctx.account)?.contains(&replaces))
}

/// Whether there is something to do for `entry` at `now`: no hold runs, and
/// it did not fail for good.
fn is_due(entry: &OutboxEntry, now: i64) -> bool {
    if entry.item.state == OutboxState::Returned {
        return false;
    }
    match &entry.phase {
        // Polling does not clear a failed cancellation or exclude a new cancel request.
        OutboxPhase::ServerPending { until, cancel, .. } => return *cancel || *until <= now,
        OutboxPhase::LocalHold { until, .. } | OutboxPhase::ServerHeld { until }
            if *until > now =>
        {
            return false;
        }
        _ => {}
    }
    // One copy that ran into a rate limit holds the others back too.
    let limited = entry
        .copies
        .iter()
        .any(|copy| matches!(copy.state, CopyState::Held { until, .. } if until > now));
    let failed = matches!(&entry.item.state, OutboxState::Failed(failure)
        if !matches!(failure.kind, FailureKind::Unavailable | FailureKind::RateLimited));
    !limited && !failed
}

/// Only a fresh submission needs a current sender. Never lose track of a
/// server hold, a partial delivery or a filing by treating it as unsent.
pub(super) fn verify_submission(
    storage: &Locked<'_>,
    entry: &OutboxEntry,
    now: i64,
) -> Result<(), Error> {
    dispatch::verify(storage, entry)?;
    organizer::revision::verify_submission(storage, entry, now)?;
    if entry.item.kind != OutboxKind::Send
        || super::made_by_engine(entry)
        || entry.item.accepted
        || entry.delivered
        || !matches!(
            entry.phase,
            OutboxPhase::Ready
                | OutboxPhase::UndoWindow { .. }
                | OutboxPhase::LocalHold { .. }
                | OutboxPhase::Staged {
                    submitting: false,
                    ..
                }
        )
    {
        return Ok(());
    }
    // Compare the actual envelope, including any selected server identity.
    // Changing the default must neither redirect nor invalidate queued mail.
    let account = entry.item.account;
    let identities = storage.identities(Some(account))?;
    let matches_sender =
        |address: &EmailAddress| compose::wire_address(address.as_str()) == entry.envelope.from;
    let remote = entry.envelope.identity.as_deref();
    let valid = if identities.is_empty() && remote.is_none() {
        // The account address is the implicit identity until the first
        // identity has been created.
        matches_sender(&configured(&**storage, account)?.address)
    } else {
        identities.iter().any(|identity| {
            matches_sender(&identity.address)
                && remote.is_none_or(|id| identity.remote_id.as_deref() == Some(id))
        })
    };
    if !valid {
        return Err(super::sender_changed());
    }
    Ok(())
}

/// Claims work under one lock, against cancellation or explicit retry.
fn claim(ctx: &Ctx<'_>, id: OutboxId) -> Result<Option<Delivery>, Error> {
    let mut storage = ctx.lock()?;
    let Some(entry) = storage.outbox_entry(id)? else {
        return Ok(None);
    };
    let now = ctx.shared.clock.now();
    // Resume across the crash window between a durable acceptance and its
    // auxiliary history write. An irrevocable server hold counts only once
    // its release time has passed, even if filing the copy then fails.
    let released = matches!(entry.phase, OutboxPhase::ServerHeld { until } if until <= now);
    dispatch::confirmed(&mut storage, &entry)?;
    if entry.item.accepted || (entry.item.kind == OutboxKind::Send && (entry.delivered || released))
    {
        finish_attachment_send(&mut storage, id);
    }
    if !is_due(&entry, now) {
        return Ok(None);
    }
    // Never let a stale sender or invitation block other mail. An uncertain
    // delivery keeps its original checkpoint and must be reconciled first.
    if !answer_lost(&entry)
        && let Err(error) = verify_submission(&storage, &entry, now)
    {
        if !matches!(error, Error::CalendarChanged | Error::OutgoingInvalid(_)) {
            return Err(error);
        }
        storage.set_outbox_state(id, &OutboxState::Failed(Failure::from(error)))?;
        announce_outbox(&storage)?;
        return Ok(None);
    }
    let account = configured(&*storage, entry.item.account)?;
    if matches!(entry.phase, OutboxPhase::ServerPending { .. }) {
        return Ok(Some(Delivery { entry, account }));
    }
    let changed = entry.item.state != OutboxState::Working;
    let entry = storage
        .set_outbox_state(id, &OutboxState::Working)?
        .ok_or(Error::OutboxNotFound(id))?;
    if changed {
        announce_outbox(&storage)?;
    }
    Ok(Some(Delivery { entry, account }))
}

/// The next step after claiming an entry. `File` and `Complete` never submit
/// a message. The claim has already checked the timing of an established hold.
enum DeliveryAction<'a> {
    Hold(i64),
    Reconcile(&'a String, i64, bool),
    /// Ask the server what became of a hold before submitting again: until
    /// when it was to hold the message, and whether the person knows that it
    /// had no record of it.
    Recheck(i64, bool),
    Complete,
    File,
    Submit(Option<&'a OutboxCopy>),
    Cache(&'a OutboxCopy),
    FindCopy(&'a OutboxCopy),
    UnconfirmedCopy,
    UnconfirmedSend,
}

/// The time of a scheduled send whose handover to the server was put off:
/// until then the server is asked again to hold it, and it is not sent.
fn handover_time(entry: &OutboxEntry, now: i64) -> Option<i64> {
    let put_off = matches!(entry.phase, OutboxPhase::LocalHold { limited: 1.., .. });
    scheduled_after(entry, now).filter(|_| put_off)
}

/// The time the person chose for the message, while it is after `now`.
fn scheduled_after(entry: &OutboxEntry, now: i64) -> Option<i64> {
    entry
        .schedule
        .map(|schedule| schedule.at)
        .filter(|at| *at > now)
}

fn delivery_action(phase: &OutboxPhase, sending: bool, smtp: bool) -> DeliveryAction<'_> {
    match phase {
        OutboxPhase::Ready | OutboxPhase::LocalHold { .. } => {
            if sending {
                DeliveryAction::Submit(None)
            } else {
                DeliveryAction::File
            }
        }
        OutboxPhase::UndoWindow { until } => DeliveryAction::Hold(*until),
        OutboxPhase::ServerPending {
            submission,
            until,
            cancel,
            ..
        } => DeliveryAction::Reconcile(submission, *until, *cancel),
        OutboxPhase::ServerHeld { .. } => {
            if smtp {
                DeliveryAction::File
            } else {
                DeliveryAction::Complete
            }
        }
        OutboxPhase::Submitted => DeliveryAction::File,
        OutboxPhase::Filed(None) | OutboxPhase::FiledReplacing(None) => DeliveryAction::Complete,
        OutboxPhase::Filed(Some(copy)) | OutboxPhase::FiledReplacing(Some(copy)) => {
            DeliveryAction::Cache(copy)
        }
        OutboxPhase::Appending(Some(copy @ OutboxCopy::Imap { .. })) => {
            DeliveryAction::FindCopy(copy)
        }
        OutboxPhase::Appending(_) => DeliveryAction::UnconfirmedCopy,
        OutboxPhase::HoldSubmitting {
            until,
            retry: true,
            unknown,
        } => DeliveryAction::Recheck(*until, *unknown),
        OutboxPhase::Submitting | OutboxPhase::HoldSubmitting { .. } => {
            DeliveryAction::UnconfirmedSend
        }
        OutboxPhase::Staged { copy, submitting } => {
            if *submitting {
                DeliveryAction::UnconfirmedSend
            } else if sending {
                DeliveryAction::Submit(Some(copy))
            } else {
                DeliveryAction::File
            }
        }
    }
}

fn deliver(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let id = entry.item.id;
    let settings = account
        .settings
        .as_ref()
        .ok_or(Error::AccountNotConfigured(account.id))?;
    let sending = entry.item.kind == OutboxKind::Send;
    let read_raw = || ctx.lock()?.outbox_raw(id)?.ok_or(Error::OutboxNotFound(id));
    let flags = MessageFlags {
        seen: true,
        draft: !sending,
        ..MessageFlags::default()
    };
    let file_copy = |raw: &[u8]| {
        let role = if sending {
            MailboxRole::Sent
        } else {
            MailboxRole::Drafts
        };
        let mailbox = destination(ctx, account, settings, role)?;
        append(ctx, account, entry, raw, settings, &mailbox, flags)
    };
    let waiting = entry
        .copies
        .iter()
        .any(|copy| matches!(copy.state, CopyState::Waiting | CopyState::Held { .. }));
    // The recipients still to go may have been given up: no submission has
    // recorded what the others were sent.
    // Also replay a local meeting if the process stopped between acceptance
    // and recording the organizer, or a server hold has just expired.
    if (entry.reached && entry.phase.accepted()) || organizer::ready(entry, ctx.shared.clock.now())
    {
        remember_sent_invitation(ctx, entry)?;
    }
    // The account may have moved to another server since the send.
    if waiting && !delivers_copies(settings) {
        return Err(cannot_hide_recipients());
    }
    // Only a release time that has passed makes a held message due: the
    // server has sent it, whatever becomes of the sent copy.
    if matches!(entry.phase, OutboxPhase::ServerHeld { .. }) && settings.smtp().is_some() {
        set_phase(ctx, id, &OutboxPhase::Submitted)?;
    }
    // The copies go out once the server has the message, whatever becomes of
    // the sent copy; the entry is done when none is left.
    let mut copies = if sending && entry.phase.accepted() {
        send_copies(ctx, account, entry, settings, relay)
    } else {
        Ok(())
    };
    let action = match handover_time(entry, ctx.shared.clock.now()) {
        Some(at) => DeliveryAction::Hold(at),
        None => delivery_action(&entry.phase, sending, settings.smtp().is_some()),
    };
    let (raw, copy) = match action {
        DeliveryAction::Hold(until) => {
            return start_hold(ctx, account, entry, settings, until, relay);
        }
        DeliveryAction::Reconcile(submission, until, cancel) => {
            return reconcile_submission(ctx, account, entry, settings, submission, until, cancel);
        }
        DeliveryAction::Recheck(until, unknown) => {
            return recheck_hold(ctx, account, entry, settings, until, unknown, relay);
        }
        DeliveryAction::Complete => {
            copies?;
            complete(ctx, account, entry, settings, None)?;
            return Ok(true);
        }
        DeliveryAction::File => {
            let raw = read_raw()?;
            let copy = file_copy(&raw)?;
            (raw, Some(copy))
        }
        DeliveryAction::Submit(staged) => {
            let raw = read_raw()?;
            let submitted = if only_copies(entry) {
                copies = send_copies(ctx, account, entry, settings, relay);
                let sent = ctx
                    .lock()?
                    .outbox_entry(id)?
                    .is_some_and(|current| current.phase.accepted());
                if !sent {
                    // Nobody is known to have it: there is nothing to keep.
                    return copies.map(|()| false);
                }
                Submit::File
            } else {
                let submitted = submit(ctx, account, entry, &raw, settings, relay, staged)?;
                copies = send_copies(ctx, account, entry, settings, relay);
                submitted
            };
            let copy = match submitted {
                Submit::File => Some(file_copy(&raw)?),
                Submit::Done => None,
                Submit::Filed(copy) => Some(copy),
            };
            (raw, copy)
        }
        DeliveryAction::Cache(copy) => (read_raw()?, Some(copy.clone())),
        DeliveryAction::FindCopy(copy) => {
            let raw = read_raw()?;
            let Some(copy) = resolve_imap(ctx, account, &raw, settings, copy.clone())? else {
                // The server answered that it has no such message: the
                // connection was lost before the copy was stored. The next
                // round looks once more, for a server that lists a message
                // late, and stores the copy when it is still missing.
                set_phase(ctx, id, &before_copy(entry))?;
                return Err(RemoteError::new(
                    RemoteErrorKind::Deferred,
                    "the server did not store the copy",
                )
                .into());
            };
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
            (raw, Some(copy))
        }
        DeliveryAction::UnconfirmedCopy => {
            return Err(protocol("the previous append may have succeeded"));
        }
        DeliveryAction::UnconfirmedSend => {
            return Err(protocol("the previous submission may have succeeded"));
        }
    };
    let copy = match copy {
        Some(
            copy @ OutboxCopy::Imap {
                mailbox,
                validity,
                uid,
                ..
            },
        ) if uid.is_none()
            || ctx
                .lock()?
                .mailbox(mailbox)?
                .and_then(|stored| stored.uid_validity)
                .is_some_and(|current| current != validity) =>
        {
            let copy = resolve_imap(ctx, account, &raw, settings, copy)?.ok_or_else(|| {
                protocol("the appended message could not be identified by its Message-ID")
            })?;
            // A swap the server already made stays recorded across the fix-up.
            let replacing = ctx
                .lock()?
                .outbox_entry(id)?
                .is_some_and(|entry| matches!(entry.phase, OutboxPhase::FiledReplacing(_)));
            set_phase(ctx, id, &filed(Some(copy.clone()), replacing))?;
            Some(copy)
        }
        copy => copy,
    };
    copies?;
    complete(
        ctx,
        account,
        entry,
        settings,
        copy.map(|copy| (copy, raw, flags)),
    )?;
    Ok(true)
}

/// Whether every recipient gets a copy of their own: the message itself is
/// only kept among the sent ones, and is sent once a copy is.
fn only_copies(entry: &OutboxEntry) -> bool {
    entry.envelope.recipients.is_empty() && !entry.copies.is_empty()
}

/// Sends the copies still waiting, each to its recipient alone. Fails while
/// any has not arrived; the ones that did are not sent again.
fn send_copies(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    relay: &mut Relay,
) -> Result<(), Error> {
    let mut deferred = None;
    let mut missing = false;
    let mut unsent = only_copies(entry) && !entry.phase.accepted();
    for copy in &entry.copies {
        let delivered = match copy.state {
            CopyState::Delivered => true,
            CopyState::Discarded => false,
            CopyState::Submitting | CopyState::Refused(_) => {
                missing = true;
                false
            }
            CopyState::Waiting | CopyState::Held { .. } => {
                match send_copy(ctx, account, entry, settings, relay, &copy.recipient) {
                    Ok(delivered) => {
                        missing |= !delivered;
                        delivered
                    }
                    // Put off for this recipient; the others may get theirs.
                    Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Deferred => {
                        let error = Error::Remote(error);
                        hold_copy(ctx, entry.item.id, copy, &error)?;
                        deferred = Some(error);
                        false
                    }
                    Err(error) => {
                        hold_copy(ctx, entry.item.id, copy, &error)?;
                        return Err(error);
                    }
                }
            }
        };
        // At once: from here on the message can no longer be taken back.
        if delivered && unsent {
            mark_submitted(ctx, entry, &OutboxPhase::Submitted, None)?;
            unsent = false;
        }
    }
    if let Some(error) = deferred {
        return Err(error);
    }
    if missing {
        // Who they are is on the entry, for the sender alone.
        return Err(protocol("not every Bcc recipient got the message"));
    }
    Ok(())
}

/// Holds `copy` for as long as a rate limit or a refusal for now asks; any
/// other `error` leaves it to the next round.
fn hold_copy(ctx: &Ctx<'_>, id: OutboxId, copy: &HiddenCopy, error: &Error) -> Result<(), Error> {
    let limited = match copy.state {
        CopyState::Held { limited, .. } => limited.saturating_add(1),
        _ => 1,
    };
    if let Some(wait) = retry_wait(error, limited) {
        let until = wake_at(ctx.shared.clock.now(), wait);
        ctx.lock()?
            .set_outbox_copy(id, &copy.recipient, &CopyState::Held { until, limited })?;
    }
    Ok(())
}

/// Sends `recipient` the copy of their own. Whether it arrived: one that was
/// refused, or whose answer was lost, waits for the person. An error leaves
/// the copy to be sent by a later round.
fn send_copy(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    relay: &mut Relay,
    recipient: &str,
) -> Result<bool, Error> {
    let id = entry.item.id;
    let raw = ctx
        .lock()?
        .outbox_copy_raw(id, recipient)?
        .ok_or(Error::OutboxNotFound(id))?;
    let mut envelope = entry.envelope.clone();
    envelope.recipients = vec![recipient.to_owned()];
    envelope.stored_parts.clear();
    let record = |state: CopyState| -> Result<(), Error> {
        let mut storage = ctx.lock()?;
        if state == CopyState::Submitting && only_copies(entry) && !entry.item.accepted {
            // A preceding blind copy may already have gone out.
            let current = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
            verify_submission(&storage, &current, ctx.shared.clock.now())?;
        }
        let current = storage.set_outbox_copy(id, recipient, &state)?;
        // A Bcc-only send has no main submission. Record its first actual
        // delivery before the separate phase checkpoint.
        if state == CopyState::Delivered
            && only_copies(entry)
            && !entry.item.accepted
            && current.is_some_and(|current| current.item.accepted)
        {
            finish_attachment_send(&mut storage, id);
        }
        Ok(())
    };
    let sent = if let Some(endpoint) = settings.smtp() {
        let route = Route {
            ctx,
            account,
            settings,
            endpoint,
        };
        let limit = relay.features(&route)?.max_size;
        match within_limit(&raw, limit) {
            Ok(()) => {
                record(CopyState::Submitting)?;
                relay.send(&route, id, &envelope, &raw)
            }
            Err(error) => Err(Failed {
                error,
                safe_to_retry: true,
            }),
        }
    } else {
        let mut session = store_session(ctx, account, settings)?;
        let staging = sent_folder(ctx, session.as_mut())?;
        let sent = match within_limit(&raw, session.features().max_upload) {
            Ok(()) => {
                record(CopyState::Submitting)?;
                // The sender keeps the message, not the copies.
                session
                    .submit_unfiled(&raw, &envelope, &staging)
                    .map_err(|error| Failed {
                        safe_to_retry: error.kind != RemoteErrorKind::Unreachable,
                        error: error.into(),
                    })
            }
            Err(error) => Err(Failed {
                error,
                safe_to_retry: true,
            }),
        };
        session.close();
        sent
    };
    match sent {
        Ok(()) => {
            record(CopyState::Delivered)?;
            Ok(true)
        }
        Err(failed) if !failed.safe_to_retry => Ok(false),
        Err(failed) if refused(&failed.error) => {
            record(CopyState::Refused(Failure::from(failed.error)))?;
            Ok(false)
        }
        Err(failed) => {
            record(CopyState::Waiting)?;
            Err(failed.error)
        }
    }
}

/// Whether the server will not take the message as it is, now or later.
fn refused(error: &Error) -> bool {
    match error {
        Error::TooLarge { .. } => true,
        Error::Remote(error) => matches!(
            error.kind,
            RemoteErrorKind::Protocol
                | RemoteErrorKind::Unsupported
                | RemoteErrorKind::InvalidInput
                | RemoteErrorKind::Denied
                | RemoteErrorKind::OverQuota
        ),
        _ => false,
    }
}

fn complete(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    copy: Option<(OutboxCopy, Vec<u8>, MessageFlags)>,
) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let saved = match copy {
        Some((copy, raw, flags)) => cache(&mut storage, account, entry, copy, raw, flags)?,
        None => None,
    };
    if entry.item.kind == OutboxKind::Send
        && settings.smtp().is_none()
        && let Some(sent) = listed_destination(&storage, ctx.account, MailboxRole::Sent)?
    {
        ctx.shared.request_mailbox(ctx.account, sent.mailbox.id);
    }
    let mut reply_of = entry.reply_of;
    for (original, answer) in [(entry.reply_of, true), (entry.forward_of, false)] {
        let Some(original) = original else { continue };
        let mut location = storage.message_location(original)?;
        if location.is_none()
            && answer
            && entry.reply_source() == Some(ReplySource::Original(original))
        {
            // A label may have disappeared while filing the Sent copy.
            // Only its replacement on this same queued reply is evidence.
            // Read metadata alone, and only if the original is gone.
            reply_of = storage.outbox_entry(entry.item.id)?.and_then(|current| {
                if current.item.id == entry.item.id
                    && current.item.account == entry.item.account
                    && current.item.compose == entry.item.compose
                    && let Some(ReplySource::Original(held)) = current.reply_source()
                    && held != original
                {
                    Some(held)
                } else {
                    None
                }
            });
            if let Some(held) = reply_of {
                location = storage.message_location(held)?;
            }
        }
        if let Some(location) = location
            && location.account != ctx.account
        {
            ctx.shared
                .send(location.account, crate::shared::Control::PushFlags);
        }
    }
    if entry.item.kind == OutboxKind::Send {
        file_forwarded(ctx, &mut storage, entry)?;
    }
    finish(
        &mut storage,
        account,
        entry,
        reply_of,
        saved,
        ctx.shared.clock.now(),
    )
}

/// Whether the account's server holds a message and gives it back: JMAP, in
/// a submission with a delay, and Graph, in the Outbox until the time it is
/// to be sent at.
fn takes_back(settings: &ServerSettings) -> bool {
    matches!(settings, ServerSettings::Jmap(_) | ServerSettings::Graph(_))
}

fn start_hold(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    until: i64,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let remaining = until.saturating_sub(ctx.shared.clock.now());
    // A server would hold the message apart from its copies: they are taken
    // back, and leave, together.
    if remaining <= 0 || !entry.copies.is_empty() {
        return hold_locally(ctx, account, entry, until, relay);
    }
    if !takes_back(settings) {
        return if entry.schedule.is_some_and(|schedule| schedule.server_hold) {
            hold_on_server(ctx, account, entry, settings, until, relay)
        } else {
            hold_locally(ctx, account, entry, until, relay)
        };
    }
    let mut session = match store_session(ctx, account, settings) {
        Ok(session) => session,
        Err(Error::Remote(_) | Error::Auth(_)) => {
            return hold_locally(ctx, account, entry, until, relay);
        }
        Err(error) => return Err(error),
    };
    let limit = i64::from(session.max_delayed_send());
    if limit < until.saturating_sub(ctx.shared.clock.now()) {
        let features = session.features();
        session.close();
        // Past the delay the server lets a person take back, a server that
        // holds until a time (FUTURERELEASE) keeps the message, when the
        // person accepted that nothing then takes it back.
        return if features.deferred_send && entry.schedule.is_some_and(|plan| plan.server_hold) {
            hold_on_server(ctx, account, entry, settings, until, relay)
        } else {
            hold_locally(ctx, account, entry, until, relay)
        };
    }
    let sent = sent_folder(ctx, session.as_mut())?;
    let id = entry.item.id;
    let (raw, seconds) = {
        let mut storage = ctx.lock()?;
        if configured(&*storage, account.id)?.settings.as_ref() != Some(settings) {
            return Err(Error::SyncStopped);
        }
        let remaining = until.saturating_sub(ctx.shared.clock.now());
        if remaining > limit {
            drop(storage);
            session.close();
            return hold_locally(ctx, account, entry, until, relay);
        }
        let seconds = u32::try_from(remaining).unwrap_or(0);
        let Some(raw) = storage.outbox_raw(id)? else {
            return Ok(false); // Canceled during the capability check.
        };
        if let Err(error) = within_limit(&raw, session.features().max_upload) {
            drop(storage);
            session.close();
            return Err(error);
        }
        let phase = if seconds == 0 {
            OutboxPhase::Submitting
        } else {
            hold_submitting(until)
        };
        verify_submission(&storage, entry, ctx.shared.clock.now())?;
        checkpoint(&mut storage, id, &phase)?;
        (raw, seconds)
    };
    if seconds == 0 {
        if let Err(error) = session.submit(&raw, &entry.envelope, Some(&sent)) {
            session.close();
            release(ctx, id, &OutboxPhase::Ready, &error)?;
            return Err(error.into());
        }
        let result = settle_submission(ctx, account, entry, settings, SubmissionStatus::Final);
        session.close();
        return result;
    }
    // Graph counts a hold in clock time: the moment goes with the message.
    let graph_envelope;
    let envelope = if matches!(settings, ServerSettings::Graph(_)) {
        graph_envelope = entry.envelope.clone().with_hold_until(until);
        &graph_envelope
    } else {
        &entry.envelope
    };
    let taken = session.submit_delayed(&raw, envelope, Some(&sent), seconds);
    let Some((submission, status)) = handed(ctx, id, until, taken)? else {
        session.close();
        return hold_locally(ctx, account, entry, until, relay);
    };
    let result = if status == SubmissionStatus::Pending {
        let mut storage = ctx.lock()?;
        storage.set_outbox_progress(
            id,
            Some(&OutboxState::Queued),
            Some(&OutboxPhase::ServerPending {
                submission,
                until,
                cancel: false,
                return_to_editor: false,
            }),
        )?;
        announce_outbox(&storage)?;
        Ok(false)
    } else {
        settle_submission(ctx, account, entry, settings, status)
    };
    session.close();
    result
}

/// How a server took a message it was asked to hold.
enum Handoff {
    /// It holds the message and releases it at the time asked.
    Held,
    /// It cannot, or cannot now: the message stays held on this device.
    Declined,
    /// The entry was canceled while the server was being asked.
    Canceled,
}

/// Hands the message to a server that holds it until `until` with no way to
/// take it back: SMTP with FUTURERELEASE (RFC 4865) or a Graph deferred
/// send. A server that cannot hold it that long, or cannot be reached, leaves
/// the message to be held on this device.
fn hold_on_server(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    until: i64,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let envelope = entry.envelope.clone().with_hold_until(until);
    let handoff = match settings.smtp() {
        Some(endpoint) => {
            let route = Route {
                ctx,
                account,
                settings,
                endpoint,
            };
            hand_to_smtp(&route, entry, &envelope, until, relay)?
        }
        None => hand_to_store(ctx, account, entry, settings, &envelope, until)?,
    };
    match handoff {
        Handoff::Held => mark_held(ctx, entry, until),
        Handoff::Declined => hold_locally(ctx, account, entry, until, relay),
        Handoff::Canceled => Ok(false),
    }
}

/// Records that the server has the message and releases it at `until`.
fn mark_held(ctx: &Ctx<'_>, entry: &OutboxEntry, until: i64) -> Result<bool, Error> {
    mark_submitted(
        ctx,
        entry,
        &OutboxPhase::ServerHeld { until },
        Some(&OutboxState::Queued),
    )?;
    announce_outbox(&ctx.lock()?)?;
    Ok(false)
}

fn hand_to_smtp(
    route: &Route<'_, '_>,
    entry: &OutboxEntry,
    envelope: &Envelope,
    until: i64,
    relay: &mut Relay,
) -> Result<Handoff, Error> {
    let ctx = route.ctx;
    let features = match relay.features(route) {
        Ok(features) => features,
        Err(Error::Remote(_) | Error::Auth(_)) => return Ok(Handoff::Declined),
        Err(error) => return Err(error),
    };
    let now = ctx.shared.clock.now();
    // The server holds one transaction: a message for more recipients than it
    // takes at once is held here, and goes out in groups.
    if !features
        .future_release
        .is_some_and(|limit| limit.allows(now, until))
        || features.group_len(&envelope.recipients) < envelope.recipients.len()
    {
        return Ok(Handoff::Declined);
    }
    let id = entry.item.id;
    let Some(raw) = ctx.lock()?.outbox_raw(id)? else {
        return Ok(Handoff::Canceled);
    };
    within_limit(&raw, features.max_size)?;
    submitting_entry(ctx, entry, &OutboxPhase::Submitting)?;
    let sent = match relay.send(route, id, envelope, &raw) {
        Ok(()) => Ok(()),
        // The refusal showed that the server takes fewer recipients at once
        // than the message has.
        Err(_) if relay.splits(&envelope.recipients) => return Ok(Handoff::Declined),
        Err(Failed {
            error: Error::Remote(remote),
            ..
        }) => Err(remote),
        Err(failed) => return Err(failed.error),
    };
    Ok(match handed(ctx, id, until, sent)? {
        Some(()) => Handoff::Held,
        None => Handoff::Declined,
    })
}

fn hand_to_store(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    envelope: &Envelope,
    until: i64,
) -> Result<Handoff, Error> {
    let mut session = match store_session(ctx, account, settings) {
        Ok(session) => session,
        Err(Error::Remote(_) | Error::Auth(_)) => return Ok(Handoff::Declined),
        Err(error) => return Err(error),
    };
    let features = session.features();
    if !features.deferred_send
        || features
            .hold_limit
            .is_some_and(|limit| !limit.allows(ctx.shared.clock.now(), until))
    {
        session.close();
        return Ok(Handoff::Declined);
    }
    let id = entry.item.id;
    let Some(raw) = ctx.lock()?.outbox_raw(id)? else {
        session.close();
        return Ok(Handoff::Canceled);
    };
    if let Err(error) = within_limit(&raw, features.max_upload) {
        session.close();
        return Err(error);
    }
    // JMAP keeps no copy on its own: the sent copy goes where the account's
    // Sent folder is. Graph files its own.
    let filed_in = if matches!(settings, ServerSettings::Jmap(_)) {
        match sent_folder(ctx, session.as_mut()) {
            Ok(folder) => Some(folder),
            Err(error) => {
                session.close();
                return Err(error);
            }
        }
    } else {
        None
    };
    submitting_entry(ctx, entry, &hold_submitting(until))?;
    let sent = session.submit(&raw, envelope, filed_in.as_deref());
    session.close();
    Ok(match handed(ctx, id, until, sent)? {
        Some(()) => Handoff::Held,
        None => Handoff::Declined,
    })
}

/// The answer of a server asked to hold a message until `until`; `None`
/// when it took nothing and the message is to be held on this device.
fn handed<T>(
    ctx: &Ctx<'_>,
    id: OutboxId,
    until: i64,
    taken: Result<T, RemoteError>,
) -> Result<Option<T>, Error> {
    match taken {
        Ok(taken) => Ok(Some(taken)),
        // The server cannot hold it, or takes no requests now. This device
        // can hold it without asking anyone.
        Err(error)
            if matches!(
                error.kind,
                RemoteErrorKind::Unsupported
                    | RemoteErrorKind::RateLimited
                    | RemoteErrorKind::Paced
            ) =>
        {
            Ok(None)
        }
        Err(error) => {
            release(ctx, id, &OutboxPhase::UndoWindow { until }, &error)?;
            Err(error.into())
        }
    }
}

/// After a failed request to a store: puts the entry back to `phase`, from
/// which the request may be made again. Only
/// [`Unreachable`](RemoteErrorKind::Unreachable) leaves it open whether the
/// server has the message; the checkpoint stays then, and the person decides
/// whether to risk a duplicate.
fn release(
    ctx: &Ctx<'_>,
    id: OutboxId,
    phase: &OutboxPhase,
    error: &RemoteError,
) -> Result<(), Error> {
    if error.kind == RemoteErrorKind::Unreachable {
        return Ok(());
    }
    set_phase(ctx, id, phase)
}

/// Where an entry stands whose copy is not stored yet: a sent message must
/// not be submitted again for want of it.
fn before_copy(entry: &OutboxEntry) -> OutboxPhase {
    match entry.item.kind {
        OutboxKind::Send => OutboxPhase::Submitted,
        OutboxKind::SaveDraft => OutboxPhase::Ready,
    }
}

fn hold_locally(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    until: i64,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let mut storage = ctx.lock()?;
    // The undo window may have been ended while the server was asked.
    let until = match storage
        .outbox_entry(entry.item.id)?
        .map(|current| current.phase)
    {
        Some(OutboxPhase::UndoWindow { until: ended }) => until.min(ended),
        _ => until,
    };
    let waiting = until > ctx.shared.clock.now();
    let state = waiting.then_some(OutboxState::Queued);
    let phase = if waiting {
        OutboxPhase::LocalHold { until, limited: 0 }
    } else {
        OutboxPhase::Ready
    };
    let Some(current) = storage.set_outbox_progress(entry.item.id, state.as_ref(), Some(&phase))?
    else {
        return Ok(false);
    };
    if waiting {
        announce_outbox(&storage)?;
        return Ok(false);
    }
    drop(storage);
    deliver(ctx, account, &current, relay)
}

// A pending poll may have raced with cancellation. Match the specific remote
// submission before acting on state observed after the network round trip.
fn cancel_after_poll(status: SubmissionStatus, claimed: bool, pending: Option<bool>) -> bool {
    matches!(status, SubmissionStatus::Pending) && (claimed || matches!(pending, Some(true)))
}

/// The phase of an entry a server is being asked to hold until `until`.
fn hold_submitting(until: i64) -> OutboxPhase {
    OutboxPhase::HoldSubmitting {
        until,
        retry: false,
        unknown: false,
    }
}

/// Whether the server refused to take a held message back.
fn cannot_unsend(error: &RemoteError) -> bool {
    error.kind == RemoteErrorKind::Protocol && error.message == "cannotUnsend"
}

/// Every submission of the message the server knows of, and what became of
/// it.
fn submissions_of(
    session: &mut dyn StoreSession,
    message_id: Option<&str>,
) -> Result<Vec<(String, SubmissionStatus)>, RemoteError> {
    let Some(message_id) = message_id else {
        return Ok(Vec::new());
    };
    let ids = match session.find_submissions(message_id) {
        // This server can never tell, as SMTP cannot: the person decides.
        Err(error) if error.kind == RemoteErrorKind::Unsupported => Vec::new(),
        found => found?,
    };
    ids.into_iter()
        .map(|id| {
            let status = session.submission_status(&id)?;
            Ok((id, status))
        })
        .collect()
}

/// Sends a message again that a server was asked to hold and may have, its
/// answer having been lost: only once the server has given back all that it
/// holds. One it has sent is done. `unknown`: the person was told that the
/// server has no record of the message, and wants it sent all the same.
/// While the server cannot be asked, nothing is sent.
fn recheck_hold(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    until: i64,
    unknown: bool,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let id = entry.item.id;
    let Some(raw) = ctx.lock()?.outbox_raw(id)? else {
        return Ok(false);
    };
    let message_id = parse::listing(&raw).message_id;
    let mut session = store_session(ctx, account, settings)?;
    let mut found = submissions_of(session.as_mut(), message_id.as_deref())?;
    let (mut taken_back, mut refused) = (Vec::new(), Vec::new());
    let mut insists = unknown;
    if found
        .iter()
        .any(|(_, status)| *status == SubmissionStatus::Pending)
    {
        // The server does have a record: should it have none after it was
        // asked to give the message back, that is news to the person.
        insists = false;
        let asked = OutboxPhase::HoldSubmitting {
            until,
            retry: true,
            unknown: false,
        };
        set_phase(ctx, id, &asked)?;
        for (submission, status) in found {
            if status != SubmissionStatus::Pending {
                continue;
            }
            match session.cancel_submission(&submission) {
                Ok(()) => taken_back.push(submission),
                Err(error) if cannot_unsend(&error) => refused.push(submission),
                Err(error) => return Err(error.into()),
            }
        }
        // One may have gone out meanwhile.
        found = submissions_of(session.as_mut(), message_id.as_deref())?;
    }
    session.close();
    if found.iter().any(|(submission, status)| {
        *status == SubmissionStatus::Pending && !refused.contains(submission)
    }) {
        return Err(RemoteError::new(
            RemoteErrorKind::Deferred,
            "the server still holds the message",
        )
        .into());
    }
    let sent = !refused.is_empty()
        || found
            .iter()
            .any(|(_, status)| *status == SubmissionStatus::Final);
    if sent {
        // A server that gives no hold back calls it final at once.
        let held = until > ctx.shared.clock.now()
            && entry.schedule.is_some_and(|schedule| schedule.server_hold);
        return if held {
            mark_held(ctx, entry, until)
        } else {
            settle_submission(ctx, account, entry, settings, SubmissionStatus::Final)
        };
    }
    // A server may forget a submission as soon as it gave it back.
    let canceled = !(found.is_empty() && taken_back.is_empty())
        && found.iter().all(|(submission, status)| {
            *status == SubmissionStatus::Canceled || taken_back.contains(submission)
        });
    if !canceled && !insists {
        let told = OutboxPhase::HoldSubmitting {
            until,
            retry: false,
            unknown: true,
        };
        set_phase(ctx, id, &told)?;
        return Err(protocol("the server has no record of the message"));
    }
    let phase = match entry.schedule {
        Some(schedule) => OutboxPhase::UndoWindow { until: schedule.at },
        None => OutboxPhase::Ready,
    };
    let current = {
        let mut storage = ctx.lock()?;
        if !canceled {
            // The person insists, and the server cannot tell what became of
            // the first submission.
            storage.set_outbox_uncertain(id)?;
        }
        storage.set_outbox_progress(id, None, Some(&phase))?
    };
    let Some(current) = current else {
        return Ok(false);
    };
    deliver(ctx, account, &current, relay)
}

/// Seconds a held message may be missing on the server, after it was queued
/// or released, before the engine stops looking: it can be between two
/// folders, or not indexed yet.
const LOST_SUBMISSION_GRACE: i64 = 600;

fn reconcile_submission(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    submission: &str,
    until: i64,
    cancel: bool,
) -> Result<bool, Error> {
    if !takes_back(settings) {
        return Err(protocol("the account's server no longer holds sends"));
    }
    let mut session = store_session(ctx, account, settings)?;
    let mut status = session.submission_status(submission)?;
    let latest = if status == SubmissionStatus::Pending && !cancel {
        ctx.lock()?
            .outbox_entry(entry.item.id)?
            .and_then(|current| match current.phase {
                OutboxPhase::ServerPending {
                    submission: current_id,
                    cancel,
                    ..
                } if current_id == submission => Some(cancel),
                _ => None,
            })
    } else {
        None
    };
    if cancel_after_poll(status, cancel, latest) {
        match session.cancel_submission(submission) {
            Ok(()) => status = SubmissionStatus::Canceled,
            Err(error) if cannot_unsend(&error) => {
                let mut storage = ctx.lock()?;
                // The server can still report Pending after it refuses to unsend.
                storage.set_outbox_progress(
                    entry.item.id,
                    Some(&OutboxState::Failed(Failure::new(
                        FailureKind::Conflict,
                        "The server refused to cancel this message.",
                    ))),
                    Some(&OutboxPhase::ServerPending {
                        submission: submission.to_owned(),
                        until,
                        cancel: false,
                        return_to_editor: false,
                    }),
                )?;
                announce_outbox(&storage)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let now = ctx.shared.clock.now();
    // One missing long before its release was not merely sent: the person who
    // wants it back is told now, not when a far release time has passed.
    let moved_at = if cancel && now < until {
        entry.item.queued_at
    } else {
        until
    };
    if status == SubmissionStatus::Unknown && now >= moved_at.saturating_add(LOST_SUBMISSION_GRACE)
    {
        if cancel {
            // Sent or taken back: the server no longer tells. The entry is
            // left for the user to discard or to send again.
            session.close();
            set_phase(ctx, entry.item.id, &OutboxPhase::Submitting)?;
            return Err(protocol(
                "the server no longer knows the message it was asked to take back",
            ));
        }
        // Nobody asked for it back, and its time has passed: a server
        // forgets a submission once it has sent it (RFC 8621 section 7).
        status = SubmissionStatus::Final;
    }
    let result = settle_submission(ctx, account, entry, settings, status);
    session.close();
    result
}

fn settle_submission(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    status: SubmissionStatus,
) -> Result<bool, Error> {
    match status {
        SubmissionStatus::Pending | SubmissionStatus::Unknown => Ok(false),
        SubmissionStatus::Final => {
            mark_submitted(ctx, entry, &OutboxPhase::Filed(None), None)?;
            complete(ctx, account, entry, settings, None)?;
            Ok(true)
        }
        SubmissionStatus::Canceled => {
            let mut storage = ctx.lock()?;
            // The request can arrive while submission_status is in flight.
            // Use the latest intent and change both checkpoints together.
            let Some(current) = storage.outbox_entry(entry.item.id)? else {
                return Ok(false);
            };
            if matches!(
                current.phase,
                OutboxPhase::ServerPending {
                    cancel: true,
                    return_to_editor: true,
                    ..
                }
            ) {
                storage.set_outbox_progress(
                    entry.item.id,
                    Some(&OutboxState::Returned),
                    Some(&OutboxPhase::Ready),
                )?;
                announce_outbox(&storage)?;
            } else {
                finish_cancel(&mut storage, &current)?;
            }
            Ok(true)
        }
    }
}

/// How [`submit`] left the message.
enum Submit {
    /// The server has it, and FluxMail files the Sent copy.
    File,
    /// The server has it, and there is no Sent copy to file here: the
    /// server keeps its own, or the entry is a receipt.
    Done,
    /// The server has it, and the Sent copy was filed before the submission.
    Filed(OutboxCopy),
}

/// Hands the message to the server that sends it.
fn submit(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    settings: &ServerSettings,
    relay: &mut Relay,
    staged: Option<&OutboxCopy>,
) -> Result<Submit, Error> {
    let id = entry.item.id;
    if let Some(endpoint) = settings.smtp() {
        let route = Route {
            ctx,
            account,
            settings,
            endpoint,
        };
        let features = relay.features(&route)?;
        within_limit(raw, features.max_size)?;
        let mut staged = staged.cloned();
        if features.burl_imap && matches!(settings, ServerSettings::Imap(_)) {
            match submit_by_url(&route, entry, raw, relay, staged.as_ref())? {
                Burl::Sent(copy) => return Ok(Submit::Filed(copy)),
                Burl::Plain(copy) => staged = copy,
            }
        }
        submitting_entry(ctx, entry, &submitting(staged.as_ref()))?;
        if let Err(failed) = relay.send(&route, id, &entry.envelope, raw) {
            // Only a lost connection leaves it open whether the message
            // arrived: any other failure is the server's answer that it did
            // not take the message, so the entry stays safe to send again.
            if failed.safe_to_retry {
                give_back(&route, entry, staged.as_ref())?;
            }
            return Err(failed.error);
        }
        return match staged {
            Some(copy) => {
                mark_submitted(ctx, entry, &OutboxPhase::Filed(Some(copy.clone())), None)?;
                Ok(Submit::Filed(copy))
            }
            None => {
                mark_submitted(ctx, entry, &OutboxPhase::Submitted, None)?;
                Ok(Submit::File)
            }
        };
    }
    let mut session = store_session(ctx, account, settings)?;
    if send_receipt(ctx, entry, session.as_mut())? {
        session.close();
        return Ok(Submit::Done);
    }
    if let Err(error) = within_limit(raw, session.features().max_upload) {
        session.close();
        return Err(error);
    }
    let sent = if matches!(settings, ServerSettings::Jmap(_)) {
        Some(sent_folder(ctx, session.as_mut())?)
    } else {
        None
    };
    submitting_entry(ctx, entry, &OutboxPhase::Submitting)?;
    let submitted = match replacement_id(ctx, entry)? {
        Some(replaces) => {
            session.submit_replacing(raw, &entry.envelope, sent.as_deref(), &replaces)
        }
        None => session
            .submit(raw, &entry.envelope, sent.as_deref())
            .map(|()| false),
    };
    let removed = match submitted {
        Ok(removed) => removed,
        Err(error) => {
            session.close();
            release(ctx, id, &OutboxPhase::Ready, &error)?;
            return Err(error.into());
        }
    };
    let phase = filed(None, removed);
    mark_submitted(ctx, entry, &phase, None)?;
    session.close();
    Ok(Submit::Done)
}

/// The phase of an entry whose submission is under way.
fn submitting(staged: Option<&OutboxCopy>) -> OutboxPhase {
    match staged {
        Some(copy) => OutboxPhase::Staged {
            copy: copy.clone(),
            submitting: true,
        },
        None => OutboxPhase::Submitting,
    }
}

/// How [`submit_by_url`] went.
enum Burl {
    /// The server fetched the stored copy and sent it.
    Sent(OutboxCopy),
    /// The message goes the ordinary way; the copy is the one already
    /// stored, if any.
    Plain(Option<OutboxCopy>),
}

/// What [`stage`] left ready.
enum Prepared {
    /// The copy is stored and the IMAP server authorized `url` for it.
    Ready { copy: OutboxCopy, url: String },
    /// BURL cannot be used; the copy is the one stored so far, if any.
    Plain(Option<OutboxCopy>),
}

/// Has the SMTP server fetch the message from the IMAP server (`BURL`,
/// RFC 4468): the Sent copy is stored first, built from the server's own
/// bytes of any file taken from a message it holds (`CATENATE`, RFC 4469),
/// and then no byte of the message goes over the submission connection.
/// Whatever the servers cannot do leaves the message to the ordinary
/// submission, with the copy already stored kept, never stored twice.
fn submit_by_url(
    route: &Route<'_, '_>,
    entry: &OutboxEntry,
    raw: &[u8],
    relay: &mut Relay,
    staged: Option<&OutboxCopy>,
) -> Result<Burl, Error> {
    let ctx = route.ctx;
    let id = entry.item.id;
    let mut session = match imap_session(ctx, route.account, route.settings) {
        Ok(session) => session,
        // The mail server being away does not stop the message.
        Err(Error::Remote(_) | Error::Auth(_)) => return Ok(Burl::Plain(staged.cloned())),
        Err(error) => return Err(error),
    };
    let prepared = stage(route, entry, raw, session.as_mut(), staged);
    session.logout();
    let (copy, url) = match prepared? {
        Prepared::Plain(copy) => return Ok(Burl::Plain(copy)),
        Prepared::Ready { copy, url } => (copy, url),
    };
    submitting_entry(
        ctx,
        entry,
        &OutboxPhase::Staged {
            copy: copy.clone(),
            submitting: true,
        },
    )?;
    let failed = match relay.send_url(route, id, &entry.envelope, raw, &url) {
        Ok(()) => {
            mark_submitted(ctx, entry, &OutboxPhase::Filed(Some(copy.clone())), None)?;
            return Ok(Burl::Sent(copy));
        }
        Err(failed) => failed,
    };
    // A lost connection leaves it open whether the message arrived.
    if !failed.safe_to_retry {
        return Err(failed.error);
    }
    let refused = matches!(&failed.error,
        Error::Remote(error) if error.kind == RemoteErrorKind::Unsupported);
    // The server would not fetch the URL and took nothing: the text goes
    // the ordinary way, unless a transaction before it has delivered, which
    // the next attempt sorts out.
    if refused && !narrowed(ctx, entry)? {
        return Ok(Burl::Plain(Some(copy)));
    }
    give_back(route, entry, Some(&copy))?;
    Err(failed.error)
}

/// Stores the Sent copy ahead of the submission, or finds the one a previous
/// attempt stored, and has the IMAP server authorize a URL for it that a
/// submission server may fetch.
fn stage(
    route: &Route<'_, '_>,
    entry: &OutboxEntry,
    raw: &[u8],
    session: &mut dyn MailSession,
    staged: Option<&OutboxCopy>,
) -> Result<Prepared, Error> {
    let (ctx, account, settings) = (route.ctx, route.account, route.settings);
    let features = session.features();
    if !features.urlauth || !features.uidplus {
        return Ok(Prepared::Plain(staged.cloned()));
    }
    let id = entry.item.id;
    let sent = destination(ctx, account, settings, MailboxRole::Sent)?;
    let remote = sent.remote.as_str();
    let located = match staged {
        Some(OutboxCopy::Imap {
            mailbox,
            validity,
            first,
            uid,
        }) if *mailbox == sent.mailbox.id => match uid {
            Some(uid) => (session.enter(remote)? == *validity).then_some((*validity, *first, *uid)),
            None => match parse::listing(raw).message_id {
                Some(message_id) => {
                    let (current, first, found) =
                        locate_imap(session, remote, &message_id, *validity, *first)?;
                    found.map(|uid| (current, first, uid))
                }
                None => None,
            },
        },
        _ => None,
    };
    let (validity, first, uid) = match located {
        Some(found) => found,
        None => {
            let status = session.status(remote)?;
            // A copy the mailbox would refuse is for the ordinary path to
            // report.
            if within_limit(raw, session.append_limit(remote)?).is_err() {
                return Ok(Prepared::Plain(None));
            }
            let first = status.uid_next.unwrap_or(1);
            let pending = OutboxCopy::Imap {
                mailbox: sent.mailbox.id,
                validity: status.uid_validity,
                first,
                uid: None,
            };
            set_phase(
                ctx,
                id,
                &OutboxPhase::Staged {
                    copy: pending.clone(),
                    submitting: false,
                },
            )?;
            let flags = MessageFlags {
                seen: true,
                ..MessageFlags::default()
            };
            let Some((validity, uid)) = append_staged(
                ctx,
                account,
                entry,
                raw,
                session,
                remote,
                flags,
                features.catenate,
            )?
            else {
                // No uid to name in a URL: the copy is found by its
                // Message-ID once the message is sent.
                return Ok(Prepared::Plain(Some(pending)));
            };
            (validity, first, uid)
        }
    };
    let copy = OutboxCopy::Imap {
        mailbox: sent.mailbox.id,
        validity,
        first,
        uid: Some(uid),
    };
    set_phase(
        ctx,
        id,
        &OutboxPhase::Staged {
            copy: copy.clone(),
            submitting: false,
        },
    )?;
    let name = MessageUrl {
        mailbox: remote,
        uid_validity: validity,
        uid,
        section: None,
        partial: None,
    };
    let url = match session.authorize_urls(&[(name, UrlAccess::Submit)]) {
        Ok(urls) => urls.into_iter().next(),
        // The server will not authorize it: nothing to fetch by.
        Err(error) if not_done(&error) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(match url {
        Some(url) => Prepared::Ready { copy, url },
        None => Prepared::Plain(Some(copy)),
    })
}

/// Stores the message in `remote`, and returns its `(UIDVALIDITY, uid)`. Files
/// of messages the server holds are not sent again when it can build the
/// message from their parts.
#[expect(
    clippy::too_many_arguments,
    reason = "the call states what to store and where; a struct would only rename them"
)]
fn append_staged(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    session: &mut dyn MailSession,
    remote: &str,
    flags: MessageFlags,
    catenate: bool,
) -> Result<Option<(u32, Uid)>, Error> {
    let queued_at = Some(entry.item.queued_at);
    if catenate {
        let sources = catenate_sources(ctx, account, entry, raw, session)?;
        if let Some(parts) = catenate_parts(raw, &sources) {
            match session.append_catenated(remote, &parts, flags, &[], queued_at) {
                Ok(appended) => return Ok(appended),
                // The server will not build it from those parts: it takes
                // the text instead.
                Err(refused) if not_done(&refused) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(session.append(remote, raw, flags, &[], queued_at)?)
}

/// Where one stretch of the message is, on the server, as the bytes of a
/// part of a message it holds.
struct Source {
    /// The stretch of the message: its start and its end (exclusive).
    start: usize,
    end: usize,
    /// The mailbox the original message is in, as the server names it.
    mailbox: String,
    validity: u32,
    uid: Uid,
    section: String,
}

/// Source hints are not proof of origin. Verify the current IMAP section
/// against the queued bytes, then pin the URL to that same UIDVALIDITY and
/// UID. A moved, missing or different file stays in the literal text.
fn catenate_sources(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    session: &mut dyn MailSession,
) -> Result<Vec<Source>, Error> {
    let mut sources = Vec::with_capacity(entry.envelope.stored_parts.len());
    for stored in &entry.envelope.stored_parts {
        let Some(encoded) = raw.get(stored.start..stored.end) else {
            continue;
        };
        let (location, validity) = {
            let storage = ctx.lock()?;
            let Some(location) = storage.message_location(stored.message)? else {
                continue;
            };
            if location.account != account.id
                || location.local
                || ops::is_placeholder(&location.remote)
            {
                continue;
            }
            let Some(validity) = storage
                .mailbox(location.mailbox)?
                .and_then(|stored| stored.uid_validity)
            else {
                continue;
            };
            (location, validity)
        };
        let verified = verify_section(
            session,
            &location.remote,
            validity,
            location.uid,
            &stored.part.0,
            encoded,
        );
        let matches = match verified {
            Ok(matches) => matches,
            Err(error) if not_done(&error) => false,
            Err(error) => return Err(error.into()),
        };
        if matches {
            sources.push(Source {
                start: stored.start,
                end: stored.end,
                mailbox: location.remote,
                validity,
                uid: location.uid,
                section: stored.part.0.clone(),
            });
        }
    }
    Ok(sources)
}

fn verify_section(
    session: &mut dyn MailSession,
    mailbox: &str,
    validity: u32,
    uid: Uid,
    section: &str,
    encoded: &[u8],
) -> Result<bool, RemoteError> {
    if encoded.is_empty() || session.enter(mailbox)? != validity {
        return Ok(false);
    }
    let Some(root) = session.fetch_structure(uid)? else {
        return Ok(false);
    };
    let Some(part) = structure::find(&root, section) else {
        return Ok(false);
    };
    if part.encoding != PartEncoding::Base64 || !part.parts.is_empty() {
        return Ok(false);
    }
    fn text(encoded: &[u8]) -> impl Iterator<Item = &u8> {
        encoded.iter().filter(|byte| !matches!(byte, b'\r' | b'\n'))
    }
    // Too short to hold the file: not worth the download.
    if usize::try_from(part.size).is_ok_and(|size| size < text(encoded).count()) {
        return Ok(false);
    }
    // The server puts its text in as it is stored, and readers differ on
    // what malformed base64 decodes to. Ask for the text itself, by an
    // encoding that nobody undoes, and take no other than the checked one.
    let stored = BodyPart {
        encoding: PartEncoding::Binary,
        ..part.clone()
    };
    let contents = session.fetch_sections(uid, &[&stored])?;
    let [Some(held)] = contents.as_slice() else {
        return Ok(false);
    };
    Ok(text(held).eq(text(encoded)))
}

/// The message as texts to send and sections to take from the server;
/// `None` when no section is to be taken, or the stretches do not fit the
/// message.
fn catenate_parts<'a>(raw: &'a [u8], sources: &'a [Source]) -> Option<Vec<CatenatePart<'a>>> {
    if sources.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(sources.len().saturating_mul(2).saturating_add(1));
    let mut at = 0;
    for source in sources {
        parts.push(CatenatePart::Text(raw.get(at..source.start)?));
        parts.push(CatenatePart::Url(MessageUrl {
            mailbox: &source.mailbox,
            uid_validity: source.validity,
            uid: source.uid,
            section: Some(&source.section),
            partial: None,
        }));
        at = source.end;
    }
    parts.push(CatenatePart::Text(raw.get(at..)?));
    Some(parts)
}

/// Whether a transaction has gone through since `entry` was read: the stored
/// entry then names only the recipients still to go.
fn narrowed(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<bool, Error> {
    Ok(ctx
        .lock()?
        .outbox_entry(entry.item.id)?
        .is_some_and(|current| current.envelope.recipients != entry.envelope.recipients))
}

/// After a refusal: the entry is safe to send again. The Sent copy stored
/// ahead of it is removed when nothing was delivered, and kept when it
/// could not be, or when some recipients have the message.
fn give_back(
    route: &Route<'_, '_>,
    entry: &OutboxEntry,
    staged: Option<&OutboxCopy>,
) -> Result<(), Error> {
    let (ctx, id) = (route.ctx, entry.item.id);
    let Some(copy) = staged else {
        return set_phase(ctx, id, &OutboxPhase::Ready);
    };
    if !narrowed(ctx, entry)? && unstage(route, copy).is_ok() {
        return set_phase(ctx, id, &OutboxPhase::Ready);
    }
    set_phase(
        ctx,
        id,
        &OutboxPhase::Staged {
            copy: copy.clone(),
            submitting: false,
        },
    )
}

/// Removes the Sent copy stored ahead of a submission.
fn unstage(route: &Route<'_, '_>, copy: &OutboxCopy) -> Result<(), Error> {
    let OutboxCopy::Imap {
        mailbox,
        validity,
        uid: Some(uid),
        ..
    } = copy
    else {
        return Err(protocol("the stored copy is not known by its uid"));
    };
    let remote = route
        .ctx
        .lock()?
        .mailbox(*mailbox)?
        .ok_or(Error::MailboxNotFound(*mailbox))?
        .remote;
    let mut session = imap_session(route.ctx, route.account, route.settings)?;
    let removed = remove_uid(session.as_mut(), &remote, *validity, *uid);
    session.logout();
    Ok(removed?)
}

/// Expunges message `uid` of `remote` unless the mailbox was renumbered,
/// which took the message out of reach already.
fn remove_uid(
    session: &mut dyn MailSession,
    remote: &str,
    validity: u32,
    uid: Uid,
) -> Result<(), RemoteError> {
    if session.enter(remote)? == validity {
        session.expunge(&[uid])?;
    }
    Ok(())
}

fn replacement_id(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<Option<String>, Error> {
    let Some(replaces) = entry.replaces else {
        return Ok(None);
    };
    Ok(ctx
        .lock()?
        .message_location(replaces)?
        .filter(|location| location.account == ctx.account && !location.local)
        .and_then(|location| location.remote_id))
}

fn filed(copy: Option<OutboxCopy>, removed: bool) -> OutboxPhase {
    if removed {
        OutboxPhase::FiledReplacing(copy)
    } else {
        OutboxPhase::Filed(copy)
    }
}

/// Has the server send the read receipt this entry stands for (JMAP's
/// `MDN/send`), so that it also marks the message as answered. `false` when
/// the entry is no receipt, or the server or the message does not allow it:
/// the composed receipt goes out as an ordinary message then.
fn send_receipt(
    ctx: &Ctx<'_>,
    entry: &OutboxEntry,
    session: &mut dyn StoreSession,
) -> Result<bool, Error> {
    let Some(message) = entry.receipt_for else {
        return Ok(false);
    };
    if !session.features().receipts || !is_confirmed_display(ctx, entry)? {
        return Ok(false);
    }
    let (remote, subject) = {
        let storage = ctx.lock()?;
        let Some(remote) = storage
            .message_location(message)?
            .and_then(|location| location.remote_id)
        else {
            return Ok(false);
        };
        let subject = storage
            .summaries(&[message])?
            .into_iter()
            .next()
            .map(|summary| summary.subject)
            .unwrap_or_default();
        (remote, subject)
    };
    let note = receipt_note(ReceiptKind::Displayed, &subject, &entry.envelope.from);
    set_phase(ctx, entry.item.id, &OutboxPhase::Submitting)?;
    if let Err(error) = session.send_receipt(&RemoteReceipt {
        message: &remote,
        from: &entry.envelope.from,
        subject: &entry.item.subject,
        text: &note,
        reporting_ua: Some("FluxMail"),
    }) {
        release(ctx, entry.item.id, &OutboxPhase::Ready, &error)?;
        return Err(error.into());
    }
    mark_submitted(ctx, entry, &OutboxPhase::Filed(None), None)?;
    Ok(true)
}

/// Whether the entry's receipt says `displayed`, by the person's own action
/// and decision to send it: the one thing JMAP's `MDN/send` reports. Any
/// other receipt (one sent without asking, a notice of deletion) goes out as
/// the message the engine composed, which says what it means.
fn is_confirmed_display(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<bool, Error> {
    let id = entry.item.id;
    let raw = ctx
        .lock()?
        .outbox_raw(id)?
        .ok_or(Error::OutboxNotFound(id))?;
    let disposition = parse::body(MessageId::new(0), &raw)
        .report
        .and_then(|report| report.recipients.into_iter().next())
        .and_then(|recipient| recipient.disposition);
    Ok(disposition.is_some_and(|disposition| {
        disposition.kind == ReceiptKind::Displayed
            && !disposition.automatic
            && !disposition.automatic_action
    }))
}

fn sent_folder(ctx: &Ctx<'_>, session: &mut dyn StoreSession) -> Result<String, Error> {
    if let Some(stored) = listed_destination(&ctx.lock()?, ctx.account, MailboxRole::Sent)? {
        return Ok(stored.remote);
    }
    session
        .folders()?
        .into_iter()
        .find(|folder| folder.role == Some(MailboxRole::Sent))
        .map(|folder| folder.id)
        .ok_or(Error::NoRoleMailbox {
            account: ctx.account,
            role: MailboxRole::Sent,
        })
}

/// Refuses a message over the server's size limit before any of it is sent,
/// so the failure is final instead of a retry of a certain refusal.
pub(super) fn within_limit(raw: &[u8], limit: Option<u64>) -> Result<(), Error> {
    let size = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    match limit {
        Some(limit) if size > limit => Err(Error::TooLarge { size, limit }),
        _ => Ok(()),
    }
}

/// Files the message in `mailbox`. Also whether the server took it in
/// place of the draft it replaces (REPLACE), which then needs no delete.
fn append(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    settings: &ServerSettings,
    mailbox: &StoredMailbox,
    flags: MessageFlags,
) -> Result<OutboxCopy, Error> {
    let id = entry.item.id;
    let target = mailbox.mailbox.id;
    let copy = match settings {
        ServerSettings::Pop3(_) => OutboxCopy::Local(target),
        ServerSettings::Imap(_) => {
            let mut imap = imap_session(ctx, account, settings)?;
            // Some servers file what goes out through their SMTP service
            // themselves, and an earlier attempt may have stored the copy
            // after all. A server that cannot tell gets the copy.
            if (entry.item.kind == OutboxKind::Send || entry.attempts > 1)
                && let Some(message_id) = parse::listing(raw).message_id
            {
                let found = stored_copy(imap.as_mut(), &mailbox.remote, &message_id);
                match found {
                    Ok(Some((validity, uid))) => {
                        let copy = OutboxCopy::Imap {
                            mailbox: target,
                            validity,
                            first: uid,
                            uid: Some(uid),
                        };
                        set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
                        imap.logout();
                        return Ok(copy);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        log::info!(
                            "account {}: cannot look for a stored copy: {error}",
                            account.id
                        );
                        // A search that takes a large mailbox too long ends
                        // the connection, and would again in every round:
                        // the copy is stored without it.
                        if error.kind == RemoteErrorKind::Unreachable {
                            imap = imap_session(ctx, account, settings)?;
                        }
                    }
                }
            }
            if let Err(error) = within_limit(raw, imap.append_limit(&mailbox.remote)?) {
                imap.logout();
                return Err(error);
            }
            let status = imap.status(&mailbox.remote)?;
            let first = status.uid_next.unwrap_or(1);
            set_phase(
                ctx,
                id,
                &OutboxPhase::Appending(Some(OutboxCopy::Imap {
                    mailbox: target,
                    validity: status.uid_validity,
                    first,
                    uid: None,
                })),
            )?;
            let stored = store_imap(
                ctx,
                account,
                entry,
                imap.as_mut(),
                &mailbox.remote,
                raw,
                flags,
            );
            // The server said that it stored nothing for now: there is no
            // copy to look for, and a later round stores it.
            if matches!(&stored, Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Deferred)
            {
                set_phase(ctx, id, &before_copy(entry))?;
            }
            let (appended, replaced) = stored?;
            let copy = OutboxCopy::Imap {
                mailbox: target,
                validity: appended.map_or(status.uid_validity, |(validity, _)| validity),
                first,
                uid: appended.map(|(_, uid)| uid),
            };
            set_phase(ctx, id, &filed(Some(copy.clone()), replaced))?;
            imap.logout();
            return Ok(copy);
        }
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {
            let mut session = store_session(ctx, account, settings)?;
            if let Err(error) = within_limit(raw, session.features().max_upload) {
                session.close();
                return Err(error);
            }
            set_phase(ctx, id, &OutboxPhase::Appending(None))?;
            let stored = if flags.draft
                && let Some(replaces) = replacement_id(ctx, entry)?
            {
                session.append_replacing(&mailbox.remote, raw, flags, None, &replaces)
            } else {
                session
                    .append(&mailbox.remote, raw, flags, None)
                    .map(|remote_id| (remote_id, false))
            };
            let (remote_id, removed) = match stored {
                Ok(stored) => stored,
                Err(error) => {
                    session.close();
                    release(ctx, id, &before_copy(entry), &error)?;
                    return Err(error.into());
                }
            };
            let copy = OutboxCopy::Store {
                mailbox: target,
                id: remote_id,
            };
            set_phase(ctx, id, &filed(Some(copy.clone()), removed))?;
            session.close();
            return Ok(copy);
        }
    };
    set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
    Ok(copy)
}

/// Whether the server answered that it did not carry the command out, for
/// good or for now: a plainer command may be used instead.
fn not_done(error: &RemoteError) -> bool {
    error.is_refusal() || error.kind == RemoteErrorKind::Deferred
}

/// Stores the message in `remote` with an IMAP server: in place of the
/// draft it replaces when the server offers REPLACE and that draft is still
/// there, else with an `APPEND`. Also whether the draft was replaced.
fn store_imap(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    imap: &mut dyn MailSession,
    remote: &str,
    raw: &[u8],
    flags: MessageFlags,
) -> Result<(Option<(u32, Uid)>, bool), Error> {
    if imap.features().replace
        && let Some((uid, old, validity)) = replaceable_draft(ctx, account, entry)?
        && imap.enter(&old).is_ok_and(|current| current == validity)
    {
        let message = crate::AppendMessage {
            raw,
            flags,
            keywords: &[],
            internal_date: Some(entry.item.queued_at),
        };
        match imap.replace(uid, remote, &message) {
            Ok(appended) => return Ok((appended, true)),
            // The draft is gone from the server, or the server will not
            // swap it: the message is stored as a new one.
            Err(refused) if not_done(&refused) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let appended = imap.append(remote, raw, flags, &[], Some(entry.item.queued_at))?;
    Ok((appended, false))
}

/// The draft a saved draft replaces, when it is on the server: its uid, its
/// mailbox's server name and the UIDVALIDITY the uid belongs to.
fn replaceable_draft(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
) -> Result<Option<(Uid, String, u32)>, Error> {
    let Some(replaces) = entry
        .replaces
        .filter(|_| entry.item.kind == OutboxKind::SaveDraft)
    else {
        return Ok(None);
    };
    let storage = ctx.lock()?;
    let Some(location) = storage.message_location(replaces)? else {
        return Ok(None);
    };
    if location.account != account.id || location.local || ops::is_placeholder(&location.remote) {
        return Ok(None);
    }
    let Some(stored) = storage.mailbox(location.mailbox)? else {
        return Ok(None);
    };
    let is_draft = location.flags.draft || stored.mailbox.role == MailboxRole::Drafts;
    Ok(stored
        .uid_validity
        .filter(|_| is_draft)
        .map(|validity| (location.uid, location.remote, validity)))
}

/// Finds the message with `message_id` among those of mailbox `remote` that
/// came in from uid `first` on: the UIDVALIDITY and first uid it looked
/// from, and the uid, when found.
fn locate_imap(
    session: &mut dyn MailSession,
    remote: &str,
    message_id: &str,
    validity: u32,
    first: u32,
) -> Result<(u32, u32, Option<Uid>), Error> {
    let current = session.enter(remote)?;
    let first = if current == validity { first } else { 1 };
    let found = session
        .fetch_from(first)?
        .into_iter()
        .find(|message| parse::listing(&message.header).message_id.as_deref() == Some(message_id))
        .map(|message| message.uid);
    Ok((current, first, found))
}

/// Asks the server for the message with `message_id` in the whole of
/// mailbox `remote`: its UIDVALIDITY and uid.
fn stored_copy(
    session: &mut dyn MailSession,
    remote: &str,
    message_id: &str,
) -> Result<Option<(u32, Uid)>, RemoteError> {
    let validity = session.enter(remote)?;
    let found = session.search_message_id(message_id)?;
    if found.is_empty() {
        return Ok(None);
    }
    // A header search matches parts of a value too.
    Ok(session
        .fetch_uids(&found)?
        .into_iter()
        .find(|message| parse::listing(&message.header).message_id.as_deref() == Some(message_id))
        .map(|message| (validity, message.uid)))
}

/// Find the result of an APPEND that returned no UID or lost its tagged reply;
/// `None` when the server does not have the message.
fn resolve_imap(
    ctx: &Ctx<'_>,
    account: &Account,
    raw: &[u8],
    settings: &ServerSettings,
    copy: OutboxCopy,
) -> Result<Option<OutboxCopy>, Error> {
    let OutboxCopy::Imap {
        mailbox,
        validity,
        first,
        ..
    } = copy
    else {
        return Err(protocol("the saved copy has no IMAP location"));
    };
    let target = ctx
        .lock()?
        .mailbox(mailbox)?
        .ok_or(Error::MailboxNotFound(mailbox))?;
    let message_id = parse::listing(raw)
        .message_id
        .ok_or_else(|| protocol("the queued message has no Message-ID"))?;
    let mut session = imap_session(ctx, account, settings)?;
    let located = locate_imap(
        session.as_mut(),
        &target.remote,
        &message_id,
        validity,
        first,
    );
    session.logout();
    let (current, first, found) = located?;
    Ok(found.map(|uid| OutboxCopy::Imap {
        mailbox,
        validity: current,
        first,
        uid: Some(uid),
    }))
}

fn destination(
    ctx: &Ctx<'_>,
    account: &Account,
    settings: &ServerSettings,
    role: MailboxRole,
) -> Result<StoredMailbox, Error> {
    let mut storage = ctx.lock()?;
    if let Some(mailbox) = listed_destination(&storage, ctx.account, role)? {
        return Ok(mailbox);
    }
    let name = if role == MailboxRole::Sent {
        "Sent"
    } else {
        "Drafts"
    };
    if matches!(settings, ServerSettings::Pop3(_)) {
        let mailbox = storage.create_local_mailbox(ctx.account, vec![name.to_owned()], role)?;
        announce_mailboxes(&mut storage, ctx.account)?;
        return Ok(mailbox);
    }
    drop(storage);
    if matches!(settings, ServerSettings::Imap(_)) {
        let mut imap = imap_session(ctx, account, settings)?;
        let listed = imap.list()?.into_iter().find(|mailbox| {
            mailbox.selectable
                && mailbox
                    .role
                    .unwrap_or_else(|| crate::roles::by_name(&mailbox.path))
                    == role
        });
        let record = match listed {
            Some(mailbox) => MailboxRecord {
                remote: mailbox.remote,
                path: mailbox.path,
                role,
                subscribed: mailbox.subscribed.unwrap_or(true),
                selectable: true,
                parent_remote: None,
            },
            None => MailboxRecord {
                remote: imap.create(name)?,
                path: vec![name.to_owned()],
                role,
                subscribed: false,
                selectable: true,
                parent_remote: None,
            },
        };
        imap.logout();
        let mut storage = ctx.lock()?;
        let mailbox = storage.insert_mailbox(ctx.account, &record)?;
        announce_mailboxes(&mut storage, ctx.account)?;
        return Ok(mailbox);
    }
    Err(Error::NoRoleMailbox {
        account: ctx.account,
        role,
    })
}

fn listed_destination(
    storage: &Locked<'_>,
    account: fluxmail_proto::AccountId,
    role: MailboxRole,
) -> Result<Option<StoredMailbox>, Error> {
    Ok(storage
        .mailboxes(Some(account))?
        .into_iter()
        .find(|stored| {
            stored.mailbox.role == role
                && stored.mailbox.selectable
                && !ops::is_placeholder(&stored.remote)
        }))
}

fn imap_session(
    ctx: &Ctx<'_>,
    account: &Account,
    settings: &ServerSettings,
) -> Result<Box<dyn MailSession>, Error> {
    let ServerSettings::Imap(imap) = settings else {
        return Err(protocol("the account no longer has an IMAP server"));
    };
    let (session, _) = credentials::sign_in(ctx.shared, account.id, &imap.auth, |credential| {
        ctx.shared.connector.connect(
            &imap.incoming,
            &Login {
                username: &imap.username,
                credential,
            },
        )
    })?;
    Ok(session)
}

fn store_session(
    ctx: &Ctx<'_>,
    account: &Account,
    settings: &ServerSettings,
) -> Result<Box<dyn StoreSession>, Error> {
    let session = match settings {
        ServerSettings::Jmap(jmap) => driver::jmap::open(ctx, jmap)?,
        ServerSettings::Graph(graph) => {
            let (session, _) = credentials::sign_in_for(
                ctx.shared,
                account.id,
                &settings.auth(),
                TokenPurpose::Graph,
                |credential| {
                    ctx.shared.graph.connect_account(
                        "",
                        &Login {
                            username: graph.mailbox.as_ref().map_or("", EmailAddress::as_str),
                            credential,
                        },
                        None,
                    )
                },
            )?;
            session
        }
        ServerSettings::Gmail(gmail) => {
            return driver::gmail::open(ctx.shared, account.id, account.address.as_str(), gmail);
        }
        _ => return Err(protocol("the account no longer uses an object store")),
    };
    ctx.shared
        .submissions
        .store(account.id, session.features(), ctx.shared.clock.now());
    Ok(session)
}

fn set_phase(ctx: &Ctx<'_>, id: OutboxId, phase: &OutboxPhase) -> Result<(), Error> {
    checkpoint(&mut ctx.lock()?, id, phase)
}

fn submitting_entry(ctx: &Ctx<'_>, entry: &OutboxEntry, phase: &OutboxPhase) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    verify_submission(&storage, entry, ctx.shared.clock.now())?;
    checkpoint(&mut storage, entry.item.id, phase)
}

fn checkpoint(storage: &mut Locked<'_>, id: OutboxId, phase: &OutboxPhase) -> Result<(), Error> {
    storage
        .set_outbox_progress(id, None, Some(phase))?
        .ok_or(Error::OutboxNotFound(id))?;
    Ok(())
}

/// Recent use is ancillary: failure here must never replay a submission.
/// Storage atomically consumes the links, so a retry cannot undo a clear.
pub(super) fn finish_attachment_send(storage: &mut Locked<'_>, id: OutboxId) {
    match storage.finish_attachment_send(id) {
        Ok(true) => storage.publish(Event::AttachmentChanged {
            change: fluxmail_proto::AttachmentChange::RecentUsage,
        }),
        Ok(false) => {}
        Err(_) => log::warn!("could not record sent attachments in recent use"),
    }
}

fn mark_submitted(
    ctx: &Ctx<'_>,
    entry: &OutboxEntry,
    phase: &OutboxPhase,
    state: Option<&OutboxState>,
) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let current = storage
        .set_outbox_progress(entry.item.id, state, Some(phase))?
        .ok_or(Error::OutboxNotFound(entry.item.id))?;
    dispatch::confirmed(&mut storage, &current)?;
    if current.item.accepted && !only_copies(entry) {
        finish_attachment_send(&mut storage, entry.item.id);
    }
    mark_receipt(&mut storage, entry)?;
    mark_originals(&mut storage, current.reply_of, entry.forward_of)?;
    file_forwarded(ctx, &mut storage, entry)?;
    if entry.reply_of.is_some() || entry.forward_of.is_some() || entry.receipt_for.is_some() {
        ctx.shared
            .send(ctx.account, crate::shared::Control::PushFlags);
    }
    drop(storage);
    remember_sent_invitation(ctx, &current)
}

/// The wait after a rate limit that does not say how long it lasts, and after
/// the first refusal for now (4xx).
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// The longest wait that grows by itself; a server may ask for a longer one.
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60 * 60);

/// The longest wait that is not worth telling the person about: the message
/// stays queued and leaves a moment later.
const SILENT_WAIT: Duration = Duration::from_secs(15);

/// How many rate limits in a row may pass in silence. A server that goes on
/// refusing, as one whose daily quota is used up, is no short delay, however
/// soon it says to come back.
const SILENT_RATE_LIMITS: u32 = 2;

/// How long to wait after the server put the message off for the `limited`th
/// time in a row. After a rate limit: as long as the server, or the pace kept
/// for its sake, asks, and once that has not helped at least a time that
/// doubles, since each attempt uploads the whole message. After a refusal for
/// now, a time that doubles from the start.
fn retry_wait(error: &Error, limited: u32) -> Option<Duration> {
    let doubled = |doublings| {
        RATE_LIMIT_WAIT
            .saturating_mul(2_u32.saturating_pow(doublings))
            .min(MAX_RATE_LIMIT_WAIT)
    };
    match error {
        Error::Remote(remote) if remote.kind == RemoteErrorKind::Deferred => {
            let asked = remote.retry_after.map(retry::honored);
            let least = doubled(limited.saturating_sub(1));
            Some(asked.map_or(least, |asked| asked.max(least)))
        }
        Error::Remote(remote)
            if matches!(
                remote.kind,
                RemoteErrorKind::RateLimited | RemoteErrorKind::Paced
            ) =>
        {
            let asked = remote.retry_after.map(retry::honored);
            let Some(doublings) = limited.checked_sub(SILENT_RATE_LIMITS + 1) else {
                return Some(asked.unwrap_or(RATE_LIMIT_WAIT));
            };
            let least = doubled(doublings);
            Some(asked.map_or(least, |asked| asked.max(least)))
        }
        _ => None,
    }
}

/// The phase that keeps an entry nothing has taken yet here for `wait`: the
/// worker wakes at its end. A hold that lasts longer is not cut short, but
/// for a message `scheduled` for later: the server is asked again to hold it
/// after the wait, and it leaves at its time whatever the wait.
fn wait_here(
    phase: &OutboxPhase,
    now: i64,
    wait: Duration,
    limited: u32,
    scheduled: Option<i64>,
) -> Option<OutboxPhase> {
    let wake = wake_at(now, wait);
    let until = match phase {
        OutboxPhase::Ready => wake,
        OutboxPhase::LocalHold { until, .. } | OutboxPhase::UndoWindow { until } => {
            scheduled.map_or(wake.max(*until), |at| wake.min(at))
        }
        _ => return None,
    };
    Some(OutboxPhase::LocalHold { until, limited })
}

/// The end of `wait`: the next whole second, so that it never ends early.
pub(super) fn wake_at(now: i64, wait: Duration) -> i64 {
    let seconds = i64::try_from(wait.as_secs())
        .unwrap_or(i64::MAX)
        .saturating_add(1);
    now.saturating_add(seconds)
}

fn mark_failed(ctx: &Ctx<'_>, entry: &OutboxEntry, error: Error) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let id = entry.item.id;
    let Some(current) = storage.outbox_entry(id)? else {
        return Ok(()); // Concurrent cancellation or account removal.
    };
    // A failure publishing the new outbox must never requeue mail that
    // was already given back by its server.
    if current.item.state == OutboxState::Returned {
        return Ok(());
    }
    let now = ctx.shared.clock.now();
    // A copy that ran into the limit was just held, with its own count.
    let copy_limited = current.copies.iter().find_map(|copy| match copy.state {
        CopyState::Held { until, limited } if until > now => Some(limited),
        _ => None,
    });
    let scheduled = scheduled_after(entry, now);
    // A hold that ended by the time of a scheduled send counted the refusals
    // to hold the message, not those to send it.
    let before_its_time = |until: i64| {
        scheduled.is_none() && entry.schedule.is_some_and(|schedule| until <= schedule.at)
    };
    // The claimed entry still has the count: an attempt replaces the hold in
    // the stored one.
    let limited = copy_limited.unwrap_or_else(|| match &entry.phase {
        OutboxPhase::LocalHold { until, limited } if !before_its_time(*until) => {
            limited.saturating_add(1)
        }
        _ => 1,
    });
    // A draft put off for now is not held: the next round stores it.
    let next_round = entry.item.kind != OutboxKind::Send
        && matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Deferred);
    let wait = retry_wait(&error, limited).filter(|_| !next_round);
    let hold = wait.and_then(|wait| wait_here(&current.phase, now, wait, limited, scheduled));
    // Nothing is late yet: the message stays scheduled.
    if hold.is_some() && scheduled.is_some() {
        log::info!(
            "account {}: the server put off holding a scheduled message: {error}",
            ctx.account
        );
        storage.set_outbox_progress(id, Some(&OutboxState::Queued), hold.as_ref())?;
        return announce_outbox(&storage);
    }
    if (hold.is_some() || copy_limited.is_some())
        && limited <= SILENT_RATE_LIMITS
        && wait.is_some_and(|wait| wait <= SILENT_WAIT)
    {
        storage.set_outbox_progress(id, Some(&OutboxState::Queued), hold.as_ref())?;
        return announce_outbox(&storage);
    }
    let status = match &error {
        Error::Remote(remote) => remote.status.clone(),
        _ => None,
    };
    let failure = match current.phase {
        OutboxPhase::Submitting
        | OutboxPhase::HoldSubmitting { retry: false, .. }
        | OutboxPhase::Staged {
            submitting: true, ..
        } => Failure::new(
            FailureKind::Unconfirmed,
            format!("Delivery could not be confirmed. Retrying may send a duplicate. {error}"),
        ),
        OutboxPhase::Appending(Some(OutboxCopy::Imap { .. })) if matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable) =>
        {
            // A later sync may look for the Message-ID without making another copy.
            Failure::from(error)
        }
        OutboxPhase::Appending(_) => Failure::new(
            FailureKind::Conflict,
            format!(
                "Storing the copy could not be confirmed. Retrying may create a duplicate copy. {error}"
            ),
        ),
        _ => {
            let temporary = is_unreachable(&error)
                || matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Deferred)
                || matches!(&error, Error::Storage(_) | Error::Poisoned);
            let failure = Failure::from(error);
            if !temporary && failure.kind == FailureKind::Unavailable {
                // It is not tried again by itself, so this is what the person
                // goes by.
                let kind = if answer_lost(&current) {
                    FailureKind::Unconfirmed
                } else {
                    FailureKind::Conflict
                };
                Failure::new(kind, failure.message)
            } else {
                failure
            }
        }
    };
    // Whatever the branch made of it, the failure keeps the code the
    // server answered with.
    let failure = match status {
        Some(status) if failure.status.is_none() => failure.with_status(status),
        _ => failure,
    };
    storage.set_outbox_progress(id, Some(&OutboxState::Failed(failure)), hold.as_ref())?;
    announce_outbox(&storage)
}

/// Lists the stored copy here without waiting for a sync. `None` when the
/// mailbox of a sent copy is gone: there is nowhere to list it, and the
/// message is sent all the same.
fn cache(
    storage: &mut Locked<'_>,
    account: &Account,
    entry: &OutboxEntry,
    copy: OutboxCopy,
    raw: Vec<u8>,
    flags: MessageFlags,
) -> Result<Option<MessageId>, Error> {
    let (OutboxCopy::Local(target)
    | OutboxCopy::Store {
        mailbox: target, ..
    }
    | OutboxCopy::Imap {
        mailbox: target, ..
    }) = &copy;
    if entry.item.kind == OutboxKind::Send && storage.mailbox(*target)?.is_none() {
        return Ok(None);
    }
    let listing = parse::listing(&raw);
    let (mailbox, uid, remote_id) = match copy {
        OutboxCopy::Local(mailbox) => (mailbox, 0, Some(format!("local-outbox:{}", entry.item.id))),
        OutboxCopy::Store { mailbox, id } => (mailbox, 0, Some(id)),
        OutboxCopy::Imap {
            mailbox,
            validity,
            uid: Some(uid),
            ..
        } => {
            let stored = storage
                .mailbox(mailbox)?
                .ok_or(Error::MailboxNotFound(mailbox))?;
            if stored.uid_validity != Some(validity) {
                let removed = storage.reset_mailbox(mailbox, validity)?;
                if !removed.is_empty() {
                    storage.publish(Event::MessagesRemoved { ids: removed });
                }
            }
            (mailbox, uid, None)
        }
        OutboxCopy::Imap { .. } => return Err(protocol("the saved IMAP message has no UID")),
    };
    if let Some(id) = cached_id(&**storage, mailbox, uid, remote_id.as_deref())? {
        return Ok(Some(id));
    }
    let size = u32::try_from(raw.len()).unwrap_or(u32::MAX);
    let body = parse::body(MessageId::new(0), &raw);
    let text = driver::text_of(&body);
    let inserted = storage.insert_messages(
        mailbox,
        vec![NewMessage {
            uid,
            remote_id,
            // Encrypted mail hides its subject outside (RFC 9788); the
            // sender's own copy lists the subject they wrote.
            subject: if listing.subject == compose::HIDDEN_SUBJECT {
                entry.item.subject.clone()
            } else {
                listing.subject
            },
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            bcc: body.bcc,
            date: listing.date.unwrap_or(entry.item.queued_at),
            flags,
            size,
            has_attachments: Some(text.has_attachments),
            links: ThreadLinks {
                message_id: listing.message_id,
                in_reply_to: listing.in_reply_to,
                references: listing.references,
                server_thread: None,
            },
            preview: None,
            raw: Some(raw),
            ..NewMessage::default()
        }],
    )?;
    let mut messages = inserted.rethreaded;
    let summary = inserted
        .added
        .into_iter()
        .next()
        .ok_or_else(|| protocol("the saved message could not be cached"))?;
    let id = summary.id;
    messages.push(storage.set_message_text(id, &text)?.unwrap_or(summary));
    ops::shift_counts(&mut **storage, mailbox, 1, 0)?;
    storage.publish(Event::MessagesUpserted(messages));
    announce_mailboxes(storage, account.id)?;
    Ok(Some(id))
}

fn cached_id(
    storage: &dyn crate::Storage,
    mailbox: MailboxId,
    uid: Uid,
    remote_id: Option<&str>,
) -> Result<Option<MessageId>, Error> {
    let refs = match remote_id {
        Some(remote_id) => storage.refs_by_remote(mailbox, &[remote_id.to_owned()])?,
        None => storage.refs_in(mailbox, uid..=uid)?,
    };
    Ok(refs.first().map(|message| message.id))
}

fn finish(
    storage: &mut Locked<'_>,
    account: &Account,
    entry: &OutboxEntry,
    reply_of: Option<MessageId>,
    saved: Option<MessageId>,
    now: i64,
) -> Result<(), Error> {
    let id = entry.item.id;
    if let Some(replaces) = entry.replaces.filter(|replaces| Some(*replaces) != saved)
        && let Some(location) = storage.message_location(replaces)?
        && location.account == account.id
        && (location.flags.draft
            || storage
                .mailbox(location.mailbox)?
                .is_some_and(|mailbox| mailbox.mailbox.role == MailboxRole::Drafts))
    {
        if !location.local
            && !storage
                .outbox_entry(id)?
                .is_some_and(|entry| matches!(entry.phase, OutboxPhase::FiledReplacing(_)))
        {
            Op::Delete {
                items: vec![Origin::of(replaces, &location)],
            }
            .enqueue(storage, account.id, now)?;
        }
        storage.delete_messages(&[replaces])?;
        ops::shift_counts(
            &mut **storage,
            location.mailbox,
            -1,
            -i64::from(!location.flags.seen),
        )?;
        storage.publish(Event::MessagesRemoved {
            ids: vec![replaces],
        });
        announce_mailboxes(storage, account.id)?;
    }
    let event = match entry.item.kind {
        OutboxKind::Send => {
            mark_receipt(storage, entry)?;
            mark_originals(storage, reply_of, entry.forward_of)?;
            collect_contacts(storage, entry, now);
            Event::MessageSent {
                id,
                account: account.id,
            }
        }
        OutboxKind::SaveDraft => Event::DraftSaved {
            id,
            compose: entry.item.compose,
            message: saved.ok_or_else(|| protocol("the draft was not cached"))?,
        },
    };
    storage.finish_outbox(id, fluxmail_proto::MergeStatus::Sent)?;
    announce_outbox(storage)?;
    storage.publish(event);
    Ok(())
}

/// Keeps the address book up to date with who the person wrote to. It is
/// bookkeeping, so a failure does not fail the send.
fn collect_contacts(storage: &mut Locked<'_>, entry: &OutboxEntry, now: i64) {
    match contacts::record_sent(&mut **storage, entry, now) {
        Ok(true) => storage.publish(Event::ContactsChanged),
        Ok(false) => {}
        Err(error) => log::warn!("cannot record the recipients as contacts: {error}"),
    }
}

/// Files the message `entry` forwarded for a rule, unless other entries
/// that forward it are still to be sent. The entry is sent whether or not
/// that works: a message that cannot be filed stays where it is.
fn file_forwarded(
    ctx: &Ctx<'_>,
    storage: &mut Locked<'_>,
    entry: &OutboxEntry,
) -> Result<(), Error> {
    if entry.filing.is_none() {
        return Ok(());
    }
    let id = entry.item.id;
    // It may have been carried out or given up since the entry was read.
    let entries = storage.outbox(Some(ctx.account))?;
    let Some(filing) = entries
        .iter()
        .find(|entry| entry.item.id == id)
        .and_then(|entry| entry.filing)
    else {
        return Ok(());
    };
    let awaited = entries.iter().any(|other| {
        other.item.id != id
            && other
                .filing
                .is_some_and(|other| other.message == filing.message)
    });
    if !awaited {
        let push = |account| {
            ctx.shared.request_push(account);
        };
        let filed = moves::carry_out(ctx.shared, &push, storage, filing).and_then(|()| {
            notify::announce_filed(storage, ctx.account, &[(filing.message, filing.from)])
        });
        if let Err(error) = filed {
            log::warn!(
                "account {}: cannot file message {} that was forwarded: {error}",
                ctx.account,
                filing.message
            );
        }
    }
    storage.set_outbox_filing(id, None)?;
    Ok(())
}

fn mark_originals(
    storage: &mut Locked<'_>,
    reply_of: Option<MessageId>,
    forward_of: Option<MessageId>,
) -> Result<(), Error> {
    for (id, answer) in [(reply_of, true), (forward_of, false)] {
        let Some(id) = id else { continue };
        let Some(location) = storage.message_location(id)? else {
            continue;
        };
        let mut flags = location.flags;
        flags.answered |= answer;
        flags.forwarded |= !answer;
        if flags != location.flags {
            let dirty = remote_flags(&**storage, location.account)?;
            let changed = storage.set_flags(&[(id, flags)], dirty)?;
            storage.publish(Event::MessagesUpserted(changed));
        }
    }
    Ok(())
}

fn mark_receipt(storage: &mut Locked<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    let Some(id) = entry.receipt_for else {
        return Ok(());
    };
    storage.set_receipt_answered(id, true)?;
    if let Some(location) = storage.message_location(id)?
        && !location
            .keywords
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(MDN_SENT))
    {
        let mut keywords = location.keywords;
        keywords.push(MDN_SENT.to_owned());
        let dirty = remote_flags(&**storage, location.account)?;
        let changed = storage.set_keywords(&[(id, keywords)], dirty)?;
        storage.publish(Event::MessagesUpserted(changed));
    }
    Ok(())
}

fn remote_flags(
    storage: &dyn crate::Storage,
    account: fluxmail_proto::AccountId,
) -> Result<bool, Error> {
    Ok(storage
        .account(account)?
        .and_then(|account| account.settings)
        .is_some_and(|settings| !matches!(settings, ServerSettings::Pop3(_))))
}

fn protocol(message: &str) -> Error {
    RemoteError::new(RemoteErrorKind::Protocol, message).into()
}
