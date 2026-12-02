//! Runs queued work. Checkpoint every operation that can succeed despite a lost reply.

use fluxmail_proto::{
    Account, Event, Failure, FailureKind, MailboxId, MailboxRole, MessageFlags, MessageId,
    OutboxId, OutboxKind, OutboxState, ServerSettings,
};

use super::{MDN_SENT, announce_outbox, configured};
use crate::driver::{self, credentials};
use crate::engine::place::announce_mailboxes;
use crate::ops::{self, Op, Origin};
use crate::shared::{Ctx, Locked};
use crate::{
    AuthErrorKind, Error, Login, MailSession, MailboxRecord, NewMessage, OutboxCopy, OutboxEntry,
    OutboxPhase, RemoteError, RemoteErrorKind, StoreSession, StoredMailbox, ThreadLinks,
    TokenPurpose, Uid, parse,
};

struct Delivery {
    entry: OutboxEntry,
    raw: Vec<u8>,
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
        let Some(Delivery {
            entry,
            raw,
            account,
        }) = claim(ctx, id)?
        else {
            continue;
        };
        let result = deliver(ctx, &account, &entry, raw);
        match result {
            Ok(()) => changed = true,
            Err(Error::SyncStopped) => break,
            Err(error) => mark_failed(ctx, &entry, error)?,
        }
    }
    Ok(changed)
}

/// Reads the body and claims the item under one lock, against cancellation or explicit retry.
fn claim(ctx: &Ctx<'_>, id: OutboxId) -> Result<Option<Delivery>, Error> {
    let mut storage = ctx.lock()?;
    let Some(entry) = storage.outbox_entry(id)? else {
        return Ok(None);
    };
    if matches!(&entry.item.state, OutboxState::Failed(failure) if failure.kind != FailureKind::Unavailable)
    {
        return Ok(None);
    }
    let account = configured(&*storage, entry.item.account)?;
    let raw = storage.outbox_raw(id)?.ok_or(Error::OutboxNotFound(id))?;
    let changed = entry.item.state != OutboxState::Working;
    let entry = storage
        .set_outbox_state(id, &OutboxState::Working)?
        .ok_or(Error::OutboxNotFound(id))?;
    if changed {
        announce_outbox(&storage)?;
    }
    Ok(Some(Delivery {
        entry,
        raw,
        account,
    }))
}

fn deliver(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: Vec<u8>,
) -> Result<(), Error> {
    let id = entry.item.id;
    let sending = entry.item.kind == OutboxKind::Send;
    let role = if sending {
        MailboxRole::Sent
    } else {
        MailboxRole::Drafts
    };
    let settings = account
        .settings
        .as_ref()
        .ok_or(Error::AccountNotConfigured(account.id))?;
    let mut phase = entry.phase.clone();
    if phase == OutboxPhase::Submitting {
        return Err(protocol("the previous submission may have succeeded"));
    }
    if sending && phase == OutboxPhase::Ready {
        phase = submit(ctx, account, entry, &raw, settings)?;
    }
    let flags = MessageFlags {
        seen: true,
        draft: !sending,
        ..MessageFlags::default()
    };
    let copy = match phase {
        OutboxPhase::Filed(copy) => copy,
        OutboxPhase::Ready | OutboxPhase::Submitted => {
            let mailbox = destination(ctx, account, settings, role)?;
            Some(append(
                ctx, account, entry, &raw, settings, &mailbox, flags,
            )?)
        }
        OutboxPhase::Appending(Some(copy @ OutboxCopy::Imap { .. })) => {
            let copy = resolve_imap(ctx, account, &raw, settings, copy)?;
            set_phase(ctx, id, &OutboxPhase::Filed(Some(copy.clone())))?;
            Some(copy)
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
    let mut storage = ctx.lock()?;
    let saved = copy
        .map(|copy| cache(&mut storage, account, entry, copy, raw, flags))
        .transpose()?;
    if sending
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

fn submit(
    ctx: &Ctx<'_>,
    account: &Account,
    entry: &OutboxEntry,
    raw: &[u8],
    settings: &ServerSettings,
) -> Result<OutboxPhase, Error> {
    let id = entry.item.id;
    if let Some(endpoint) = settings.smtp() {
        let secret = credentials::resolve(ctx.shared, account.id, settings.auth(), None)?;
        let login = Login {
            username: settings.username().unwrap_or(account.address.as_str()),
            credential: secret.credential(),
        };
        let mut smtp = ctx.shared.submitter.connect(endpoint, &login)?;
        set_phase(ctx, id, &OutboxPhase::Submitting)?;
        smtp.send(&entry.envelope, raw)?;
        mark_submitted(ctx, entry, &OutboxPhase::Submitted)?;
        smtp.quit();
        return Ok(OutboxPhase::Submitted);
    }
    let mut session = store_session(ctx, account, settings)?;
    let sent = if matches!(settings, ServerSettings::Jmap(_)) {
        let stored = listed_destination(&ctx.lock()?, ctx.account, MailboxRole::Sent)?;
        let sent = match stored {
            Some(stored) => Some(stored.remote),
            None => session
                .folders()?
                .into_iter()
                .find(|folder| folder.role == Some(MailboxRole::Sent))
                .map(|folder| folder.id),
        };
        Some(sent.ok_or(Error::NoRoleMailbox {
            account: ctx.account,
            role: MailboxRole::Sent,
        })?)
    } else {
        None
    };
    set_phase(ctx, id, &OutboxPhase::Submitting)?;
    session.submit(raw, &entry.envelope, sent.as_deref())?;
    let phase = OutboxPhase::Filed(None);
    mark_submitted(ctx, entry, &phase)?;
    session.close();
    Ok(phase)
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
    let current = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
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
            .enqueue(&mut **storage, account.id, now)?;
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
