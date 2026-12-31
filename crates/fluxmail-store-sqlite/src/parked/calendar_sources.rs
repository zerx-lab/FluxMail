//! The link to a meeting's actual mail is independent of any tags or
//! follow-up records on that mail. A Message-ID alone does not identify a
//! particular invitation, update, or copy of the mail in a folder.

use fluxmail_engine::StorageError;
use fluxmail_proto::AccountId;
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::db::{column, exec, query, write};
use crate::entity::message_link::OWN;
use crate::marks::key_sql;

/// While both the active invitation calendar and the old mail still exist.
/// An embedded exception may share its message with the series. A detached
/// update can instead have its own source. Preserve pending links if the
/// mailbox is closed again before the old mail has returned.
pub(super) fn park(
    db: &impl ConnectionTrait,
    account: AccountId,
    opened: &str,
) -> Result<(), StorageError> {
    let sender = key_sql("m.sender_address");
    exec(
        db,
        &format!(
            "WITH meetings AS (
                 SELECT e.id, e.message_id, e.overrides
                 FROM calendars c JOIN calendar_events e ON e.calendar_id = c.id
                 WHERE c.account_id = ?1 AND c.kind = 'invitations' AND c.parking = 0
             ), sources (event_id, old) AS (
                 SELECT id, message_id FROM meetings WHERE message_id IS NOT NULL
                 UNION
                 SELECT e.id, json_extract(o.value, '$.message')
                 FROM meetings e, json_each(e.overrides) o
                 WHERE json_type(o.value, '$.message') = 'integer'
             )
             INSERT INTO calendar_source_links
                 (event_id, old_message_id, account_id, opened, folder, remote_id, sender, date, link)
             SELECT s.event_id, s.old, ?1, ?2, b.remote, m.remote_id, {sender}, m.date,
                 (SELECT min(l.link) FROM message_links l WHERE l.message_id = m.id AND l.kind = {OWN})
             FROM sources s JOIN messages m ON m.id = s.old
             JOIN mailboxes b ON b.id = m.mailbox_id
             WHERE b.account_id = ?1 AND b.local = 0 AND m.pending = 0
               AND m.remote_id IS NOT NULL AND m.remote_id <> '' AND {sender} <> ''
             ON CONFLICT (event_id, old_message_id) DO NOTHING"
        ),
        vec![account.get().into(), opened.into()],
    )?;
    Ok(())
}

/// Start with only this open mailbox's pending links. Both the lookup of
/// the folder and the lookup of its server message use existing indexes.
pub(crate) fn restore(db: &DatabaseConnection, account: AccountId) -> Result<bool, StorageError> {
    let find = format!(
        "SELECT p.event_id, p.old_message_id,
             e.message_id IS p.old_message_id OR EXISTS (
                SELECT 1 FROM json_each(e.overrides) o
                WHERE json_extract(o.value, '$.message') = p.old_message_id
             ) AS linked,
             (SELECT CASE WHEN count(*) = 1 THEN min(m.id) END
              FROM mailboxes b CROSS JOIN messages m ON m.mailbox_id = b.id
              WHERE b.account_id = p.account_id AND b.local = 0 AND b.remote = p.folder
                AND m.remote_id = p.remote_id AND m.pending = 0
                AND m.date = p.date AND {} = p.sender
                AND (p.link IS NULL OR EXISTS (
                    SELECT 1 FROM message_links l
                    WHERE l.message_id = m.id AND l.kind = {OWN} AND l.link = p.link
                ))) AS replacement
         FROM accounts a
         CROSS JOIN calendar_source_links p ON p.account_id = a.id AND p.opened = a.opened_mailbox
         CROSS JOIN calendar_events e ON e.id = p.event_id
         CROSS JOIN calendars c ON c.id = e.calendar_id
         WHERE a.id = ?1 AND c.account_id = ?1 AND c.kind = 'invitations' AND c.parking = 0",
        key_sql("m.sender_address")
    );
    let mut ready = Vec::new();
    for row in query(db, &find, vec![account.get().into()])? {
        let event: i64 = column(&row, "event_id")?;
        let old: i64 = column(&row, "old_message_id")?;
        let linked: bool = column(&row, "linked")?;
        let replacement: Option<i64> = column(&row, "replacement")?;
        if !linked || replacement.is_some() {
            ready.push((event, old, replacement.filter(|id| linked && *id != old)));
        }
    }
    if ready.is_empty() {
        return Ok(false);
    }
    write(db, |txn| {
        let mut changed = false;
        for &(event, old, replacement) in &ready {
            if let Some(new) = replacement {
                // Change only still-matching message ids. A newer update
                // can already have replaced the series or one occurrence.
                changed |= exec(
                    txn,
                    "UPDATE calendar_events SET message_id = ?3
                     WHERE id = ?1 AND message_id = ?2",
                    vec![event.into(), old.into(), new.into()],
                )? > 0;
                changed |= exec(
                    txn,
                    "UPDATE calendar_events SET overrides = (
                        SELECT json_group_array(json(CASE
                            WHEN json_extract(o.value, '$.message') = ?2
                            THEN json_set(o.value, '$.message', ?3) ELSE o.value END) ORDER BY o.key)
                        FROM json_each(overrides) o
                     ) WHERE id = ?1 AND EXISTS (
                        SELECT 1 FROM json_each(overrides) o
                        WHERE json_extract(o.value, '$.message') = ?2
                     )",
                    vec![event.into(), old.into(), new.into()],
                )? > 0;
            }
            exec(
                txn,
                "DELETE FROM calendar_source_links WHERE event_id = ? AND old_message_id = ?",
                vec![event.into(), old.into()],
            )?;
        }
        Ok(changed)
    })
}
