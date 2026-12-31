//! The marks this device puts on messages (pinned, set aside, muted, kept
//! out of the inbox) and the decisions about senders.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxmail_engine::{NewMessage, StorageError, Uid};
use fluxmail_proto::{
    AccountId, MailView, MailboxId, MessageId, MessageScope, MessageSummary, ScreenedSender,
    Screening, SenderDecision, SenderGroup, SenderGroupCursor, SenderGrouping, SenderPolicies,
    ThreadId, sender_key,
};
use sea_orm::sea_query::Value;
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::{encode, screening_code};
use crate::db::{CHUNK, column, exec, id_values, placeholders, query, write};
use crate::entity::message_link;
use crate::messages::{same_server_message_sql, summaries_in_order, summaries_of};
use crate::threads::scope_sql;
use crate::views;

pub(crate) mod listed;
#[cfg(test)]
mod tests;

/// `text`, an SQL expression, as [`sender_key`] writes an address.
pub(crate) fn key_sql(text: &str) -> String {
    format!("lower(trim(coalesce({text}, ''), ' ' || char(9, 10, 13)))")
}

/// The condition of the index `messages_withheld`, for queries it answers.
const WITHHELD: &str = "(set_aside = 1 OR screening <> 0)";

// Delegated mailboxes can receive the same mailing under one account.
// A mark can be claimed or cleared only in the mailbox that lost the copy.
// IS also matches NULL for accounts that never open a delegated mailbox.
const CURRENT: &str =
    "opened IS (SELECT opened_mailbox FROM accounts WHERE id = kept_marks.account_id)";

fn ids_of(rows: &[sea_orm::QueryResult]) -> Result<Vec<i64>, StorageError> {
    rows.iter().map(|row| column(row, "id")).collect()
}

/// Sets `name`, one of the mark columns, on the messages. Taken off, a mark
/// is also taken off what is kept of dropped copies of them: it would come
/// back with the copy.
fn set_mark(
    db: &DatabaseConnection,
    name: &str,
    ids: &[MessageId],
    value: i64,
) -> Result<Vec<MessageSummary>, StorageError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
    write(db, |txn| {
        for chunk in ids.chunks(CHUNK - 1) {
            let mut values = vec![Value::from(value)];
            values.extend(id_values(chunk));
            exec(
                txn,
                &format!(
                    "UPDATE messages SET {name} = ? WHERE id IN ({})",
                    placeholders(chunk.len())
                ),
                values,
            )?;
            if value == 0 {
                exec(
                    txn,
                    &format!(
                        "UPDATE kept_marks SET {name} = 0 WHERE {name} <> 0 AND {CURRENT} AND id IN (
                             SELECT k.id FROM messages AS m
                             JOIN message_links AS l ON l.message_id = m.id AND l.kind = {}
                             JOIN kept_marks AS k ON k.account_id = l.account_id
                                 AND k.link = l.link AND k.date = m.date
                             WHERE m.id IN ({}) AND k.sender = {}
                         )",
                        message_link::OWN,
                        placeholders(chunk.len()),
                        key_sql("m.sender_address")
                    ),
                    id_values(chunk),
                )?;
            }
        }
        summaries_in_order(txn, &ids)
    })
}

pub(crate) fn set_pinned(
    db: &DatabaseConnection,
    ids: &[MessageId],
    pinned: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    set_mark(db, "pinned", ids, i64::from(pinned))
}

pub(crate) fn set_aside(
    db: &DatabaseConnection,
    ids: &[MessageId],
    aside: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    set_mark(db, "set_aside", ids, i64::from(aside))
}

pub(crate) fn set_screening(
    db: &DatabaseConnection,
    ids: &[MessageId],
    screening: Screening,
) -> Result<Vec<MessageSummary>, StorageError> {
    set_mark(db, "screening", ids, screening_code(screening))
}

pub(crate) fn set_muted(
    db: &DatabaseConnection,
    threads: &[ThreadId],
    muted: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    let threads: Vec<i64> = threads.iter().map(|thread| thread.get()).collect();
    write(db, |txn| {
        let mut ids = BTreeSet::new();
        for chunk in threads.chunks(CHUNK - 1) {
            let mut values = vec![Value::from(i64::from(muted))];
            values.extend(id_values(chunk));
            let rows = query(
                txn,
                &format!(
                    "UPDATE messages SET muted = ? WHERE thread IN ({}) RETURNING id",
                    placeholders(chunk.len())
                ),
                values,
            )?;
            ids.extend(ids_of(&rows)?);
        }
        if !muted {
            unmute_kept(txn, &threads)?;
        }
        let ids: Vec<i64> = ids.into_iter().collect();
        summaries_in_order(txn, &ids)
    })
}

/// Ends the muting of the dropped messages of the conversations: the first
/// to be stored again would mute the whole of it once more. They are those
/// that were in the conversation when they were dropped, or in one with a
/// dropped message that the conversation holds or names.
fn unmute_kept(db: &impl ConnectionTrait, threads: &[i64]) -> Result<(), StorageError> {
    let threads = encode(&threads)?;
    exec(
        db,
        &format!(
            "UPDATE kept_marks SET muted = 0
             WHERE muted = 1 AND {CURRENT} AND thread IN (
                 SELECT value FROM json_each(?)
                 UNION
                 SELECT k.thread FROM messages AS m
                 JOIN message_links AS l ON l.message_id = m.id AND l.kind IN ({}, {})
                 JOIN kept_marks AS k ON k.account_id = l.account_id AND k.link = l.link
                 JOIN accounts AS a ON a.id = k.account_id AND a.opened_mailbox IS k.opened
                 WHERE m.thread IN (SELECT value FROM json_each(?))
             )",
            message_link::OWN,
            message_link::REFERENCED
        ),
        vec![threads.clone().into(), threads.into()],
    )?;
    Ok(())
}

/// The marks of a message: pinned, set aside, muted, and its screening.
type Marks = [i64; 4];

/// The columns [`strongest`] reads.
const MARKS: &str = "pinned, set_aside, muted, screening";

/// Each mark as the row that has most of it has it.
fn strongest(rows: &[sea_orm::QueryResult]) -> Result<Marks, StorageError> {
    let mut marks = [0; 4];
    for row in rows {
        for (mark, name) in marks
            .iter_mut()
            .zip(["pinned", "set_aside", "muted", "screening"])
        {
            *mark = column::<i64>(row, name)?.max(*mark);
        }
    }
    Ok(marks)
}

/// Adds `marks` to those of a message; whether that changed it.
fn add_marks(db: &impl ConnectionTrait, id: i64, marks: Marks) -> Result<bool, StorageError> {
    if marks == [0; 4] {
        return Ok(false);
    }
    let mut values: Vec<Value> = marks.into_iter().map(Into::into).collect();
    values.push(id.into());
    values.extend(marks.into_iter().map(Value::from));
    let rows = query(
        db,
        "UPDATE messages SET pinned = max(pinned, ?), set_aside = max(set_aside, ?),
             muted = max(muted, ?), screening = max(screening, ?)
         WHERE id = ? AND (pinned < ? OR set_aside < ? OR muted < ? OR screening < ?)
         RETURNING id",
        values,
    )?;
    Ok(!rows.is_empty())
}

/// Adds the marks of message `from`, which is about to be dropped in favour
/// of `to`, to that one. The messages this changes are added to `changed`.
pub(crate) fn hand_over(
    db: &impl ConnectionTrait,
    from: i64,
    to: i64,
    changed: &mut BTreeSet<i64>,
) -> Result<(), StorageError> {
    let rows = query(
        db,
        &format!("SELECT {MARKS} FROM messages WHERE id = ?"),
        vec![from.into()],
    )?;
    if add_marks(db, to, strongest(&rows)?)? {
        changed.insert(to);
        mute_joined(db, &HashSet::from([to]), changed)?;
    }
    Ok(())
}

/// The condition that picks the kept marks of one message, for the values
/// account, Message-ID, date and sender.
const KEPT: &str = "account_id = ? AND link = ? AND date = ? AND sender = ?";

pub(crate) fn reclaim(
    db: &DatabaseConnection,
    mailbox: MailboxId,
    message_ids: &[String],
) -> Result<Vec<MessageSummary>, StorageError> {
    write(db, |txn| {
        let rows = query(
            txn,
            &format!(
                "SELECT m.id AS id, l.account_id AS account, l.link AS link, m.date AS date,
                        {} AS sender
                 FROM mailboxes AS b
                 JOIN message_links AS l ON l.account_id = b.account_id AND l.kind = {}
                 JOIN messages AS m ON m.id = l.message_id
                 WHERE b.id = ? AND m.mailbox_id = b.id AND m.pending = 0
                   AND l.link IN (SELECT value FROM json_each(?))
                 ORDER BY m.id",
                key_sql("m.sender_address"),
                message_link::OWN
            ),
            vec![mailbox.get().into(), encode(&message_ids)?.into()],
        )?;
        let mut changed = BTreeSet::new();
        for row in &rows {
            let id: i64 = column(row, "id")?;
            let kept = query(
                txn,
                &format!("DELETE FROM kept_marks WHERE {KEPT} AND {CURRENT} RETURNING {MARKS}"),
                vec![
                    column::<i64>(row, "account")?.into(),
                    column::<String>(row, "link")?.into(),
                    column::<i64>(row, "date")?.into(),
                    column::<String>(row, "sender")?.into(),
                ],
            )?;
            if add_marks(txn, id, strongest(&kept)?)? {
                changed.insert(id);
                mute_joined(txn, &HashSet::from([id]), &mut changed)?;
            }
        }
        let changed: Vec<i64> = changed.into_iter().collect();
        summaries_in_order(txn, &changed)
    })
}

/// Gives new messages the marks of the same message: of a copy that is
/// stored, and of one that was dropped. The same means one Message-ID, one
/// sender and one date in one account. Those with a uid in `copied` are
/// copies the person made: they are only muted like the message they were
/// made from, and leave what was kept to the message itself. Returns the
/// conversations that messages were dropped from, each with one that is back.
pub(crate) fn inherit(
    db: &impl ConnectionTrait,
    account: i64,
    stored: &[(i64, NewMessage)],
    copied: &HashSet<Uid>,
) -> Result<BTreeMap<i64, i64>, StorageError> {
    let mut back = BTreeMap::new();
    let marked = query(
        db,
        "SELECT 1 AS found WHERE EXISTS (
             SELECT 1 FROM messages
             WHERE pinned = 1 OR set_aside = 1 OR muted = 1 OR screening <> 0
         ) OR EXISTS (SELECT 1 FROM kept_marks)",
        Vec::new(),
    )?;
    if marked.is_empty() {
        return Ok(back);
    }
    let own = message_link::OWN;
    let key = key_sql("m.sender_address");
    for (id, new) in stored {
        let Some(link) = &new.links.message_id else {
            continue;
        };
        let sender = new
            .from
            .as_ref()
            .map(|from| sender_key(&from.address))
            .unwrap_or_default();
        let name = || -> Vec<Value> {
            vec![
                account.into(),
                link.as_str().into(),
                new.date.into(),
                sender.as_str().into(),
            ]
        };
        let mut values = name();
        values.push((*id).into());
        let mut rows = query(
            db,
            &format!(
                "SELECT m.pinned AS pinned, m.set_aside AS set_aside,
                        m.muted AS muted, m.screening AS screening
                 FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                 WHERE l.account_id = ? AND l.link = ? AND l.kind = {own}
                   AND m.date = ? AND {key} = ? AND m.id <> ?"
            ),
            values,
        )?;
        let copy = copied.contains(&new.uid);
        let kept = if copy {
            format!("SELECT {MARKS} FROM kept_marks WHERE {KEPT} AND {CURRENT}")
        } else {
            format!("DELETE FROM kept_marks WHERE {KEPT} AND {CURRENT} RETURNING {MARKS}, thread")
        };
        let kept = query(db, &kept, name())?;
        if !copy {
            for row in &kept {
                back.insert(column(row, "thread")?, *id);
            }
        }
        rows.extend(kept);
        let mut marks = strongest(&rows)?;
        if copy {
            let [_, _, muted, _] = marks;
            marks = [0, 0, muted, 0];
        }
        add_marks(db, *id, marks)?;
    }
    Ok(back)
}

/// Files what is kept of the conversations in `back` (see [`inherit`]) under
/// the one the message that is back is in now, where none of the old one is
/// stored: it is the same conversation under a new name.
pub(crate) fn rename_kept(
    db: &impl ConnectionTrait,
    back: &BTreeMap<i64, i64>,
) -> Result<(), StorageError> {
    for (&thread, &id) in back {
        exec(
            db,
            &format!(
                "UPDATE kept_marks SET thread = (SELECT thread FROM messages WHERE id = ?)
                 WHERE thread = ? AND {CURRENT} AND NOT EXISTS (SELECT 1 FROM messages WHERE thread = ?)"
            ),
            vec![id.into(), thread.into(), thread.into()],
        )?;
    }
    Ok(())
}

/// What [`mute_joined`] runs. It starts from the conversations of the batch
/// and reads each once: asking of every message whether its conversation
/// holds a muted one would read a long one as often as it has messages.
const MUTE_JOINED: &str = "UPDATE messages SET muted = 1
     WHERE muted = 0 AND thread IN (
         SELECT thread FROM messages
         WHERE muted = 1 AND thread IN (
             SELECT thread FROM messages WHERE id IN (SELECT value FROM json_each(?))
         )
     )
     RETURNING id";

/// Mutes the whole of each conversation that `batch` joined or merged and
/// that holds a muted message. The messages changed that are not in `batch`
/// are added to `changed`.
pub(crate) fn mute_joined(
    db: &impl ConnectionTrait,
    batch: &HashSet<i64>,
    changed: &mut BTreeSet<i64>,
) -> Result<(), StorageError> {
    let rows = query(db, MUTE_JOINED, vec![encode(batch)?.into()])?;
    changed.extend(ids_of(&rows)?.into_iter().filter(|id| !batch.contains(id)));
    Ok(())
}

pub(crate) fn rescreen(
    db: &DatabaseConnection,
    from: Screening,
    to: Screening,
    senders: Option<&[String]>,
) -> Result<Vec<MessageSummary>, StorageError> {
    let mut values: Vec<Value> = vec![screening_code(to).into(), screening_code(from).into()];
    let (mut of_message, mut of_kept) = (String::new(), "");
    if let Some(senders) = senders {
        values.push(encode(&senders)?.into());
        of_message = format!(
            " AND {} IN (SELECT value FROM json_each(?))",
            key_sql("sender_address")
        );
        of_kept = " AND sender IN (SELECT value FROM json_each(?))";
    }
    write(db, |txn| {
        exec(
            txn,
            &format!("UPDATE kept_marks SET screening = ? WHERE screening = ?{of_kept}"),
            values.clone(),
        )?;
        // Unlike a single-message edit, a sender decision applies on
        // this entire device, including the mailboxes currently closed.
        exec(
            txn,
            &format!("UPDATE parked_messages SET screening = ? WHERE screening = ?{of_kept}"),
            values.clone(),
        )?;
        let rows = query(
            txn,
            &format!(
                "UPDATE messages SET screening = ?
                 WHERE {WITHHELD} AND screening = ?{of_message} RETURNING id"
            ),
            values.clone(),
        )?;
        let mut ids = ids_of(&rows)?;
        ids.sort_unstable();
        summaries_in_order(txn, &ids)
    })
}

pub(crate) fn held_messages(db: &impl ConnectionTrait) -> Result<Vec<MessageId>, StorageError> {
    let rows = query(
        db,
        "SELECT m.id AS id FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
         WHERE (m.set_aside = 1 OR m.screening <> 0) AND m.screening = 1 AND b.role = 'inbox'
         ORDER BY m.id",
        Vec::new(),
    )?;
    Ok(ids_of(&rows)?.into_iter().map(MessageId::new).collect())
}

pub(crate) fn blocked_messages(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<MessageId>, StorageError> {
    let rows = query(
        db,
        &format!(
            "SELECT m.id AS id FROM mailboxes AS b JOIN messages AS m ON m.mailbox_id = b.id
             WHERE b.account_id = ? AND b.role = 'inbox'
               AND (m.set_aside = 1 OR m.screening <> 0) AND m.screening = {}
             ORDER BY m.id",
            screening_code(Screening::Blocked)
        ),
        vec![account.get().into()],
    )?;
    Ok(ids_of(&rows)?.into_iter().map(MessageId::new).collect())
}

fn count(row: &sea_orm::QueryResult, name: &str) -> Result<u32, StorageError> {
    u32::try_from(column::<i64>(row, name)?).map_err(StorageError::backend)
}

pub(crate) fn withheld_counts(
    db: &impl ConnectionTrait,
) -> Result<Vec<(MailboxId, u32, u32)>, StorageError> {
    query(
        db,
        &format!(
            "SELECT m.mailbox_id AS id, count(*) AS total, sum(m.seen = 0) AS unread
             FROM messages AS m
             WHERE (m.set_aside = 1 OR m.screening <> 0) AND NOT {}
             GROUP BY m.mailbox_id ORDER BY m.mailbox_id",
            views::listed_here_sql("m")
        ),
        Vec::new(),
    )?
    .iter()
    .map(|row| {
        Ok((
            MailboxId::new(column(row, "id")?),
            count(row, "total")?,
            count(row, "unread")?,
        ))
    })
    .collect()
}

pub(crate) fn policies(db: &impl ConnectionTrait) -> Result<SenderPolicies, StorageError> {
    let mut policies = SenderPolicies {
        screening: !query(db, "SELECT id FROM sender_screening", Vec::new())?.is_empty(),
        ..SenderPolicies::default()
    };
    for row in &query(
        db,
        "SELECT address, blocked FROM sender_policies ORDER BY address",
        Vec::new(),
    )? {
        let list = if column::<i64>(row, "blocked")? != 0 {
            &mut policies.blocked
        } else {
            &mut policies.accepted
        };
        list.push(column(row, "address")?);
    }
    Ok(policies)
}

pub(crate) fn set_sender_screening(
    db: &impl ConnectionTrait,
    since: Option<i64>,
) -> Result<(), StorageError> {
    match since {
        Some(since) => exec(
            db,
            "INSERT INTO sender_screening (id, since, last_message)
             SELECT 1, ?, coalesce(max(id), 0) FROM messages WHERE true
             ON CONFLICT (id) DO NOTHING",
            vec![since.into()],
        )?,
        None => exec(db, "DELETE FROM sender_screening", Vec::new())?,
    };
    Ok(())
}

pub(crate) fn decide(
    db: &DatabaseConnection,
    senders: &[String],
    decision: Option<SenderDecision>,
) -> Result<(), StorageError> {
    write(db, |txn| {
        for sender in senders {
            match decision {
                Some(decision) => exec(
                    txn,
                    "INSERT INTO sender_policies (address, blocked) VALUES (?, ?)
                     ON CONFLICT (address) DO UPDATE SET blocked = excluded.blocked",
                    vec![
                        sender.as_str().into(),
                        i64::from(decision == SenderDecision::Block).into(),
                    ],
                )?,
                None => exec(
                    txn,
                    "DELETE FROM sender_policies WHERE address = ?",
                    vec![sender.as_str().into()],
                )?,
            };
        }
        Ok(())
    })
}

pub(crate) fn known_senders(
    db: &impl ConnectionTrait,
    senders: &[String],
    arriving: &[MessageId],
) -> Result<Vec<String>, StorageError> {
    let senders = encode(&senders)?;
    let arriving = encode(&arriving.iter().map(|id| id.get()).collect::<Vec<_>>())?;
    let same = same_server_message_sql("a", "m");
    let person = key_sql("json_extract(person.value, '$.address')");
    // The index `messages_by_sender_date` answers the first part.
    let sql = format!(
        "SELECT asked.value AS address FROM json_each(?) AS asked
         WHERE EXISTS (
             SELECT 1 FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
             LEFT JOIN sender_screening AS s ON s.id = 1
             WHERE m.sender_address = asked.value AND m.draft = 0
               AND m.screening = 0 AND b.role NOT IN ('junk', 'trash')
               AND (b.role = 'inbox' OR m.id <= s.last_message OR m.date < s.since)
               AND NOT EXISTS (
                   SELECT 1 FROM json_each(?) AS new
                   JOIN messages AS a ON a.id = new.value
                   JOIN mailboxes AS ab ON ab.id = a.mailbox_id
                   WHERE a.id = m.id OR ab.account_id = b.account_id AND {same}
               )
         )
         UNION
         SELECT {person} AS address
         FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
         JOIN json_each(json_array(json(m.recipients), json(m.cc))) AS list
         JOIN json_each(list.value) AS person
         WHERE b.role = 'sent' AND m.draft = 0
           AND {person} IN (SELECT value FROM json_each(?))"
    );
    query(
        db,
        &sql,
        vec![senders.clone().into(), arriving.into(), senders.into()],
    )?
    .iter()
    .map(|row| column(row, "address"))
    .collect()
}

/// The groups of the messages of `scope`, keyed by the SQL expression
/// `key`, which reads the message aliased `m`: the newest first, after
/// `before`. Each has the name its newest message gives, empty without one.
fn groups(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    key: &str,
    before: Option<SenderGroupCursor>,
    limit: Option<u32>,
) -> Result<Vec<SenderGroup>, StorageError> {
    let tag = match scope {
        MessageScope::View(view) => views::view_tag(db, view)?,
        _ => None,
    };
    let (join, condition, mut values) = scope_sql(scope, "m", tag.as_ref());
    let mut after = "";
    if let Some(before) = before {
        after = "AND (date, id) < (?, ?)";
        values.push(before.date.into());
        values.push(before.message.get().into());
    }
    values.push(limit.map_or(-1, i64::from).into());
    let rows = query(
        db,
        &format!(
            "WITH listed AS (
                 SELECT m.id AS id, m.date AS date, m.seen AS seen, {key} AS key
                 FROM messages AS m {join} WHERE {condition}
             ), ranked AS (
                 SELECT id, date, key,
                     row_number() OVER (PARTITION BY key ORDER BY date DESC, id DESC) AS place,
                     count(*) OVER (PARTITION BY key) AS total,
                     sum(seen = 0) OVER (PARTITION BY key) AS unread,
                     max(id) OVER (PARTITION BY key) AS highest
                 FROM listed
             )
             SELECT id, key, total, unread, highest FROM ranked
             WHERE place = 1 {after}
             ORDER BY date DESC, id DESC LIMIT ?"
        ),
        values,
    )?;
    let mut latest = summaries_of(db, &ids_of(&rows)?)?;
    let mut found = Vec::with_capacity(rows.len());
    for row in &rows {
        if let Some(latest) = latest.remove(&MessageId::new(column(row, "id")?)) {
            found.push(SenderGroup {
                key: column(row, "key")?,
                name: sender_name(&latest),
                total: count(row, "total")?,
                unread: count(row, "unread")?,
                highest: MessageId::new(column(row, "highest")?),
                latest,
            });
        }
    }
    Ok(found)
}

/// The name the message gives its sender; empty without one.
fn sender_name(message: &MessageSummary) -> String {
    message
        .from
        .as_ref()
        .and_then(|from| from.name.as_deref())
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn screened_senders(
    db: &impl ConnectionTrait,
) -> Result<Vec<ScreenedSender>, StorageError> {
    let scope = MessageScope::View(MailView::Screened);
    let found = groups(db, scope, &key_sql("m.sender_address"), None, None)?;
    Ok(found
        .into_iter()
        .map(|group| ScreenedSender {
            address: group.key,
            name: group.name,
            count: group.total,
            latest: group.latest,
        })
        .collect())
}

pub(crate) fn sender_groups(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    by: SenderGrouping,
    before: Option<SenderGroupCursor>,
    limit: u32,
) -> Result<Vec<SenderGroup>, StorageError> {
    let address = key_sql("m.sender_address");
    let key = match by {
        SenderGrouping::Sender => address,
        // Trimming every character but `@` off the end leaves what precedes
        // the domain.
        SenderGrouping::Domain => format!(
            "coalesce(nullif(substr({address}, \
             length(rtrim({address}, replace({address}, '@', ''))) + 1), ''), {address})"
        ),
    };
    let mut found = groups(db, scope, &key, before, Some(limit))?;
    for group in &mut found {
        if by == SenderGrouping::Domain || group.name.is_empty() {
            group.name.clone_from(&group.key);
        }
    }
    Ok(found)
}
