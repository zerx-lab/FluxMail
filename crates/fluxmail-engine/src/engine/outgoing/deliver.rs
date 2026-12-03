//! Runs queued work. Checkpoint every operation that can succeed despite a lost reply.

use fluxmail_proto::{
    Account, EmailAddress, Event, Failure, FailureKind, MailboxId, MailboxRole, MessageFlags,
    MessageId, OutboxId, OutboxKind, OutboxState, ReceiptKind, ServerSettings,
};

use super::relay::{Failed, Relay, Route};
use super::{MDN_SENT, announce_outbox, configured, finish_cancel};
use crate::compose::{self, receipt_note};
use crate::driver::{self, credentials};
use crate::engine::contacts;
use crate::engine::place::announce_mailboxes;
use crate::ops::{self, Op, Origin};
use crate::shared::{Ctx, Locked};
use crate::{
    AuthErrorKind, Envelope, Error, Login, MailSession, MailboxRecord, NewMessage, OutboxCopy,
    OutboxEntry, OutboxPhase, RemoteError, RemoteErrorKind, RemoteReceipt, StoreSession,
    StoredMailbox, SubmissionStatus, ThreadLinks, TokenPurpose, Uid, parse,
};

struct Delivery {
    entry: OutboxEntry,
    account: Account,
}

/// Attempts each eligible entry once. Returns whether sync should replay changes immediately.
pub(crate) fn drain(ctx: &Ctx<'_>, mut between: impl FnMut() -> bool) -> Result<bool, Error> {
    let entries = ctx.lock()?.outbox(Some(ctx.account))?;
    let mut changed = false;
    // One SMTP session serves the round, and ends with it.
    let mut relay = Relay::default();
    for entry in entries {
        if !between() {
            break;
        }
        let id = entry.item.id;
        let Some(Delivery { entry, account }) = claim(ctx, id)? else {
            continue;
        };
        match deliver(ctx, &account, &entry, &mut relay) {
            Ok(delivered) => changed |= delivered,
            Err(Error::SyncStopped) => break,
            Err(error) => mark_failed(ctx, &entry, error)?,
        }
    }
    Ok(changed)
}

/// Claims work under one lock, against cancellation or explicit retry.
fn claim(ctx: &Ctx<'_>, id: OutboxId) -> Result<Option<Delivery>, Error> {
    let mut storage = ctx.lock()?;
    let Some(entry) = storage.outbox_entry(id)? else {
        return Ok(None);
    };
    let now = ctx.shared.clock.now();
    match &entry.phase {
        OutboxPhase::ServerPending { until, cancel, .. } => {
            if !cancel && *until > now {
                return Ok(None);
            }
            let account = configured(&*storage, entry.item.account)?;
            // Polling does not clear a failed cancellation or exclude a new cancel request.
            return Ok(Some(Delivery { entry, account }));
        }
        OutboxPhase::LocalHold { until } | OutboxPhase::ServerHeld { until } if *until > now => {
            return Ok(None);
        }
        _ => {}
    }
    if matches!(&entry.item.state, OutboxState::Failed(failure) if failure.kind != FailureKind::Unavailable)
    {
        return Ok(None);
    }
    let account = configured(&*storage, entry.item.account)?;
    let changed = entry.item.state != OutboxState::Working;
    let entry = storage
        .set_outbox_state(id, &OutboxState::Working)?
        .ok_or(Error::OutboxNotFound(id))?;
    if changed {
        announce_outbox(&storage)?;
    }
    Ok(Some(Delivery { entry, account }))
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
    let (raw, copy) = match &entry.phase {
        OutboxPhase::UndoWindow { until } => {
            return start_hold(ctx, account, entry, settings, *until, relay);
        }
        OutboxPhase::ServerPending {
            submission,
            until,
            cancel,
        } => {
            return reconcile_submission(
                ctx, account, entry, settings, submission, *until, *cancel,
            );
        }
        OutboxPhase::ServerHeld { .. } if settings.smtp().is_none() => {
            // The server holds and sends it, and keeps its own copy.
            complete(ctx, account, entry, settings, None)?;
            return Ok(true);
        }
        OutboxPhase::Ready
        | OutboxPhase::LocalHold { .. }
        | OutboxPhase::Submitted
        | OutboxPhase::ServerHeld { .. } => {
            let raw = read_raw()?;
            let file_separately = !sending
                || matches!(
                    entry.phase,
                    OutboxPhase::Submitted | OutboxPhase::ServerHeld { .. }
                )
                || submit(ctx, account, entry, &raw, settings, relay)?;
            let copy = if file_separately {
                let role = if sending {
                    MailboxRole::Sent
                } else {
                    MailboxRole::Drafts
                };
                let mailbox = destination(ctx, account, settings, role)?;
                let copy = append(ctx, account, entry, &raw, settings, &mailbox, flags)?;
                Some(copy)
            } else {
                None
            };
            (raw, copy)
        }
        OutboxPhase::Filed(None) | OutboxPhase::FiledReplacing(None) => {
            complete(ctx, account, entry, settings, None)?;
            return Ok(true);
        }
        OutboxPhase::Filed(Some(copy)) | OutboxPhase::FiledReplacing(Some(copy)) => {
            (read_raw()?, Some(copy.clone()))
        }
        OutboxPhase::Appending(Some(copy @ OutboxCopy::Imap { .. })) => {
            let raw = read_raw()?;
            let copy = resolve_imap(ctx, account, &raw, settings, copy.clone())?;
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
            (raw, Some(copy))
        }
        OutboxPhase::Appending(_) => {
            return Err(protocol("the previous append may have succeeded"));
        }
        OutboxPhase::Submitting => {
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
            let copy = resolve_imap(ctx, account, &raw, settings, copy)?;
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
    complete(
        ctx,
        account,
        entry,
        settings,
        copy.map(|copy| (copy, raw, flags)),
    )?;
    Ok(true)
}

fn complete(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    copy: Option<(OutboxCopy, Vec<u8>, MessageFlags)>,
) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let saved = copy
        .map(|(copy, raw, flags)| cache(&mut storage, account, entry, copy, raw, flags))
        .transpose()?;
    if entry.item.kind == OutboxKind::Send
        && settings.smtp().is_none()
        && let Some(sent) = listed_destination(&storage, ctx.account, MailboxRole::Sent)?
    {
        ctx.shared.request_mailbox(ctx.account, sent.mailbox.id);
    }
    for original in [entry.reply_of, entry.forward_of].into_iter().flatten() {
        if let Some(location) = storage.message_location(original)?
            && location.account != ctx.account
        {
            ctx.shared
                .send(location.account, crate::shared::Control::PushFlags);
        }
    }
    finish(&mut storage, account, entry, saved, ctx.shared.clock.now())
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
    if remaining <= 0 {
        return hold_locally(ctx, account, entry, until, relay);
    }
    if !matches!(settings, ServerSettings::Jmap(_)) {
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
        checkpoint(&mut storage, id, &OutboxPhase::Submitting)?;
        (raw, seconds)
    };
    if seconds == 0 {
        session.submit(&raw, &entry.envelope, Some(&sent))?;
        let result = settle_submission(ctx, account, entry, settings, SubmissionStatus::Final);
        session.close();
        return result;
    }
    let (submission, status) =
        session.submit_delayed(&raw, &entry.envelope, Some(&sent), seconds)?;
    let result = if status == SubmissionStatus::Pending {
        let mut storage = ctx.lock()?;
        storage.set_outbox_progress(
            id,
            Some(&OutboxState::Queued),
            Some(&OutboxPhase::ServerPending {
                submission,
                until,
                cancel: false,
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
        Handoff::Held => {
            mark_submitted(
                ctx,
                entry,
                &OutboxPhase::ServerHeld { until },
                Some(&OutboxState::Queued),
            )?;
            announce_outbox(&ctx.lock()?)?;
            Ok(false)
        }
        Handoff::Declined => hold_locally(ctx, account, entry, until, relay),
        Handoff::Canceled => Ok(false),
    }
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
    set_phase(ctx, id, &OutboxPhase::Submitting)?;
    let sent = match relay.send(route, id, envelope, &raw) {
        Ok(()) => Ok(()),
        Err(Failed {
            error: Error::Remote(remote),
            ..
        }) => Err(remote),
        Err(failed) => return Err(failed.error),
    };
    handed(ctx, id, until, sent)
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
    set_phase(ctx, id, &OutboxPhase::Submitting)?;
    let sent = session.submit(&raw, envelope, filed_in.as_deref());
    session.close();
    handed(ctx, id, until, sent)
}

/// The outcome of asking a server to hold a message.
fn handed(
    ctx: &Ctx<'_>,
    id: OutboxId,
    until: i64,
    sent: Result<(), RemoteError>,
) -> Result<Handoff, Error> {
    let error = match sent {
        Ok(()) => return Ok(Handoff::Held),
        Err(error) => error,
    };
    match error.kind {
        // The connection broke: whether the server has the message is not
        // known, so the checkpoint stays.
        RemoteErrorKind::Unreachable => {}
        // The server refused to hold it and took nothing.
        RemoteErrorKind::Unsupported => return Ok(Handoff::Declined),
        _ => set_phase(ctx, id, &OutboxPhase::UndoWindow { until })?,
    }
    Err(error.into())
}

fn hold_locally(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    until: i64,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let mut storage = ctx.lock()?;
    let waiting = until > ctx.shared.clock.now();
    let state = waiting.then_some(OutboxState::Queued);
    let phase = if waiting {
        OutboxPhase::LocalHold { until }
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

fn reconcile_submission(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    submission: &str,
    until: i64,
    cancel: bool,
) -> Result<bool, Error> {
    if !matches!(settings, ServerSettings::Jmap(_)) {
        return Err(protocol("the account no longer uses JMAP"));
    }
    let mut session = store_session(ctx, account, settings)?;
    let mut status = session.submission_status(submission)?;
    if status == SubmissionStatus::Pending
        && (cancel
            || ctx
                .lock()?
                .outbox_entry(entry.item.id)?
                .is_some_and(|current| {
                    matches!(
                        current.phase,
                        OutboxPhase::ServerPending { cancel: true, .. }
                    )
                }))
    {
        match session.cancel_submission(submission) {
            Ok(()) => status = SubmissionStatus::Canceled,
            Err(error)
                if error.kind == RemoteErrorKind::Protocol && error.message == "cannotUnsend" =>
            {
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
                    }),
                )?;
                announce_outbox(&storage)?;
            }
            Err(error) => return Err(error.into()),
        }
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
        SubmissionStatus::Pending => Ok(false),
        SubmissionStatus::Final => {
            mark_submitted(ctx, entry, &OutboxPhase::Filed(None), None)?;
            complete(ctx, account, entry, settings, None)?;
            Ok(true)
        }
        SubmissionStatus::Canceled => {
            finish_cancel(&mut ctx.lock()?, entry.item.id, account.id)?;
            Ok(true)
        }
    }
}

/// Returns whether FluxMail must file a separate Sent copy.
fn submit(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    settings: &ServerSettings,
    relay: &mut Relay,
) -> Result<bool, Error> {
    let id = entry.item.id;
    if let Some(endpoint) = settings.smtp() {
        let route = Route {
            ctx,
            account,
            settings,
            endpoint,
        };
        within_limit(raw, relay.features(&route)?.max_size)?;
        set_phase(ctx, id, &OutboxPhase::Submitting)?;
        if let Err(failed) = relay.send(&route, id, &entry.envelope, raw) {
            // Only a lost connection leaves it open whether the message
            // arrived: any other failure is the server's answer that it did
            // not take the message, so the entry stays safe to send again.
            if failed.safe_to_retry {
                set_phase(ctx, id, &OutboxPhase::Ready)?;
            }
            return Err(failed.error);
        }
        mark_submitted(ctx, entry, &OutboxPhase::Submitted, None)?;
        return Ok(true);
    }
    let mut session = store_session(ctx, account, settings)?;
    if send_receipt(ctx, entry, session.as_mut())? {
        session.close();
        return Ok(false);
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
    set_phase(ctx, id, &OutboxPhase::Submitting)?;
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
            // A driver that cannot do what the envelope asks refuses before it
            // sends anything.
            if error.kind == RemoteErrorKind::Unsupported {
                set_phase(ctx, id, &OutboxPhase::Ready)?;
            }
            return Err(error.into());
        }
    };
    let phase = filed(None, removed);
    mark_submitted(ctx, entry, &phase, None)?;
    session.close();
    Ok(false)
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
    session.send_receipt(&RemoteReceipt {
        message: &remote,
        from: &entry.envelope.from,
        subject: &entry.item.subject,
        text: &note,
        reporting_ua: Some("FluxMail"),
    })?;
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
fn within_limit(raw: &[u8], limit: Option<u64>) -> Result<(), Error> {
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
            let (appended, replaced) = store_imap(
                ctx,
                account,
                entry,
                imap.as_mut(),
                &mailbox.remote,
                raw,
                flags,
            )?;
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
            let (remote_id, removed) = if flags.draft
                && let Some(replaces) = replacement_id(ctx, entry)?
            {
                session.append_replacing(&mailbox.remote, raw, flags, None, &replaces)?
            } else {
                (session.append(&mailbox.remote, raw, flags, None)?, false)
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
            Err(refused) if refused.is_refusal() => {}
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

/// Find the result of an APPEND that returned no UID or lost its tagged reply.
fn resolve_imap(
    ctx: &Ctx<'_>,
    account: &Account,
    raw: &[u8],
    settings: &ServerSettings,
    copy: OutboxCopy,
) -> Result<OutboxCopy, Error> {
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
    let current = session.enter(&target.remote)?;
    let first = if current == validity { first } else { 1 };
    let found = session.fetch_from(first)?.into_iter().find(|message| {
        parse::listing(&message.header).message_id.as_deref() == Some(message_id.as_str())
    });
    session.logout();
    let Some(found) = found else {
        return Err(protocol(
            "the appended message could not be identified by its Message-ID",
        ));
    };
    Ok(OutboxCopy::Imap {
        mailbox,
        validity: current,
        first,
        uid: Some(found.uid),
    })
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
                subscribed: mailbox.subscribed,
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
    let secret = credentials::resolve(ctx.shared, account.id, &imap.auth, None)?;
    Ok(ctx.shared.connector.connect(
        &imap.incoming,
        &Login {
            username: &imap.username,
            credential: secret.credential(),
        },
    )?)
}

fn store_session(
    ctx: &Ctx<'_>,
    account: &Account,
    settings: &ServerSettings,
) -> Result<Box<dyn StoreSession>, Error> {
    let (connector, endpoint, username, account_id, purpose) = match settings {
        ServerSettings::Jmap(jmap) => (
            &ctx.shared.jmap,
            jmap.session_url.as_str(),
            jmap.username.as_str(),
            jmap.account_id.as_deref(),
            TokenPurpose::Mail,
        ),
        ServerSettings::Graph(graph) => (
            &ctx.shared.graph,
            "",
            graph.mailbox.as_ref().map_or("", EmailAddress::as_str),
            None,
            TokenPurpose::Graph,
        ),
        ServerSettings::Gmail(gmail) => {
            return driver::gmail::open(ctx.shared, account.id, account.address.as_str(), gmail);
        }
        _ => return Err(protocol("the account no longer uses an object store")),
    };
    let secret = credentials::resolve_for(ctx.shared, account.id, &settings.auth(), None, purpose)?;
    let session = connector.connect_account(
        endpoint,
        &Login {
            username,
            credential: secret.credential(),
        },
        account_id,
    )?;
    ctx.shared
        .submissions
        .store(account.id, session.features(), ctx.shared.clock.now());
    Ok(session)
}

fn set_phase(ctx: &Ctx<'_>, id: OutboxId, phase: &OutboxPhase) -> Result<(), Error> {
    checkpoint(&mut ctx.lock()?, id, phase)
}

fn checkpoint(storage: &mut Locked<'_>, id: OutboxId, phase: &OutboxPhase) -> Result<(), Error> {
    storage
        .set_outbox_progress(id, None, Some(phase))?
        .ok_or(Error::OutboxNotFound(id))?;
    Ok(())
}

fn mark_submitted(
    ctx: &Ctx<'_>,
    entry: &OutboxEntry,
    phase: &OutboxPhase,
    state: Option<&OutboxState>,
) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    storage
        .set_outbox_progress(entry.item.id, state, Some(phase))?
        .ok_or(Error::OutboxNotFound(entry.item.id))?;
    mark_receipt(&mut storage, entry)?;
    mark_originals(&mut storage, entry)?;
    if entry.reply_of.is_some() || entry.forward_of.is_some() || entry.receipt_for.is_some() {
        ctx.shared
            .send(ctx.account, crate::shared::Control::PushFlags);
    }
    Ok(())
}

fn mark_failed(ctx: &Ctx<'_>, entry: &OutboxEntry, error: Error) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let id = entry.item.id;
    let Some(current) = storage.outbox_entry(id)? else {
        return Ok(()); // Concurrent cancellation or account removal.
    };
    let failure = match current.phase {
        OutboxPhase::Submitting => Failure::new(
            FailureKind::Conflict,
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
            let temporary = matches!(&error,
                Error::Remote(remote) if matches!(remote.kind, RemoteErrorKind::Unreachable | RemoteErrorKind::Deferred)
            ) || matches!(&error, Error::Auth(auth) if auth.kind == AuthErrorKind::Unreachable)
                || matches!(&error, Error::Storage(_) | Error::Poisoned);
            let failure = Failure::from(error);
            if !temporary && failure.kind == FailureKind::Unavailable {
                Failure::new(FailureKind::Conflict, failure.message)
            } else {
                failure
            }
        }
    };
    storage.set_outbox_state(id, &OutboxState::Failed(failure))?;
    announce_outbox(&storage)
}

fn cache(
    storage: &mut Locked<'_>,
    account: &Account,
    entry: &OutboxEntry,
    copy: OutboxCopy,
    raw: Vec<u8>,
    flags: MessageFlags,
) -> Result<MessageId, Error> {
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
        return Ok(id);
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
            has_attachments: text.has_attachments,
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
    Ok(id)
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
            mark_originals(storage, entry)?;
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
    storage.delete_outbox(id)?;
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

fn mark_originals(storage: &mut Locked<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    for (id, answer) in [(entry.reply_of, true), (entry.forward_of, false)] {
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
    if let Some(id) = entry.receipt_for
        && let Some(location) = storage.message_location(id)?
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
