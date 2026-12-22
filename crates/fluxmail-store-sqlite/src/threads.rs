//! Conversations: which messages belong together, and the lists of them.
//!
//! A message's `thread` is the lowest id among the messages linked to it,
//! directly or through others. `message_links` holds what links messages:
//! their own Message-ID, the ids their In-Reply-To and References headers
//! name, the server's thread id, and, for a message that names no other,
//! its base subject (see [`fluxmail_engine::threading`]), per account.
//!
//! The subject links file a reply that lost its headers: a reply (a subject
//! with a marker) joins the nearest earlier message of its base subject
//! within [`SUBJECT_WINDOW`], also when that one is stored after it. Two
//! plain messages of one title are never joined by it, so a reply stays with
//! the message it joined when a nearer one is stored later.

use std::collections::{BTreeSet, HashMap, HashSet};

use fluxmail_engine::threading::{SUBJECT_WINDOW, SubjectKey};
use fluxmail_engine::{StorageError, ThreadLinks};
use fluxmail_proto::{AccountId, MailboxRole, MessageId, MessageScope, ThreadId, ThreadSummary};
use sea_orm::sea_query::Value;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::convert::{SummaryRow, role_text};
use crate::db::{CHUNK, backend, column, exec, id_values, placeholders, query};
use crate::entity::{message, message_link};
use crate::messages::{gmail_view_sql, summaries_of, summary_select};
use crate::views;

/// Every id the links name, the message's own included, once.
fn named(links: &ThreadLinks) -> Vec<&str> {
    let mut seen = HashSet::new();
    links
        .message_id
        .iter()
        .chain(&links.in_reply_to)
        .chain(&links.references)
        .map(String::as_str)
        .filter(|id| seen.insert(*id))
        .collect()
}

/// What files a message that names no other by its subject.
pub(crate) struct Subject {
    pub(crate) key: SubjectKey,
    /// The message's date.
    pub(crate) date: i64,
}

/// The threads of the account's stored messages that are linked to a
/// message with `links`, other than message `except`: those with its
/// Message-ID, with a Message-ID it names, naming its Message-ID or one of
/// its references, with its server thread, or, by `subject`, those the
/// subject rule files it with.
pub(crate) fn linked(
    db: &impl ConnectionTrait,
    account: i64,
    links: &ThreadLinks,
    subject: Option<&Subject>,
    except: Option<i64>,
) -> Result<BTreeSet<i64>, StorageError> {
    let mut threads = BTreeSet::new();
    for chunk in named(links).chunks(CHUNK) {
        let mut values: Vec<Value> = vec![account.into(), except.into()];
        values.extend(chunk.iter().map(|id| Value::from(*id)));
        let rows = query(
            db,
            &format!(
                "SELECT DISTINCT m.thread AS thread
                 FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                 WHERE l.account_id = ? AND l.message_id IS NOT ? AND l.kind IN ({}, {})
                   AND l.link IN ({})",
                message_link::OWN,
                message_link::REFERENCED,
                placeholders(chunk.len())
            ),
            values,
        )?;
        for row in &rows {
            threads.insert(column::<i64>(row, "thread")?);
        }
    }
    if let Some(server) = &links.server_thread {
        let rows = query(
            db,
            &format!(
                "SELECT DISTINCT m.thread AS thread
                 FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                 WHERE l.account_id = ? AND l.message_id IS NOT ? AND l.kind = {}
                   AND l.link = ?",
                message_link::SERVER_THREAD
            ),
            vec![account.into(), except.into(), server.as_str().into()],
        )?;
        for row in &rows {
            threads.insert(column::<i64>(row, "thread")?);
        }
    }
    if let Some(Subject { key, date }) = subject {
        // A reply joins the nearest message of its subject before it...
        if key.reply {
            let rows = query(
                db,
                &format!(
                    "SELECT m.thread AS thread
                     FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                     WHERE l.account_id = ? AND l.message_id IS NOT ? AND l.kind IN ({}, {})
                       AND l.link = ? AND m.date <= ? AND m.date >= ?
                     ORDER BY m.date DESC, m.id DESC LIMIT 1",
                    message_link::SUBJECT_PLAIN,
                    message_link::SUBJECT_REPLY
                ),
                vec![
                    account.into(),
                    except.into(),
                    key.base.as_str().into(),
                    (*date).into(),
                    date.saturating_sub(SUBJECT_WINDOW).into(),
                ],
            )?;
            for row in &rows {
                threads.insert(column::<i64>(row, "thread")?);
            }
        }
        // ...and the first reply after it, stored before it, joins it, if that
        // one had nothing else to join. The replies after that one are linked
        // to it already. Replies are asked for alone: of the many messages an
        // automatic sender gives one title none is a reply, and then no other
        // row is read.
        let next = query(
            db,
            &format!(
                "SELECT m.thread AS thread, m.date AS date
                 FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                 WHERE l.account_id = ? AND l.message_id IS NOT ? AND l.kind = {}
                   AND l.link = ? AND m.date >= ? AND m.date <= ?
                 ORDER BY m.date, m.id LIMIT 1",
                message_link::SUBJECT_REPLY
            ),
            vec![
                account.into(),
                except.into(),
                key.base.as_str().into(),
                (*date).into(),
                date.saturating_add(SUBJECT_WINDOW).into(),
            ],
        )?;
        for row in &next {
            let replied = column::<i64>(row, "date")?;
            // What the reply could join: any message of the subject before it
            // in its window, or a plain one of the same date.
            let joined = query(
                db,
                &format!(
                    "SELECT m.id AS id
                     FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
                     WHERE l.account_id = ? AND l.message_id IS NOT ? AND l.kind IN ({plain}, {reply})
                       AND l.link = ? AND m.date >= ?
                       AND (m.date < ? OR (m.date = ? AND l.kind = {plain}))
                     LIMIT 1",
                    plain = message_link::SUBJECT_PLAIN,
                    reply = message_link::SUBJECT_REPLY
                ),
                vec![
                    account.into(),
                    except.into(),
                    key.base.as_str().into(),
                    replied.saturating_sub(SUBJECT_WINDOW).into(),
                    replied.into(),
                    replied.into(),
                ],
            )?;
            if joined.is_empty() {
                threads.insert(column::<i64>(row, "thread")?);
            }
        }
    }
    Ok(threads)
}

/// The thread a message with `links` belongs in, by the stored messages.
pub(crate) fn find(
    db: &impl ConnectionTrait,
    account: AccountId,
    links: &ThreadLinks,
) -> Result<Option<ThreadId>, StorageError> {
    Ok(linked(db, account.get(), links, None, None)?
        .into_iter()
        .next()
        .map(ThreadId::new))
}

/// Files the stored message `id` in its conversation: it joins the lowest
/// thread among its own and those it is linked to, and the others merge into
/// that one. The messages that change thread and are not in `batch` are added
/// to `rethreaded`.
pub(crate) fn join(
    db: &impl ConnectionTrait,
    account: i64,
    id: i64,
    links: &ThreadLinks,
    subject: Option<&Subject>,
    batch: &HashSet<i64>,
    rethreaded: &mut BTreeSet<i64>,
) -> Result<(), StorageError> {
    let mut group = linked(db, account, links, subject, Some(id))?;
    if group.is_empty() {
        return Ok(());
    }
    let own = message::Entity::find_by_id(id)
        .one(db)
        .map_err(backend)?
        .map(|row| row.thread);
    group.extend(own);
    let Some(target) = group.pop_first() else {
        return Ok(());
    };
    let moving: Vec<i64> = group.into_iter().collect();
    if moving.is_empty() {
        return Ok(());
    }
    for chunk in moving.chunks(CHUNK) {
        let rows = query(
            db,
            &format!(
                "SELECT id FROM messages WHERE thread IN ({})",
                placeholders(chunk.len())
            ),
            id_values(chunk),
        )?;
        for row in &rows {
            let moved = column::<i64>(row, "id")?;
            if !batch.contains(&moved) {
                rethreaded.insert(moved);
            }
        }
        let mut values = vec![Value::from(target)];
        values.extend(id_values(chunk));
        for table in ["messages", "kept_marks"] {
            exec(
                db,
                &format!(
                    "UPDATE {table} SET thread = ? WHERE thread IN ({})",
                    placeholders(chunk.len())
                ),
                values.clone(),
            )?;
        }
    }
    Ok(())
}

/// How a scope reads in SQL for messages aliased `alias`: what it joins,
/// the condition and its values.
pub(crate) fn scope_sql(
    scope: MessageScope,
    alias: &str,
    tag: Option<&fluxmail_proto::Tag>,
) -> (String, String, Vec<Value>) {
    match scope {
        MessageScope::Mailbox(mailbox) => (
            String::new(),
            format!(
                "{alias}.mailbox_id = ? AND {alias}.snoozed_until IS NULL AND {}",
                views::listed_here_sql(alias)
            ),
            vec![mailbox.get().into()],
        ),
        MessageScope::Role(role) => (
            format!("JOIN mailboxes AS {alias}b ON {alias}b.id = {alias}.mailbox_id"),
            format!(
                "{alias}b.role = ? AND {alias}.snoozed_until IS NULL AND {}",
                views::listed_here_sql(alias)
            ),
            vec![role_text(role).into()],
        ),
        MessageScope::Gmail { all, view } => {
            let folder = format!("{alias}b");
            let all_role = role_text(MailboxRole::All);
            let view_sql = gmail_view_sql(view, alias, &folder);
            let shown = views::not_withheld_sql(alias);
            (
                format!("JOIN mailboxes AS {folder} ON {folder}.id = {alias}.mailbox_id"),
                format!(
                    "{alias}.mailbox_id = ? AND {alias}.snoozed_until IS NULL \
                     AND {folder}.role = '{all_role}' AND {folder}.local = 0 AND {view_sql} \
                     AND {shown}"
                ),
                vec![all.get().into()],
            )
        }
        MessageScope::View(view) => (String::new(), views::view_sql(view, alias, tag), Vec::new()),
    }
}

/// Up to `limit` conversations of `scope`, newest activity first.
///
/// A conversation's newest message within the scope is the message of that
/// thread no other message of it follows (`NOT EXISTS`, answered by the
/// thread index). Walking the date index in order and keeping those yields
/// the conversations in their order, and stops at `limit`. Counts come from
/// a second query over the threads found.
pub(crate) fn threads(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    before: Option<ThreadId>,
    limit: u32,
) -> Result<Vec<ThreadSummary>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let tag = match scope {
        MessageScope::View(view) => views::view_tag(db, view)?,
        _ => None,
    };
    let (join_m, cond_m, values_m) = scope_sql(scope, "m", tag.as_ref());
    let (join_x, cond_x, values_x) = scope_sql(scope, "x", tag.as_ref());

    // The placeholders read in order: the cursor, the scope, the inner
    // scope, the limit.
    let mut values = values_m.clone();
    let mut after = "";
    if let Some(before) = before {
        let mut anchor_values: Vec<Value> = vec![before.get().into()];
        anchor_values.extend(values_m.iter().cloned());
        let anchor = query(
            db,
            &format!(
                "SELECT m.date AS date, m.id AS id FROM messages AS m {join_m}
                 WHERE m.thread = ? AND {cond_m}
                 ORDER BY m.date DESC, m.id DESC LIMIT 1"
            ),
            anchor_values,
        )?;
        let Some(anchor) = anchor.first() else {
            return Ok(Vec::new());
        };
        after = "AND (m.date, m.id) < (?, ?)";
        values.push(column::<i64>(anchor, "date")?.into());
        values.push(column::<i64>(anchor, "id")?.into());
    }
    values.extend(values_x);
    values.push(i64::from(limit).into());
    let statement = format!(
        "SELECT m.thread AS thread, m.id AS latest FROM messages AS m {join_m}
         WHERE {cond_m} {after}
           AND NOT EXISTS (
             SELECT 1 FROM messages AS x {join_x}
             WHERE x.thread = m.thread AND {cond_x} AND (x.date, x.id) > (m.date, m.id))
         ORDER BY m.date DESC, m.id DESC LIMIT ?"
    );
    let rows = query(db, &statement, values)?;
    let mut found: Vec<(i64, i64)> = Vec::with_capacity(rows.len());
    for row in &rows {
        found.push((column::<i64>(row, "thread")?, column::<i64>(row, "latest")?));
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }

    let mut counts: HashMap<i64, (u32, u32, bool)> = HashMap::with_capacity(found.len());
    let thread_ids: Vec<i64> = found.iter().map(|(thread, _)| *thread).collect();
    for chunk in thread_ids.chunks(CHUNK - 1) {
        let mut values = id_values(chunk);
        values.extend(values_m.iter().cloned());
        let rows = query(
            db,
            &format!(
                "SELECT m.thread AS thread, COUNT(*) AS count,
                        SUM(CASE WHEN m.seen = 0 THEN 1 ELSE 0 END) AS unread,
                        MAX(m.flagged) AS flagged
                 FROM messages AS m {join_m}
                 WHERE m.thread IN ({}) AND {cond_m}
                 GROUP BY m.thread",
                placeholders(chunk.len())
            ),
            values,
        )?;
        for row in &rows {
            counts.insert(
                column::<i64>(row, "thread")?,
                (
                    u32::try_from(column::<i64>(row, "count")?).map_err(StorageError::backend)?,
                    u32::try_from(column::<i64>(row, "unread")?).map_err(StorageError::backend)?,
                    column::<i64>(row, "flagged")? != 0,
                ),
            );
        }
    }

    let latest_ids: Vec<i64> = found.iter().map(|(_, latest)| *latest).collect();
    let mut latest = summaries_of(db, &latest_ids)?;
    let mut summaries = Vec::with_capacity(found.len());
    for (thread, latest_id) in found {
        let (Some(latest), Some((count, unread, flagged))) = (
            latest.remove(&MessageId::new(latest_id)),
            counts.get(&thread).copied(),
        ) else {
            continue;
        };
        summaries.push(ThreadSummary {
            id: ThreadId::new(thread),
            latest,
            count,
            unread,
            flagged,
        });
    }
    Ok(summaries)
}

/// Every stored message of the conversation, oldest first.
pub(crate) fn thread(
    db: &impl ConnectionTrait,
    id: ThreadId,
) -> Result<Vec<fluxmail_proto::MessageSummary>, StorageError> {
    let rows = summary_select()
        .filter(message::Column::Thread.eq(id.get()))
        .order_by_asc(message::Column::Date)
        .order_by_asc(message::Column::Id)
        .into_model::<SummaryRow>()
        .all(db)
        .map_err(backend)?;
    rows.into_iter().map(SummaryRow::into_summary).collect()
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{MailboxRecord, NewMessage, Storage as _};
    use fluxmail_proto::{EmailAddress, NewAccount};

    use super::*;
    use crate::SqliteStorage;

    /// For each message, stored one by one, the first of them in its thread.
    fn threads(messages: &[(&str, i64)]) -> Vec<usize> {
        let mut storage = SqliteStorage::open_in_memory().unwrap();
        let account = storage
            .insert_account(&NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse("ada@example.com").unwrap(),
            })
            .unwrap()
            .id;
        let inbox = storage
            .replace_mailboxes(
                account,
                &[MailboxRecord {
                    remote: "INBOX".to_owned(),
                    path: vec!["INBOX".to_owned()],
                    role: MailboxRole::Inbox,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                }],
            )
            .unwrap()
            .stored[0]
            .mailbox
            .id;
        let mut ids = Vec::new();
        for (uid, (subject, day)) in (1..).zip(messages) {
            let new = NewMessage {
                uid,
                subject: (*subject).to_owned(),
                date: day * 24 * 60 * 60,
                ..NewMessage::default()
            };
            ids.push(storage.insert_messages(inbox, vec![new]).unwrap().added[0].id);
        }
        let stored = storage.summaries(&ids).unwrap();
        let thread_of = |id: &MessageId| {
            stored
                .iter()
                .find(|summary| summary.id == *id)
                .unwrap()
                .thread
        };
        ids.iter()
            .map(|id| {
                ids.iter()
                    .position(|first| thread_of(first) == thread_of(id))
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn a_reply_threads_with_a_message_stored_after_it_only_if_it_had_none() {
        const PLAIN: &str = "Build failed";
        const REPLY: &str = "Re: Build failed";
        for (messages, expected) in [
            // No reply at all.
            (&[(PLAIN, 5), (PLAIN, 4), (PLAIN, 6)][..], &[0, 1, 2][..]),
            // The first plain message before the reply takes it.
            (&[(REPLY, 8), (PLAIN, 7), (PLAIN, 6)], &[0, 0, 2]),
            // Of the same date too.
            (&[(REPLY, 8), (PLAIN, 8), (PLAIN, 8)], &[0, 0, 2]),
            (&[(PLAIN, 8), (REPLY, 8), (PLAIN, 8)], &[0, 0, 2]),
            // A later one does not.
            (&[(REPLY, 8), (PLAIN, 9)], &[0, 1]),
            // The replies after the first are its already.
            (&[(REPLY, 8), (REPLY, 9), (PLAIN, 7)], &[0, 0, 0]),
            (&[(REPLY, 8), (PLAIN, 3), (REPLY, 5)], &[0, 0, 0]),
            // Outside the window, and just inside it.
            (&[(REPLY, 31), (PLAIN, 0), (PLAIN, 1)], &[0, 1, 0]),
        ] {
            assert_eq!(threads(messages), expected, "{messages:?}");
        }
    }
}
