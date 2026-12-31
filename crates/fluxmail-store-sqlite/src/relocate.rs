//! Moving and copying messages between mailboxes, and settling what a
//! server answered.
//!
//! A message moved or copied before its server has answered is *pending*:
//! it shows in lists under a placeholder uid, and no sync lookup sees it,
//! since its place on the server is not known. [`relocate`] puts it where
//! the server says, or back where it was.

use std::collections::{BTreeSet, HashMap, HashSet};

use fluxmail_engine::{Relocated, Relocation, StorageError, Uid};
use fluxmail_proto::{MailboxId, MessageId, MessageSummary, OutboxId};
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait};

use crate::attachment_usage;
use crate::db::{backend, column, exec, query, write};
use crate::entity::message;
use crate::kept_records;
use crate::marks;
use crate::messages::{delete_in, same_server_message_sql, summaries_in_order};
use crate::uids;

/// Where a message stands now.
struct Source {
    mailbox: i64,
    account: i64,
    uid: Uid,
    remote_id: Option<String>,
    pending: bool,
}

fn source(db: &impl ConnectionTrait, id: MessageId) -> Result<Option<Source>, StorageError> {
    let rows = query(
        db,
        "SELECT m.mailbox_id, m.uid, m.remote_id, m.pending, b.account_id
         FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
         WHERE m.id = ?",
        vec![id.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(Source {
        mailbox: column(row, "mailbox_id")?,
        account: column(row, "account_id")?,
        uid: column(row, "uid")?,
        remote_id: column(row, "remote_id")?,
        pending: column::<i64>(row, "pending")? != 0,
    }))
}

/// The account owning the mailbox; `None` when there is no such mailbox.
fn account_of(db: &impl ConnectionTrait, mailbox: MailboxId) -> Result<Option<i64>, StorageError> {
    let rows = query(
        db,
        "SELECT account_id FROM mailboxes WHERE id = ?",
        vec![mailbox.get().into()],
    )?;
    rows.first()
        .map(|row| column::<i64>(row, "account_id"))
        .transpose()
}

/// The message other than `except` that has this `remote_id` in the
/// mailbox.
fn holder_of_remote(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    remote_id: &str,
    except: Option<i64>,
) -> Result<Option<i64>, StorageError> {
    let rows = query(
        db,
        "SELECT id FROM messages
         WHERE mailbox_id = ? AND remote_id = ? AND id IS NOT ? LIMIT 1",
        vec![mailbox.get().into(), remote_id.into(), except.into()],
    )?;
    rows.first().map(|row| column(row, "id")).transpose()
}

/// The message other than `except` that has this uid in the mailbox.
fn holder_of_uid(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    uid: Uid,
    except: i64,
) -> Result<Option<i64>, StorageError> {
    let rows = query(
        db,
        "SELECT id FROM messages WHERE mailbox_id = ? AND uid = ? AND id <> ? LIMIT 1",
        vec![mailbox.get().into(), uid.into(), except.into()],
    )?;
    rows.first().map(|row| column(row, "id")).transpose()
}

/// Look up references only when two rows really merge. Both indexes are
/// scoped to one transaction and follow any further moves within it.
#[derive(Default)]
struct Links {
    meetings: Option<HashSet<i64>>,
    replies: Option<HashMap<i64, Vec<i64>>>,
}

/// Deletes a message whose place `holder` has, and which gets its marks and
/// the files kept of it. Returns whether calendar events followed.
fn yield_to(
    db: &impl ConnectionTrait,
    id: MessageId,
    holder: i64,
    marked: &mut BTreeSet<i64>,
    links: &mut Links,
) -> Result<bool, StorageError> {
    let relinked = hand_over_local(db, id, holder, marked, links)?;
    delete(db, id)?;
    Ok(relinked)
}

fn hand_over_local(
    db: &impl ConnectionTrait,
    id: MessageId,
    holder: i64,
    marked: &mut BTreeSet<i64>,
    links: &mut Links,
) -> Result<bool, StorageError> {
    marks::hand_over(db, id.get(), holder, marked)?;
    // A later label can lack the tags and snooze the person set here.
    // Leave its own active snooze alone and never re-arm one already ended.
    let visible = exec(
        db,
        "UPDATE messages AS kept SET
             snoozed_until = coalesce(kept.snoozed_until, CASE
                WHEN kept.returned_at IS NULL OR old.snoozed_until > kept.returned_at
                THEN old.snoozed_until END),
             returned_at = CASE WHEN kept.returned_at IS NULL OR old.returned_at > kept.returned_at
                                THEN old.returned_at ELSE kept.returned_at END,
             tags = (SELECT json_group_array(value) FROM (
                 SELECT value FROM json_each(old.tags)
                 UNION SELECT value FROM json_each(kept.tags) ORDER BY value))
         FROM messages AS old WHERE old.id = ? AND kept.id = ?
           AND ((old.snoozed_until IS NOT NULL AND kept.snoozed_until IS NULL
                 AND (kept.returned_at IS NULL OR old.snoozed_until > kept.returned_at))
             OR (old.returned_at IS NOT NULL
                 AND (kept.returned_at IS NULL OR old.returned_at > kept.returned_at))
             OR (old.tags <> '[]' AND old.tags <> kept.tags))",
        vec![id.get().into(), holder.into()],
    )? > 0;
    crate::organizer::hand_over(db, id, MessageId::new(holder))?;
    relink_replies(db, id, holder, links)?;
    let relinked = relink_events(db, id, holder, &mut links.meetings)?;
    attachment_usage::hand_over(db, id.get(), holder)?;
    // Keep the earliest pending reply reminder. An already-fired one
    // must never supersede a reminder that is still waiting.
    let changed = exec(
        db,
        "INSERT INTO reply_reminders (message_id, account_id, due, fired, required_replies)
         SELECT ?, account_id, due, fired, required_replies FROM reply_reminders WHERE message_id = ?
         ON CONFLICT(message_id) DO UPDATE SET due = excluded.due, fired = excluded.fired, required_replies = excluded.required_replies
         WHERE (excluded.fired, excluded.due) < (reply_reminders.fired, reply_reminders.due)",
        vec![holder.into(), id.get().into()],
    )? > 0;
    if changed {
        exec(
            db,
            "UPDATE messages SET follow_up_done = NULL,
               follow_up_due = (SELECT due FROM reply_reminders WHERE message_id = ?1)
             WHERE id = ?1",
            vec![holder.into()],
        )?;
    }
    if visible || changed {
        marked.insert(holder);
    }
    Ok(relinked)
}

/// A UID collision during reconciliation cannot by itself identify the
/// message that was answered. Verify both rows while they still exist.
fn relink_replies(
    db: &impl ConnectionTrait,
    id: MessageId,
    holder: i64,
    links: &mut Links,
) -> Result<(), StorageError> {
    let queued = match &mut links.replies {
        Some(index) => index,
        unread => {
            let mut index = HashMap::<i64, Vec<i64>>::new();
            for row in query(
                db,
                "SELECT id, reply_of FROM outbox WHERE reply_of IS NOT NULL",
                vec![],
            )? {
                index
                    .entry(column(&row, "reply_of")?)
                    .or_default()
                    .push(column(&row, "id")?);
            }
            unread.insert(index)
        }
    };
    let same = same_server_message_sql("m", "c");
    let sql = format!(
        "SELECT 1 FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
         JOIN messages c ON c.id = ?2 JOIN mailboxes cb ON cb.id = c.mailbox_id
         WHERE m.id = ?1 AND b.account_id = cb.account_id AND b.local = 0 AND cb.local = 0
           AND m.draft = c.draft AND length(coalesce(m.remote_id, m.email_id)) > 0 AND {same}
           AND (?3 OR EXISTS (SELECT 1 FROM reply_deliveries WHERE message_id = ?1))"
    );
    let pending = queued.remove(&id.get()).unwrap_or_default();
    if query(
        db,
        &sql,
        vec![id.get().into(), holder.into(), (!pending.is_empty()).into()],
    )?
    .is_empty()
    {
        return Ok(());
    }
    exec(
        db,
        "UPDATE reply_deliveries SET message_id = ? WHERE message_id = ?",
        vec![holder.into(), id.get().into()],
    )?;
    for outgoing in pending {
        if crate::outbox::direct_reply(db, OutboxId::new(outgoing))?
            .is_some_and(|(original, _)| original == id)
        {
            exec(
                db,
                "UPDATE outbox SET reply_of = ? WHERE id = ? AND reply_of = ?",
                vec![holder.into(), outgoing.into(), id.get().into()],
            )?;
            queued.entry(holder).or_default().push(outgoing);
        }
    }
    Ok(())
}

/// The messages calendar events name, by the series or one occurrence.
const MEETINGS: &str = "
    SELECT message_id FROM calendar_events WHERE message_id IS NOT NULL
    UNION
    SELECT json_extract(o.value, '$.message')
    FROM calendar_events AS e, json_each(e.overrides) AS o
    WHERE json_type(o.value, '$.message') = 'integer'";

/// Points the events of local calendars and of the account's invitation
/// calendar, the series or one occurrence, at the copy that stays. Returns
/// whether any did.
///
/// Finding them by an occurrence reads the calendar, so `meetings` holds the
/// messages events name: read once a batch, when the first copy of it merges.
fn relink_events(
    db: &impl ConnectionTrait,
    id: MessageId,
    holder: i64,
    meetings: &mut Option<HashSet<i64>>,
) -> Result<bool, StorageError> {
    let meetings = match meetings {
        Some(meetings) => meetings,
        unread => unread.insert(
            query(db, MEETINGS, Vec::new())?
                .iter()
                .map(|row| column(row, "message_id"))
                .collect::<Result<_, _>>()?,
        ),
    };
    if !meetings.contains(&id.get()) {
        return Ok(false);
    }
    let relinked = exec(
        db,
        "UPDATE calendar_events SET
             message_id = CASE WHEN message_id = ?1 THEN ?2 ELSE message_id END,
             overrides = (
                 SELECT json_group_array(json(CASE
                     WHEN json_extract(o.value, '$.message') = ?1
                     THEN json_set(o.value, '$.message', ?2) ELSE o.value END) ORDER BY o.key)
                 FROM json_each(overrides) AS o)
         WHERE (message_id = ?1 OR EXISTS (
                 SELECT 1 FROM json_each(overrides) AS o
                 WHERE json_extract(o.value, '$.message') = ?1))
           AND calendar_id IN (
                 SELECT id FROM calendars
                 WHERE parking = 0 AND (kind = 'local' OR kind = 'invitations' AND account_id = (
                     SELECT b.account_id FROM messages AS m
                     JOIN mailboxes AS b ON b.id = m.mailbox_id
                     WHERE m.id = ?2)))",
        vec![id.get().into(), holder.into()],
    )? > 0;
    if relinked {
        meetings.insert(holder);
    }
    Ok(relinked)
}

/// Remote clients can remove one label while the same server message is
/// still stored under others. A manual deletion never enters this path.
/// Also returns whether a kept task reminder came back.
pub(crate) fn remove_synced_copies(
    db: &DatabaseConnection,
    ids: &[MessageId],
) -> Result<(Vec<MessageSummary>, bool), StorageError> {
    if ids.is_empty() {
        return Ok((Vec::new(), false));
    }
    let same = same_server_message_sql("c", "m");
    // Look up siblings only for messages carrying local work. The whole
    // batch, including later delete chunks, is excluded from the outset.
    let sql = format!(
        "WITH gone(id) AS MATERIALIZED (SELECT value FROM json_each(?)),
         meetings(id) AS MATERIALIZED ({MEETINGS})
         SELECT m.id, (
             SELECT c.id FROM messages c
             JOIN mailboxes cb ON cb.id = c.mailbox_id
             WHERE cb.account_id = b.account_id AND cb.local = 0 AND c.pending = 0
                AND c.draft = m.draft AND {same}
                AND c.id NOT IN (SELECT id FROM gone)
             ORDER BY cb.role IN ('trash', 'junk', 'drafts'), cb.role = 'all', c.id
             LIMIT 1
         ) AS holder
         FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
         WHERE m.id IN (SELECT id FROM gone)
           AND b.local = 0 AND m.pending = 0
           AND length(coalesce(m.remote_id, m.email_id)) > 0
           AND (m.snoozed_until IS NOT NULL OR m.returned_at IS NOT NULL OR m.tags <> '[]'
             OR m.pinned = 1 OR m.set_aside = 1 OR m.muted = 1 OR m.screening <> 0
             OR EXISTS (SELECT 1 FROM message_records WHERE message_id = m.id)
             OR EXISTS (SELECT 1 FROM unsubscribe_requests WHERE message_id = m.id)
             OR EXISTS (SELECT 1 FROM reply_reminders WHERE message_id = m.id)
             OR EXISTS (SELECT 1 FROM reply_deliveries WHERE message_id = m.id)
             OR m.id IN (SELECT reply_of FROM outbox WHERE reply_of IS NOT NULL)
             OR EXISTS (SELECT 1 FROM attachment_pins WHERE message_id = m.id)
             OR m.id IN (SELECT id FROM meetings))
         ORDER BY m.id"
    );
    let gone: Vec<i64> = ids.iter().map(|id| id.get()).collect();
    write(db, |txn| {
        let mut changed = BTreeSet::new();
        let mut handed = HashSet::new();
        let mut links = Links::default();
        for row in query(txn, &sql, vec![crate::convert::encode(&gone)?.into()])? {
            if let Some(holder) = column::<Option<i64>>(&row, "holder")? {
                let id = MessageId::new(column(&row, "id")?);
                hand_over_local(txn, id, holder, &mut changed, &mut links)?;
                changed.insert(holder);
                handed.insert(id);
            }
        }
        // No copy is known to be the same on the server: keep what there is.
        let orphans: Vec<MessageId> = ids
            .iter()
            .copied()
            .filter(|id| !handed.contains(id))
            .collect();
        let kept = kept_records::keep(txn, &orphans)?;
        delete_in(txn, ids)?;
        let alarm = kept_records::claim_stored(txn, &kept, &mut changed)?;
        Ok((marked_summaries(txn, changed)?, alarm))
    })
}

/// The summaries of `marked`, by id, those deleted since left out.
fn marked_summaries(
    db: &impl ConnectionTrait,
    marked: BTreeSet<i64>,
) -> Result<Vec<MessageSummary>, StorageError> {
    let marked: Vec<i64> = marked.into_iter().collect();
    summaries_in_order(db, &marked)
}

fn delete(db: &impl ConnectionTrait, id: MessageId) -> Result<(), StorageError> {
    message::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(())
}

// Only moves require a different mailbox. Copies and server reconciliation
// may target the source mailbox, but never another account.
fn relocation_allowed(source: i64, destination: i64, redundant_move: bool) -> bool {
    source == destination && !redundant_move
}

pub(crate) fn move_messages(
    db: &DatabaseConnection,
    ids: &[MessageId],
    to: MailboxId,
    pending: bool,
) -> Result<(Relocated, bool), StorageError> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    write(db, |txn| {
        let Some(account) = account_of(txn, to)? else {
            return Ok(Default::default());
        };
        let (mut top, mut bottom) = (None, None);
        let mut moved = Vec::with_capacity(ids.len());
        let mut dropped = Vec::new();
        let mut marked = BTreeSet::new();
        let (mut links, mut relinked) = (Links::default(), false);
        let mut alarm = false;
        for &id in ids {
            let Some(from) = source(txn, id)? else {
                continue;
            };
            if !relocation_allowed(from.account, account, from.mailbox == to.get()) {
                continue;
            }
            // The target has the message already: that copy stays.
            if let Some(remote) = &from.remote_id
                && let Some(holder) = holder_of_remote(txn, to, remote, Some(id.get()))?
            {
                relinked |= yield_to(txn, id, holder, &mut marked, &mut links)?;
                alarm |= kept_records::claim_restored(txn, from.mailbox, holder, &mut marked)?;
                dropped.push(id);
                continue;
            }
            let uid = if pending {
                uids::placeholder(txn, to, &mut bottom)?
            } else {
                uids::ascending(txn, to, &mut top)?
            };
            exec(
                txn,
                "UPDATE messages SET mailbox_id = ?, uid = ?, pending = ? WHERE id = ?",
                vec![to.get().into(), uid.into(), pending.into(), id.get().into()],
            )?;
            alarm |= kept_records::claim_restored(txn, from.mailbox, id.get(), &mut marked)?;
            moved.push(id.get());
        }
        // Those in `moved` are read as they are now already.
        for id in &moved {
            marked.remove(id);
        }
        let done = Relocated {
            moved: summaries_in_order(txn, &moved)?,
            dropped,
            marked: marked_summaries(txn, marked)?,
            relinked,
        };
        Ok((done, alarm))
    })
}

pub(crate) fn copy_messages(
    db: &DatabaseConnection,
    ids: &[MessageId],
    to: MailboxId,
    pending: bool,
) -> Result<Vec<(MessageId, MessageSummary)>, StorageError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        let Some(account) = account_of(txn, to)? else {
            return Ok(Vec::new());
        };
        let (mut top, mut bottom) = (None, None);
        let mut made: Vec<(MessageId, i64)> = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(from) = source(txn, id)? else {
                continue;
            };
            if !relocation_allowed(from.account, account, false) {
                continue;
            }
            let remote_id = if pending { None } else { from.remote_id };
            if let Some(remote) = &remote_id
                && holder_of_remote(txn, to, remote, None)?.is_some()
            {
                continue;
            }
            let uid = if pending {
                uids::placeholder(txn, to, &mut bottom)?
            } else {
                uids::ascending(txn, to, &mut top)?
            };
            let rows = query(
                txn,
                "INSERT INTO messages (mailbox_id, uid, subject, sender, recipients, cc, date,
                     seen, flagged, answered, draft, forwarded, keywords, tags, size,
                     has_attachments, preview, focused, follow_up_due, follow_up_done, thread,
                     priority, sensitivity, list_id, unsubscribe_hint, category, saved_at,
                     arrived_at, muted, remote_id, email_id, pending, dirty, body_indexed)
                 SELECT ?, ?, subject, sender, recipients, cc, date,
                     seen, flagged, answered, draft, forwarded, keywords, tags, size,
                     has_attachments, preview, focused, follow_up_due, follow_up_done, thread,
                     priority, sensitivity, list_id, unsubscribe_hint, category, saved_at,
                     arrived_at, muted, ?, email_id, ?, 0, body_indexed
                 FROM messages WHERE id = ?
                 RETURNING id",
                vec![
                    to.get().into(),
                    uid.into(),
                    remote_id.into(),
                    pending.into(),
                    id.get().into(),
                ],
            )?;
            let Some(row) = rows.first() else {
                continue;
            };
            let copy = column::<i64>(row, "id")?;
            copy_attachments(txn, id.get(), copy)?;
            made.push((id, copy));
        }
        let copies: Vec<i64> = made.iter().map(|(_, copy)| *copy).collect();
        let mut summaries = summaries_in_order(txn, &copies)?.into_iter();
        Ok(made
            .into_iter()
            .filter_map(|(source, _)| summaries.next().map(|summary| (source, summary)))
            .collect())
    })
}

/// Gives the copy the raw body, the search entry and the links of the
/// message it was made from. Its structure and cached parts are not copied:
/// they are cheap to fetch again and are kept per message.
fn copy_attachments(db: &impl ConnectionTrait, from: i64, to: i64) -> Result<(), StorageError> {
    let values = || vec![to.into(), from.into()];
    exec(
        db,
        "INSERT INTO message_bodies (message_id, raw)
         SELECT ?, raw FROM message_bodies WHERE message_id = ?",
        values(),
    )?;
    exec(
        db,
        "INSERT INTO message_search (rowid, subject, sender, recipients, body, attachments, media_types)
         SELECT ?, subject, sender, recipients, body, attachments, media_types
         FROM message_search WHERE rowid = ?",
        values(),
    )?;
    exec(
        db,
        "INSERT INTO message_links (message_id, kind, link, account_id)
         SELECT ?, kind, link, account_id FROM message_links WHERE message_id = ?",
        values(),
    )?;
    Ok(())
}

pub(crate) fn relocate(
    db: &DatabaseConnection,
    moves: &[Relocation],
) -> Result<(Relocated, bool), StorageError> {
    if moves.is_empty() {
        return Ok(Default::default());
    }
    write(db, |txn| {
        let mut moved = Vec::with_capacity(moves.len());
        let mut dropped = Vec::new();
        let mut marked = BTreeSet::new();
        let (mut links, mut relinked) = (Links::default(), false);
        let mut alarm = false;
        for relocation in moves {
            let id = relocation.id;
            let Some(from) = source(txn, id)? else {
                continue;
            };
            let target = relocation.mailbox;
            let target_account = account_of(txn, target)?;
            // A target of another account is not one the server could name.
            if target_account
                .is_some_and(|account| !relocation_allowed(from.account, account, false))
            {
                continue;
            }
            // A target that is gone, or that holds the new place already, has
            // the message: it is not kept twice.
            if target_account.is_none() {
                delete(txn, id)?;
                dropped.push(id);
                continue;
            }
            let mut holder = match relocation.uid {
                Some(uid) => holder_of_uid(txn, target, uid, id.get())?,
                None => None,
            };
            if holder.is_none()
                && let Some(remote) = &relocation.remote_id
            {
                holder = holder_of_remote(txn, target, remote, Some(id.get()))?;
            }
            if let Some(holder) = holder {
                exec(
                    txn,
                    "UPDATE messages SET saved_at = moved.saved_at
                     FROM (SELECT saved_at FROM messages WHERE id = ?) AS moved
                     WHERE messages.id = ?
                       AND moved.saved_at > COALESCE(messages.saved_at, messages.date)",
                    vec![id.get().into(), holder.into()],
                )?;
                relinked |= yield_to(txn, id, holder, &mut marked, &mut links)?;
                alarm |= kept_records::claim_restored(txn, from.mailbox, holder, &mut marked)?;
                dropped.push(id);
                continue;
            }
            let uid = match relocation.uid {
                Some(uid) => uid,
                // Settled there already: it keeps its number.
                None if from.mailbox == target.get() && !from.pending => from.uid,
                None => uids::ascending(txn, target, &mut None)?,
            };
            if from.mailbox != target.get()
                || from.uid != uid
                || from.remote_id != relocation.remote_id
                || from.pending
            {
                exec(
                    txn,
                    "UPDATE messages SET mailbox_id = ?, uid = ?, remote_id = ?, pending = 0
                     WHERE id = ?",
                    vec![
                        target.get().into(),
                        uid.into(),
                        relocation.remote_id.clone().into(),
                        id.get().into(),
                    ],
                )?;
            }
            alarm |= kept_records::claim_restored(txn, from.mailbox, id.get(), &mut marked)?;
            moved.push(id.get());
        }
        // Those in `moved` are read as they are now already.
        for id in &moved {
            marked.remove(id);
        }
        let done = Relocated {
            moved: summaries_in_order(txn, &moved)?,
            dropped,
            marked: marked_summaries(txn, marked)?,
            relinked,
        };
        Ok((done, alarm))
    })
}
