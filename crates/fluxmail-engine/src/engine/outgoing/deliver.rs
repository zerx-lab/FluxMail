//! Runs queued work. Checkpoint every operation that can succeed despite a lost reply.

use fluxmail_proto::{
    Account, Event, Failure, FailureKind, MailboxId, MailboxRole, MessageFlags, MessageId,
    OutboxId, OutboxKind, OutboxState, ServerSettings,
};

use super::{MDN_SENT, announce_outbox, configured, finish_cancel};
use crate::driver::{self, credentials};
use crate::engine::place::announce_mailboxes;
use crate::ops::{self, Op, Origin};
use crate::shared::{Ctx, Locked};
use crate::{
    AuthErrorKind, Error, Login, MailSession, MailboxRecord, NewMessage, OutboxCopy, OutboxEntry,
    OutboxPhase, RemoteError, RemoteErrorKind, StoreSession, StoredMailbox, SubmissionStatus,
    ThreadLinks, TokenPurpose, Uid, parse,
};

struct Delivery {
    entry: OutboxEntry,
    account: Account,
}

/// Attempts each eligible entry once. Returns whether sync should replay changes immediately.
pub(crate) fn drain(ctx: &Ctx<'_>, mut between: impl FnMut() -> bool) -> Result<bool, Error> {
    let entries = ctx.lock()?.outbox(Some(ctx.account))?;
    let mut changed = false;
    for entry in entries {
        if !between() {
            break;
        }
        let id = entry.item.id;
        let Some(Delivery { entry, account }) = claim(ctx, id)? else {
            continue;
        };
        match deliver(ctx, &account, &entry) {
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
        OutboxPhase::LocalHold { until } if *until > now => return Ok(None),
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

fn deliver(ctx: &Ctx<'_>, account: &Account, entry: &OutboxEntry) -> Result<bool, Error> {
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
            return start_undo(ctx, account, entry, settings, *until);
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
        OutboxPhase::Ready | OutboxPhase::LocalHold { .. } | OutboxPhase::Submitted => {
            let raw = read_raw()?;
            let file_separately = !sending
                || entry.phase == OutboxPhase::Submitted
                || submit(ctx, account, entry, &raw, settings)?;
            let copy = if file_separately {
                let role = if sending {
                    MailboxRole::Sent
                } else {
                    MailboxRole::Drafts
                };
                let mailbox = destination(ctx, account, settings, role)?;
                Some(append(
                    ctx, account, entry, &raw, settings, &mailbox, flags,
                )?)
            } else {
                None
            };
            (raw, copy)
        }
        OutboxPhase::Filed(None) => {
            complete(ctx, account, entry, settings, None)?;
            return Ok(true);
        }
        OutboxPhase::Filed(Some(copy)) => (read_raw()?, Some(copy.clone())),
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
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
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

fn start_undo(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    settings: &ServerSettings,
    until: i64,
) -> Result<bool, Error> {
    let remaining = until.saturating_sub(ctx.shared.clock.now());
    if remaining <= 0 || !matches!(settings, ServerSettings::Jmap(_)) {
        return hold_locally(ctx, account, entry, until);
    }
    let mut session = match store_session(ctx, account, settings) {
        Ok(session) => session,
        Err(Error::Remote(_) | Error::Auth(_)) => return hold_locally(ctx, account, entry, until),
        Err(error) => return Err(error),
    };
    let limit = i64::from(session.max_delayed_send());
    if limit < until.saturating_sub(ctx.shared.clock.now()) {
        session.close();
        return hold_locally(ctx, account, entry, until);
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
            return hold_locally(ctx, account, entry, until);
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

fn hold_locally(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    until: i64,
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
    deliver(ctx, account, &current)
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
            mark_submitted(ctx, entry, &OutboxPhase::Filed(None))?;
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
) -> Result<bool, Error> {
    let id = entry.item.id;
    if let Some(endpoint) = settings.smtp() {
        let secret = credentials::resolve(ctx.shared, account.id, settings.auth(), None)?;
        let login = Login {
            username: settings.username().unwrap_or(account.address.as_str()),
            credential: secret.credential(),
        };
        let mut smtp = ctx.shared.submitter.connect(endpoint, &login)?;
        if let Err(error) = within_limit(raw, smtp.features().max_size) {
            smtp.quit();
            return Err(error);
        }
        set_phase(ctx, id, &OutboxPhase::Submitting)?;
        smtp.send(&entry.envelope, raw)?;
        mark_submitted(ctx, entry, &OutboxPhase::Submitted)?;
        smtp.quit();
        return Ok(true);
    }
    let mut session = store_session(ctx, account, settings)?;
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
    session.submit(raw, &entry.envelope, sent.as_deref())?;
    let phase = OutboxPhase::Filed(None);
    mark_submitted(ctx, entry, &phase)?;
    session.close();
    Ok(false)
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
            let appended =
                imap.append(&mailbox.remote, raw, flags, &[], Some(entry.item.queued_at))?;
            let copy = OutboxCopy::Imap {
                mailbox: target,
                validity: appended.map_or(status.uid_validity, |(validity, _)| validity),
                first,
                uid: appended.map(|(_, uid)| uid),
            };
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
            imap.logout();
            return Ok(copy);
        }
        ServerSettings::Jmap(_) | ServerSettings::Graph | ServerSettings::Gmail => {
            let mut session = store_session(ctx, account, settings)?;
            if let Err(error) = within_limit(raw, session.features().max_upload) {
                session.close();
                return Err(error);
            }
            set_phase(ctx, id, &OutboxPhase::Appending(None))?;
            let remote_id = session.append(&mailbox.remote, raw, flags)?;
            let copy = OutboxCopy::Store {
                mailbox: target,
                id: remote_id,
            };
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
            session.close();
            return Ok(copy);
        }
    };
    set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
    Ok(copy)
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
    let secret = credentials::resolve(ctx.shared, account.id, imap.auth, None)?;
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
    let (connector, endpoint, username, purpose) = match settings {
        ServerSettings::Jmap(jmap) => (
            &ctx.shared.jmap,
            jmap.session_url.as_str(),
            jmap.username.as_str(),
            TokenPurpose::Mail,
        ),
        ServerSettings::Graph => (
            &ctx.shared.graph,
            "",
            account.address.as_str(),
            TokenPurpose::Graph,
        ),
        ServerSettings::Gmail => {
            return driver::open_gmail(ctx.shared, account.id, account.address.as_str());
        }
        _ => return Err(protocol("the account no longer uses an object store")),
    };
    let secret = credentials::resolve_for(ctx.shared, account.id, settings.auth(), None, purpose)?;
    Ok(connector.connect(
        endpoint,
        &Login {
            username,
            credential: secret.credential(),
        },
    )?)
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

fn mark_submitted(ctx: &Ctx<'_>, entry: &OutboxEntry, phase: &OutboxPhase) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    checkpoint(&mut storage, entry.item.id, phase)?;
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
                Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable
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
            subject: listing.subject,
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
        if !location.local {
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
