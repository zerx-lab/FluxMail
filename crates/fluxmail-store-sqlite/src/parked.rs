//! What only this device knows of the messages of a mailbox its account
//! switched away from. No local alarm should fire while its mailbox is
//! closed, or be mistaken for mail in a different shared mailbox.

pub(crate) mod calendar_sources;
mod calendars;
pub(crate) use calendars::opened;

use std::collections::{BTreeSet, HashMap};

use fluxmail_engine::{ParkedMatches, StorageError};
use fluxmail_proto::{AccountId, MessageId, MessageSummary};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::decode;
use crate::db::{column, exec, query, write};
use crate::entity::message_link::OWN;
use crate::marks::{key_sql, mute_joined};
use crate::messages::summaries_in_order;
use crate::organizer;

/// Notes the mailbox the account has open, by a name no other one has.
pub(crate) fn set_opened(
    db: &DatabaseConnection,
    account: AccountId,
    opened: &str,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let previous = calendars::opened(txn, account)?;
        if previous.as_deref() == Some(opened) {
            return Ok(false);
        }
        // The server can change its preferred mailbox between sessions.
        let parked = previous.is_some() && calendars::park(txn, account, previous.as_deref())?;
        exec(
            txn,
            "UPDATE accounts SET opened_mailbox = ? WHERE id = ?",
            vec![opened.into(), account.get().into()],
        )?;
        Ok(calendars::restore(txn, account, opened)? || parked)
    })
}

/// Parks what the messages in the account's server mailboxes would lose with
/// their rows, and forgets which mailbox is open: the next one has not been
/// opened yet.
pub(crate) fn park(db: &impl ConnectionTrait, account: AccountId) -> Result<(), StorageError> {
    let previous = calendars::opened(db, account)?;
    calendars::park(db, account, previous.as_deref())?;
    exec(
        db,
        &format!(
            "INSERT INTO parked_messages (account_id, opened, folder, remote_id, link, sender,
                 date, snoozed_until, returned_at, tags, reminder_due, reminder_fired, required_replies, record, unsubscribe_requested_at,
                 pinned, set_aside, muted, screening)
             SELECT a.id, a.opened_mailbox, b.remote, m.remote_id,
                 (SELECT min(l.link) FROM message_links AS l
                  WHERE l.message_id = m.id AND l.kind = {OWN}),
                 {}, m.date, m.snoozed_until, m.returned_at, m.tags, r.due, coalesce(r.fired, 0), r.required_replies,
                 local.record, u.requested_at, m.pinned, m.set_aside, m.muted, m.screening
             FROM accounts AS a
             JOIN mailboxes AS b ON b.account_id = a.id AND b.local = 0
             JOIN messages AS m ON m.mailbox_id = b.id
             LEFT JOIN reply_reminders AS r ON r.message_id = m.id
             LEFT JOIN message_records AS local ON local.message_id = m.id
             LEFT JOIN unsubscribe_requests AS u ON u.message_id = m.id
             WHERE a.id = ? AND a.opened_mailbox IS NOT NULL
               AND (m.snoozed_until IS NOT NULL OR m.returned_at IS NOT NULL
                    OR m.tags <> '[]' OR r.message_id IS NOT NULL OR local.message_id IS NOT NULL
                    OR u.message_id IS NOT NULL
                    OR m.pinned = 1 OR m.set_aside = 1 OR m.muted = 1 OR m.screening <> 0)
             ORDER BY m.id",
            key_sql("m.sender_address")
        ),
        vec![account.get().into()],
    )?;
    // A switch cascades through the folders after opened_mailbox is
    // cleared. Do not let the deletion keep a second, unscoped copy of the
    // marks and records just parked. Local folders stay open.
    if previous.is_some() {
        for table in ["message_records", "unsubscribe_requests"] {
            exec(
                db,
                &format!(
                    "DELETE FROM {table} WHERE message_id IN (
                         SELECT m.id FROM mailboxes AS b JOIN messages AS m ON m.mailbox_id = b.id
                         WHERE b.account_id = ? AND b.local = 0)"
                ),
                vec![account.get().into()],
            )?;
        }
        exec(
            db,
            "UPDATE messages SET pinned = 0, set_aside = 0, muted = 0, screening = 0
             WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ? AND local = 0)
               AND (pinned = 1 OR set_aside = 1 OR muted = 1 OR screening <> 0)",
            vec![account.get().into()],
        )?;
    }
    exec(
        db,
        "UPDATE accounts SET opened_mailbox = NULL WHERE id = ?",
        vec![account.get().into()],
    )?;
    Ok(())
}

/// Forgets which mailbox is open and leaves its data with the account: the
/// next protocol reads the same mailbox. What is kept under the mailbox's
/// name goes unscoped, so that the new copies can claim it.
pub(crate) fn close(db: &impl ConnectionTrait, account: AccountId) -> Result<(), StorageError> {
    const NAME: &str = "(SELECT opened_mailbox FROM accounts WHERE id = ?1)";
    for sql in [
        format!("UPDATE kept_marks SET opened = NULL WHERE account_id = ?1 AND opened = {NAME}"),
        format!("UPDATE kept_records SET opened = NULL WHERE account_id = ?1 AND opened = {NAME}"),
        format!(
            "INSERT INTO subscription_requests (account_id, opened, sender, list_id, requested_at)
             SELECT account_id, '', sender, list_id, requested_at FROM subscription_requests
             WHERE account_id = ?1 AND opened = {NAME}
             ON CONFLICT(account_id, opened, sender, list_id)
                 DO UPDATE SET requested_at = max(requested_at, excluded.requested_at)"
        ),
        format!("DELETE FROM subscription_requests WHERE account_id = ?1 AND opened = {NAME}"),
        "UPDATE accounts SET opened_mailbox = NULL WHERE id = ?1".to_owned(),
    ] {
        exec(db, &sql, vec![account.get().into()])?;
    }
    Ok(())
}

/// Gives the messages of the open mailbox their parked data once both
/// the original and the restored copy can be identified unambiguously.
pub(crate) fn restore(
    db: &DatabaseConnection,
    account: AccountId,
) -> Result<Vec<MessageSummary>, StorageError> {
    let find = format!(
        "SELECT p.id AS parked, m.id AS message, p.record, p.unsubscribe_requested_at,
                m.remote_id = p.remote_id AS same_server, b.remote = p.folder AS same_folder,
                r.message_id IS NOT NULL OR u.message_id IS NOT NULL AS occupied
         FROM parked_messages AS p
         JOIN accounts AS a ON a.id = p.account_id AND a.opened_mailbox = p.opened
         CROSS JOIN messages AS m ON m.id IN (
             SELECT l.message_id FROM message_links AS l
             WHERE l.account_id = p.account_id AND l.link = p.link AND l.kind = {OWN}
             UNION
             SELECT s.id FROM messages AS s
             WHERE s.remote_id = p.remote_id AND s.mailbox_id IN
                 (SELECT id FROM mailboxes WHERE account_id = p.account_id))
         JOIN mailboxes AS b ON b.id = m.mailbox_id
         LEFT JOIN message_records AS r ON r.message_id = m.id
         LEFT JOIN unsubscribe_requests AS u ON u.message_id = m.id
         WHERE p.account_id = ? AND b.account_id = p.account_id AND b.local = 0
           AND m.pending = 0 AND m.date = p.date AND {} = p.sender
           AND (p.remote_id IS NULL OR m.remote_id IS NULL OR m.remote_id = p.remote_id
                OR (p.pinned = 0 AND p.set_aside = 0 AND p.muted = 0 AND p.screening = 0))",
        key_sql("m.sender_address")
    );
    // Most rounds find nothing: they take no write lock.
    let mut matches = ParkedMatches::default();
    let mut private = HashMap::new();
    for row in query(db, &find, vec![account.get().into()])? {
        let parked: i64 = column(&row, "parked")?;
        let record: Option<String> = column(&row, "record")?;
        let requested_at: Option<i64> = column(&row, "unsubscribe_requested_at")?;
        let held = record.is_some() || requested_at.is_some();
        matches.consider(
            parked,
            MessageId::new(column(&row, "message")?),
            column(&row, "same_server")?,
            column(&row, "same_folder")?,
            held,
            column(&row, "occupied")?,
        );
        if held {
            private.insert(parked, (record, requested_at));
        }
    }
    let back = matches.resolve();
    if back.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        let mut changed = BTreeSet::new();
        // Latest first: what was set meanwhile wins over an older row.
        for (parked, id) in back.into_iter().rev() {
            let message = id.get();
            let values = || vec![parked.into(), message.into()];
            if let Some((record, requested_at)) = private.remove(&parked) {
                if let Some(record) = record {
                    organizer::merge_record(txn, id, decode(&record)?)?;
                }
                if let Some(at) = requested_at {
                    organizer::record_unsubscribe(txn, id, at)?;
                }
            }
            // A tag deleted meanwhile stays deleted.
            exec(
                txn,
                "UPDATE messages SET
                     pinned = max(messages.pinned, p.pinned),
                     set_aside = max(messages.set_aside, p.set_aside),
                     muted = max(messages.muted, p.muted),
                     screening = max(messages.screening, p.screening),
                     snoozed_until = coalesce(messages.snoozed_until, p.snoozed_until),
                     returned_at = coalesce(messages.returned_at, p.returned_at),
                     tags = (SELECT json_group_array(id) FROM (
                         SELECT t.id AS id FROM tags AS t
                         WHERE t.id IN (SELECT value FROM json_each(messages.tags))
                            OR t.id IN (SELECT value FROM json_each(p.tags))
                         ORDER BY t.id))
                 FROM parked_messages AS p WHERE p.id = ?1 AND messages.id = ?2",
                values(),
            )?;
            let reminded = exec(
                txn,
                "INSERT INTO reply_reminders (message_id, account_id, due, fired, required_replies)
                 SELECT ?2, account_id, reminder_due, reminder_fired, required_replies FROM parked_messages
                 WHERE id = ?1 AND reminder_due IS NOT NULL
                 ON CONFLICT (message_id) DO NOTHING",
                values(),
            )?;
            if reminded > 0 {
                exec(
                    txn,
                    "UPDATE messages SET follow_up_done = NULL, follow_up_due =
                         (SELECT reminder_due FROM parked_messages WHERE id = ?1)
                     WHERE id = ?2",
                    values(),
                )?;
            }
            exec(
                txn,
                "DELETE FROM parked_messages WHERE id = ?",
                vec![parked.into()],
            )?;
            changed.insert(message);
        }
        // A reply can have joined this conversation before the sync
        // round restored its original muted message.
        mute_joined(txn, &changed.iter().copied().collect(), &mut changed)?;
        let changed: Vec<i64> = changed.into_iter().collect();
        summaries_in_order(txn, &changed)
    })
}
