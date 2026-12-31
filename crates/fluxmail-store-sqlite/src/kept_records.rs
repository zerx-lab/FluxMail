//! What only this device knows of messages that sync dropped before their
//! new copy was stored: the task, the expense and the unsubscribe request.
//! They are kept as `kept_marks` keeps marks, by account, opened mailbox,
//! Message-ID, sender and date, until a message of that name is stored.
//! Deletions by the person never come here.

use std::collections::{BTreeSet, HashSet};

use fluxmail_engine::{NewMessage, StorageError, Uid};
use fluxmail_proto::{MessageId, sender_key};
use sea_orm::{ConnectionTrait, QueryResult};

use crate::convert::{decode, encode};
use crate::db::{column, exec, query};
use crate::entity::message_link::OWN;
use crate::marks::key_sql;
use crate::organizer;

/// How many rows no message has claimed are kept: the newest.
pub(crate) const KEPT: i64 = 10_000;

/// The roles of folders that hold what was set aside, as SQL.
const HIDDEN: &str = "'trash', 'junk', 'drafts'";

/// Which message a kept row is of.
struct Name {
    account: i64,
    link: String,
    sender: String,
    date: i64,
}

/// A message something was just kept of.
pub(crate) struct Dropped {
    id: i64,
    name: Name,
    remote_id: Option<String>,
    email_id: Option<String>,
    draft: bool,
}

/// Keeps what only this device knows of the messages, which sync is about to
/// drop, and returns those it kept something of.
pub(crate) fn keep(
    db: &impl ConnectionTrait,
    ids: &[MessageId],
) -> Result<Vec<Dropped>, StorageError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
    let rows = query(
        db,
        &format!(
            "SELECT m.id AS id, a.id AS account_id, a.opened_mailbox, l.link, {} AS sender, m.date,
                    r.record, u.requested_at, m.remote_id, m.email_id, m.draft
             FROM messages AS m
             JOIN mailboxes AS b ON b.id = m.mailbox_id
             JOIN accounts AS a ON a.id = b.account_id
             JOIN message_links AS l ON l.message_id = m.id AND l.kind = {OWN}
             LEFT JOIN message_records AS r ON r.message_id = m.id
             LEFT JOIN unsubscribe_requests AS u ON u.message_id = m.id
             WHERE m.id IN (SELECT value FROM json_each(?))
               AND (r.message_id IS NOT NULL OR u.message_id IS NOT NULL)
             ORDER BY m.id",
            key_sql("m.sender_address")
        ),
        vec![encode(&ids)?.into()],
    )?;
    let mut kept = Vec::with_capacity(rows.len());
    for row in &rows {
        let dropped = dropped(row)?;
        exec(
            db,
            "INSERT INTO kept_records
                 (account_id, opened, link, sender, date, record, unsubscribe_requested_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            vec![
                dropped.name.account.into(),
                column::<Option<String>>(row, "opened_mailbox")?.into(),
                dropped.name.link.as_str().into(),
                dropped.name.sender.as_str().into(),
                dropped.name.date.into(),
                column::<Option<String>>(row, "record")?.into(),
                column::<Option<i64>>(row, "requested_at")?.into(),
            ],
        )?;
        kept.push(dropped);
    }
    if !kept.is_empty() {
        exec(
            db,
            "DELETE FROM kept_records WHERE id <= (SELECT max(id) FROM kept_records) - ?",
            vec![KEPT.into()],
        )?;
    }
    Ok(kept)
}

fn dropped(row: &QueryResult) -> Result<Dropped, StorageError> {
    Ok(Dropped {
        id: column(row, "id")?,
        name: Name {
            account: column(row, "account_id")?,
            link: column(row, "link")?,
            sender: column(row, "sender")?,
            date: column(row, "date")?,
        },
        remote_id: column(row, "remote_id")?,
        email_id: column(row, "email_id")?,
        draft: column::<i64>(row, "draft")? != 0,
    })
}

/// Gives message `id` what is kept under its name. A record it has already
/// stays the current one; of several kept, the latest comes first. `None`
/// when nothing was kept, else whether a task reminder came with it.
fn claim(
    db: &impl ConnectionTrait,
    name: &Name,
    id: MessageId,
) -> Result<Option<bool>, StorageError> {
    let rows = query(
        db,
        "DELETE FROM kept_records
         WHERE account_id = ? AND link = ? AND date = ? AND sender = ?
           AND opened IS (SELECT opened_mailbox FROM accounts WHERE id = kept_records.account_id)
         RETURNING id, record, unsubscribe_requested_at",
        vec![
            name.account.into(),
            name.link.as_str().into(),
            name.date.into(),
            name.sender.as_str().into(),
        ],
    )?;
    if rows.is_empty() {
        return Ok(None);
    }
    // RETURNING has no order.
    let mut kept = Vec::with_capacity(rows.len());
    for row in &rows {
        kept.push((
            column::<i64>(row, "id")?,
            column::<Option<String>>(row, "record")?,
            column::<Option<i64>>(row, "unsubscribe_requested_at")?,
        ));
    }
    kept.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
    let mut alarm = false;
    for (_, record, requested_at) in kept {
        if let Some(record) = record {
            let record: fluxmail_proto::MessageRecord = decode(&record)?;
            alarm |= record
                .task
                .as_ref()
                .is_some_and(|task| task.next_alarm().is_some());
            organizer::merge_record(db, id, record)?;
        }
        if let Some(at) = requested_at {
            organizer::record_unsubscribe(db, id, at)?;
        }
    }
    Ok(Some(alarm))
}

/// Gives what was just kept to a copy of the message that is stored already,
/// adding that one to `changed`. A copy the server numbers otherwise may be
/// another message with the same headers: it is left to take the record only
/// when it arrives. So is, when the server identifies neither, one that was
/// stored before the dropped message or is in trash, junk or drafts: that is
/// likelier an older duplicate. Returns whether a task reminder came back.
pub(crate) fn claim_stored(
    db: &impl ConnectionTrait,
    kept: &[Dropped],
    changed: &mut BTreeSet<i64>,
) -> Result<bool, StorageError> {
    let find = format!(
        "SELECT m.id AS id FROM message_links AS l
         JOIN messages AS m ON m.id = l.message_id
         JOIN mailboxes AS b ON b.id = m.mailbox_id
         WHERE l.account_id = ?1 AND l.link = ?2 AND l.kind = {OWN}
           AND m.date = ?3 AND {} = ?4 AND m.pending = 0 AND b.local = 0 AND m.draft = ?5
           AND m.remote_id IS ?6 AND (?6 IS NOT NULL OR m.email_id IS ?7)
           AND (coalesce(?6, ?7) IS NOT NULL OR m.id > ?8 AND b.role NOT IN ({HIDDEN}))
         ORDER BY b.role IN ({HIDDEN}), b.role = 'all', m.id
         LIMIT 1",
        key_sql("m.sender_address")
    );
    let mut alarm = false;
    for dropped in kept {
        let name = &dropped.name;
        let rows = query(
            db,
            &find,
            vec![
                name.account.into(),
                name.link.as_str().into(),
                name.date.into(),
                name.sender.as_str().into(),
                dropped.draft.into(),
                dropped.remote_id.clone().into(),
                dropped.email_id.clone().into(),
                dropped.id.into(),
            ],
        )?;
        let Some(row) = rows.first() else {
            continue;
        };
        let id: i64 = column(row, "id")?;
        if let Some(came) = claim(db, name, MessageId::new(id))? {
            changed.insert(id);
            alarm |= came;
        }
    }
    Ok(alarm)
}

/// Gives message `id`, which just left mailbox `from`, what is kept under its
/// name when that brought it out of trash, junk or drafts into another folder
/// of the server: `claim_stored` passes over copies there, and a move inserts
/// nothing. Adds it to `changed`; returns whether a task reminder came back.
pub(crate) fn claim_restored(
    db: &impl ConnectionTrait,
    from: i64,
    id: i64,
    changed: &mut BTreeSet<i64>,
) -> Result<bool, StorageError> {
    let rows = query(
        db,
        &format!(
            "SELECT t.account_id AS account_id, l.link, {} AS sender, m.date
             FROM messages AS m
             JOIN mailboxes AS t ON t.id = m.mailbox_id
             JOIN mailboxes AS f ON f.id = ?2
             JOIN message_links AS l ON l.message_id = m.id AND l.kind = {OWN}
             WHERE m.id = ?1 AND f.role IN ({HIDDEN})
               AND t.local = 0 AND t.role NOT IN ({HIDDEN})
               AND EXISTS (SELECT 1 FROM kept_records WHERE account_id = t.account_id)",
            key_sql("m.sender_address")
        ),
        vec![id.into(), from.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let name = Name {
        account: column(row, "account_id")?,
        link: column(row, "link")?,
        sender: column(row, "sender")?,
        date: column(row, "date")?,
    };
    let Some(alarm) = claim(db, &name, MessageId::new(id))? else {
        return Ok(false);
    };
    changed.insert(id);
    Ok(alarm)
}

/// Gives new messages what was kept of the same message. Copies the person
/// made (the uids in `copied`) leave it to the message itself. Returns
/// whether a task reminder came back.
pub(crate) fn claim_new(
    db: &impl ConnectionTrait,
    account: i64,
    stored: &[(i64, NewMessage)],
    copied: &HashSet<Uid>,
) -> Result<bool, StorageError> {
    let held = query(
        db,
        "SELECT 1 AS found FROM kept_records WHERE account_id = ? LIMIT 1",
        vec![account.into()],
    )?;
    if held.is_empty() {
        return Ok(false);
    }
    let mut alarm = false;
    for (id, new) in stored {
        let Some(link) = &new.links.message_id else {
            continue;
        };
        if copied.contains(&new.uid) {
            continue;
        }
        let name = Name {
            account,
            link: link.clone(),
            sender: new
                .from
                .as_ref()
                .map(|from| sender_key(&from.address))
                .unwrap_or_default(),
            date: new.date,
        };
        alarm |= claim(db, &name, MessageId::new(*id))? == Some(true);
    }
    Ok(alarm)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{MailboxRecord, NewMessage, Storage, ThreadLinks};
    use fluxmail_proto::{EmailAddress, MailTask, MailboxRole, MessageRecord, NewAccount};

    use super::KEPT;
    use crate::SqliteStorage;
    use crate::db::{column, exec, query};

    #[test]
    fn unclaimed_records_are_bounded_to_the_newest() {
        let mut db = SqliteStorage::open_in_memory().unwrap();
        let account = db
            .insert_account(&NewAccount {
                address: EmailAddress::parse("user@example.org").unwrap(),
                display_name: String::new(),
            })
            .unwrap()
            .id;
        let inbox = db
            .insert_mailbox(
                account,
                &MailboxRecord {
                    remote: "INBOX".to_owned(),
                    path: vec!["INBOX".to_owned()],
                    role: MailboxRole::Inbox,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id;
        let id = db
            .insert_messages(
                inbox,
                vec![NewMessage {
                    uid: 1,
                    links: ThreadLinks {
                        message_id: Some("newest@x".to_owned()),
                        ..ThreadLinks::default()
                    },
                    ..NewMessage::default()
                }],
            )
            .unwrap()
            .added[0]
            .id;
        db.set_message_record(
            id,
            &MessageRecord {
                task: Some(MailTask::default()),
                ..MessageRecord::default()
            },
        )
        .unwrap();
        db.worker
            .run(move |connection| {
                exec(
                    connection,
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?)
                     INSERT INTO kept_records (account_id, link, sender, date)
                     SELECT ?, 'old-' || i, '', 0 FROM n",
                    vec![KEPT.into(), account.get().into()],
                )
            })
            .unwrap();
        db.reset_mailbox(inbox, 2).unwrap();
        let (rows, oldest): (i64, String) = db
            .worker
            .run(|connection| {
                let rows = query(
                    connection,
                    "SELECT count(*) AS n, (SELECT link FROM kept_records ORDER BY id LIMIT 1) AS oldest
                     FROM kept_records",
                    Vec::new(),
                )?;
                let row = &rows[0];
                Ok((column(row, "n")?, column(row, "oldest")?))
            })
            .unwrap();
        assert_eq!((rows, oldest.as_str()), (KEPT, "old-2"));
    }
}
