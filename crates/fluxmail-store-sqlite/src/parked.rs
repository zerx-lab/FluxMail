//! What only this device knows of the messages of a mailbox its account
//! switched away from. No local alarm should fire while its mailbox is
//! closed, or be mistaken for mail in a different shared mailbox.

use std::collections::BTreeSet;

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, MessageId, MessageSummary};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::decode;
use crate::db::{column, exec, query, write};
use crate::entity::message_link::OWN;
use crate::marks::key_sql;
use crate::messages::summaries_in_order;
use crate::organizer;

/// Notes the mailbox the account has open, by a name no other one has.
pub(crate) fn set_opened(
    db: &impl ConnectionTrait,
    account: AccountId,
    opened: &str,
) -> Result<(), StorageError> {
    exec(
        db,
        "UPDATE accounts SET opened_mailbox = ?1 WHERE id = ?2 AND opened_mailbox IS NOT ?1",
        vec![opened.into(), account.get().into()],
    )?;
    Ok(())
}

/// Parks what the messages in the account's server mailboxes would lose with
/// their rows, and forgets which mailbox is open: the next one has not been
/// opened yet.
pub(crate) fn park(db: &impl ConnectionTrait, account: AccountId) -> Result<(), StorageError> {
    exec(
        db,
        &format!(
            "INSERT INTO parked_messages (account_id, opened, folder, remote_id, link, sender,
                 date, snoozed_until, returned_at, tags, reminder_due, reminder_fired, record, unsubscribe_requested_at)
             SELECT a.id, a.opened_mailbox, b.remote, m.remote_id,
                 (SELECT min(l.link) FROM message_links AS l
                  WHERE l.message_id = m.id AND l.kind = {OWN}),
                 {}, m.date, m.snoozed_until, m.returned_at, m.tags, r.due, coalesce(r.fired, 0),
                 local.record, u.requested_at
             FROM accounts AS a
             JOIN mailboxes AS b ON b.account_id = a.id AND b.local = 0
             JOIN messages AS m ON m.mailbox_id = b.id
             LEFT JOIN reply_reminders AS r ON r.message_id = m.id
             LEFT JOIN message_records AS local ON local.message_id = m.id
             LEFT JOIN unsubscribe_requests AS u ON u.message_id = m.id
             WHERE a.id = ? AND a.opened_mailbox IS NOT NULL
               AND (m.snoozed_until IS NOT NULL OR m.returned_at IS NOT NULL
                    OR m.tags <> '[]' OR r.message_id IS NOT NULL OR local.message_id IS NOT NULL
                    OR u.message_id IS NOT NULL)
             ORDER BY m.id",
            key_sql("m.sender_address")
        ),
        vec![account.get().into()],
    )?;
    exec(
        db,
        "UPDATE accounts SET opened_mailbox = NULL WHERE id = ?",
        vec![account.get().into()],
    )?;
    Ok(())
}

/// Gives the messages of the open mailbox that are stored again what was
/// parked of them; a copy in the folder it was in comes first.
pub(crate) fn restore(
    db: &DatabaseConnection,
    account: AccountId,
) -> Result<Vec<MessageSummary>, StorageError> {
    let find = format!(
        "SELECT p.id AS parked, m.id AS message, p.record, p.unsubscribe_requested_at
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
         WHERE p.account_id = ? AND b.account_id = p.account_id AND b.local = 0
           AND m.pending = 0 AND m.date = p.date AND {} = p.sender
         ORDER BY p.id, b.remote = p.folder DESC, m.remote_id IS p.remote_id DESC, m.id",
        key_sql("m.sender_address")
    );
    // Most rounds find nothing: they take no write lock.
    let mut back: Vec<(i64, i64, Option<String>, Option<i64>)> = Vec::new();
    for row in query(db, &find, vec![account.get().into()])? {
        back.push((
            column(&row, "parked")?,
            column(&row, "message")?,
            column(&row, "record")?,
            column(&row, "unsubscribe_requested_at")?,
        ));
    }
    back.dedup_by_key(|(parked, ..)| *parked);
    if back.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        let mut changed = BTreeSet::new();
        for (parked, message, record, requested_at) in back {
            let values = || vec![parked.into(), message.into()];
            if let Some(record) = record {
                organizer::merge_record(txn, MessageId::new(message), decode(&record)?)?;
            }
            if let Some(at) = requested_at {
                organizer::record_unsubscribe(txn, MessageId::new(message), at)?;
            }
            // A tag deleted meanwhile stays deleted.
            exec(
                txn,
                "UPDATE messages SET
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
                "INSERT INTO reply_reminders (message_id, account_id, due, fired)
                 SELECT ?2, account_id, reminder_due, reminder_fired FROM parked_messages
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
        let changed: Vec<i64> = changed.into_iter().collect();
        summaries_in_order(txn, &changed)
    })
}
