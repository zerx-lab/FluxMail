//! Message operations of the [`Storage`](fluxmail_engine::Storage) impl.
//!
//! List queries select message and mailbox columns only: raw bodies sit in
//! `message_bodies` and are read by [`body`] alone.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use fluxmail_engine::{DirtyMessage, MessageLocation, MessageRef, NewMessage, StorageError, Uid};
use fluxmail_proto::{AccountId, MailboxId, MessageFlags, MessageId, MessageScope, MessageSummary};
use sea_orm::sea_query::{Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult,
    JoinType, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait, Select, Set,
};

use crate::convert::{NoSuchMailbox, SummaryRow, encode, flags, role_text};
use crate::db::{CHUNK, backend, write};
use crate::entity::{mailbox, message, message_body};

/// The columns of a list row: the message's and its mailbox's account.
fn summary_select() -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::MailboxId,
            Column::Subject,
            Column::Sender,
            Column::Recipients,
            Column::Date,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Size,
            Column::Preview,
        ])
        .column(mailbox::Column::AccountId)
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
}

fn summaries(rows: Vec<SummaryRow>) -> Result<Vec<MessageSummary>, StorageError> {
    rows.into_iter().map(SummaryRow::into_summary).collect()
}

/// The page query: messages of `scope` sorting after `cursor`, a message's
/// `(date, id)`, newest first.
///
/// The cursor is compared as a row value, so the page is an index range scan
/// in order: `messages_by_mailbox_date` for a folder, `messages_by_date` for
/// a role.
pub(crate) fn page_query(
    scope: MessageScope,
    cursor: Option<(i64, i64)>,
    limit: u32,
) -> Select<message::Entity> {
    use message::Column;

    let mut query = match scope {
        MessageScope::Mailbox(mailbox) => {
            summary_select().filter(Column::MailboxId.eq(mailbox.get()))
        }
        MessageScope::Role(role) => {
            summary_select().filter(mailbox::Column::Role.eq(role_text(role)))
        }
    };
    if let Some((date, id)) = cursor {
        query = query.filter(
            Expr::tuple([Column::Date.into_expr(), Column::Id.into_expr()])
                .lt(Expr::tuple([Expr::val(date), Expr::val(id)])),
        );
    }
    query
        .order_by_desc(Column::Date)
        .order_by_desc(Column::Id)
        .limit(u64::from(limit))
}

/// Up to `limit` messages of `scope`, newest first, after `before`. A
/// `before` that does not exist yields none.
pub(crate) fn page(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    before: Option<MessageId>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if limit == 0 {
        return Ok(Vec::new());
    }
    let cursor = match before {
        None => None,
        Some(before) => {
            let found = message::Entity::find_by_id(before.get())
                .select_only()
                .columns([Column::Date, Column::Id])
                .into_tuple::<(i64, i64)>()
                .one(db)
                .map_err(backend)?;
            match found {
                Some(cursor) => Some(cursor),
                None => return Ok(Vec::new()),
            }
        }
    };
    let rows = page_query(scope, cursor, limit)
        .into_model::<SummaryRow>()
        .all(db)
        .map_err(backend)?;
    summaries(rows)
}

/// A stored message as sync compares it with the server.
#[derive(Debug, FromQueryResult)]
struct RefRow {
    id: i64,
    uid: u32,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    dirty: bool,
}

impl From<RefRow> for MessageRef {
    fn from(row: RefRow) -> Self {
        Self {
            id: MessageId::new(row.id),
            uid: row.uid,
            flags: flags(row.seen, row.flagged, row.answered, row.draft),
            dirty: row.dirty,
        }
    }
}

fn ref_select(mailbox: MailboxId) -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::Uid,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Dirty,
        ])
        .filter(Column::MailboxId.eq(mailbox.get()))
}

/// Both sync lookups are ranges of the `(mailbox_id, uid)` key, read in
/// the key's order: the first from its top end, the second from `uids`.
pub(crate) fn newest_refs_query(mailbox: MailboxId, limit: u32) -> Select<message::Entity> {
    ref_select(mailbox)
        .order_by_desc(message::Column::Uid)
        .limit(u64::from(limit))
}

pub(crate) fn refs_in_query(
    mailbox: MailboxId,
    uids: &RangeInclusive<Uid>,
) -> Select<message::Entity> {
    ref_select(mailbox)
        .filter(message::Column::Uid.between(*uids.start(), *uids.end()))
        .order_by_asc(message::Column::Uid)
}

/// The mailbox's `limit` highest-uid messages, uid ascending.
pub(crate) fn newest_refs(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    limit: u32,
) -> Result<Vec<MessageRef>, StorageError> {
    let mut rows = newest_refs_query(mailbox, limit)
        .into_model::<RefRow>()
        .all(db)
        .map_err(backend)?;
    rows.reverse();
    Ok(rows.into_iter().map(MessageRef::from).collect())
}

/// The mailbox's messages with uids in `uids`, uid ascending.
pub(crate) fn refs_in(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    uids: &RangeInclusive<Uid>,
) -> Result<Vec<MessageRef>, StorageError> {
    let rows = refs_in_query(mailbox, uids)
        .into_model::<RefRow>()
        .all(db)
        .map_err(backend)?;
    Ok(rows.into_iter().map(MessageRef::from).collect())
}

/// Inserts the messages a chunk at a time, in one transaction, skipping the
/// uids the mailbox holds. The database answers with the `(id, uid)` of each
/// row it stored, which pairs them with their messages again.
pub(crate) fn insert(
    db: &DatabaseConnection,
    mailbox: MailboxId,
    messages: Vec<NewMessage>,
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if messages.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        let account = mailbox::Entity::find_by_id(mailbox.get())
            .select_only()
            .column(mailbox::Column::AccountId)
            .into_tuple::<i64>()
            .one(txn)
            .map_err(backend)?
            .map(AccountId::new)
            .ok_or_else(|| StorageError::backend(NoSuchMailbox(mailbox)))?;

        let mut inserted = Vec::with_capacity(messages.len());
        let mut remaining = messages.into_iter();
        loop {
            let chunk: Vec<NewMessage> = remaining.by_ref().take(CHUNK).collect();
            if chunk.is_empty() {
                break;
            }
            let rows = chunk
                .iter()
                .map(|message| {
                    Ok(message::ActiveModel {
                        mailbox_id: Set(mailbox.get()),
                        uid: Set(message.uid),
                        subject: Set(message.subject.clone()),
                        sender: Set(message.from.as_ref().map(encode).transpose()?),
                        recipients: Set(encode(&message.to)?),
                        date: Set(message.date),
                        seen: Set(message.flags.seen),
                        flagged: Set(message.flags.flagged),
                        answered: Set(message.flags.answered),
                        draft: Set(message.flags.draft),
                        size: Set(message.size),
                        ..Default::default()
                    })
                })
                .collect::<Result<Vec<_>, StorageError>>()?;
            let statement = message::Entity::insert_many(rows)
                .on_conflict_do_nothing_on([Column::MailboxId, Column::Uid])
                .into_query()
                .returning(Query::returning().columns([Column::Id, Column::Uid]))
                .to_owned();
            let stored = txn
                .query_all(&statement)
                .map_err(backend)?
                .iter()
                .map(|row| {
                    Ok((
                        row.try_get::<i64>("", "id").map_err(backend)?,
                        row.try_get::<Uid>("", "uid").map_err(backend)?,
                    ))
                })
                .collect::<Result<Vec<_>, StorageError>>()?;

            // Which of the chunk's messages the database stored, by uid: a
            // uid it skipped (held already, or given twice) is not returned.
            let mut ids: HashMap<Uid, i64> =
                stored.into_iter().map(|(id, uid)| (uid, id)).collect();
            for message in chunk {
                let Some(id) = ids.remove(&message.uid) else {
                    continue;
                };
                inserted.push(MessageSummary {
                    id: MessageId::new(id),
                    account,
                    mailbox,
                    subject: message.subject,
                    from: message.from,
                    to: message.to,
                    date: message.date,
                    flags: message.flags,
                    size: message.size,
                    preview: None,
                });
            }
        }
        Ok(inserted)
    })
}

/// Sets each message's flags and dirty mark. A message that already has them
/// is not written. Returns the messages that exist as stored, in the order
/// given.
pub(crate) fn set_flags(
    db: &DatabaseConnection,
    changes: &[(MessageId, MessageFlags)],
    dirty: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if changes.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        for (id, flags) in changes {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    seen: Set(flags.seen),
                    flagged: Set(flags.flagged),
                    answered: Set(flags.answered),
                    draft: Set(flags.draft),
                    dirty: Set(dirty),
                    ..Default::default()
                })
                .filter(Column::Id.eq(id.get()))
                .filter(
                    Condition::any()
                        .add(Expr::col(Column::Seen).is_not(flags.seen))
                        .add(Expr::col(Column::Flagged).is_not(flags.flagged))
                        .add(Expr::col(Column::Answered).is_not(flags.answered))
                        .add(Expr::col(Column::Draft).is_not(flags.draft))
                        .add(Expr::col(Column::Dirty).is_not(dirty)),
                )
                .exec(txn)
                .map_err(backend)?;
        }

        let mut found = HashMap::with_capacity(changes.len());
        for chunk in changes.chunks(CHUNK) {
            let rows = summary_select()
                .filter(Column::Id.is_in(chunk.iter().map(|(id, _)| id.get())))
                .into_model::<SummaryRow>()
                .all(txn)
                .map_err(backend)?;
            for summary in summaries(rows)? {
                found.insert(summary.id, summary);
            }
        }
        Ok(changes
            .iter()
            .filter_map(|(id, _)| found.get(id).cloned())
            .collect())
    })
}

/// Clears the dirty mark of each message whose stored flags are those sent.
pub(crate) fn clear_dirty(
    db: &DatabaseConnection,
    sent: &[(MessageId, MessageFlags)],
) -> Result<(), StorageError> {
    use message::Column;

    if sent.is_empty() {
        return Ok(());
    }
    write(db, |txn| {
        for (id, flags) in sent {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    dirty: Set(false),
                    ..Default::default()
                })
                .filter(Column::Id.eq(id.get()))
                .filter(Column::Dirty.eq(true))
                .filter(Column::Seen.eq(flags.seen))
                .filter(Column::Flagged.eq(flags.flagged))
                .filter(Column::Answered.eq(flags.answered))
                .filter(Column::Draft.eq(flags.draft))
                .exec(txn)
                .map_err(backend)?;
        }
        Ok(())
    })
}

pub(crate) fn delete(db: &DatabaseConnection, ids: &[MessageId]) -> Result<(), StorageError> {
    if ids.is_empty() {
        return Ok(());
    }
    write(db, |txn| {
        for chunk in ids.chunks(CHUNK) {
            message::Entity::delete_many()
                .filter(message::Column::Id.is_in(chunk.iter().map(|id| id.get())))
                .exec(txn)
                .map_err(backend)?;
        }
        Ok(())
    })
}

#[derive(Debug, FromQueryResult)]
struct DirtyRow {
    id: i64,
    mailbox_id: i64,
    remote: String,
    uid: u32,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
}

/// The query of the account's messages whose flags have to reach the
/// server.
///
/// `dirty = 1` is written into the SQL rather than bound: only then does
/// SQLite see that `messages_dirty`, a partial index, covers the query.
pub(crate) fn dirty_query(account: AccountId) -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::MailboxId,
            Column::Uid,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
        ])
        .column(mailbox::Column::Remote)
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
        .filter(mailbox::Column::AccountId.eq(account.get()))
        .filter(Column::Dirty.into_expr().eq(Expr::cust("1")))
        .order_by_asc(Column::MailboxId)
        .order_by_asc(Column::Uid)
}

pub(crate) fn dirty(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<DirtyMessage>, StorageError> {
    let rows = dirty_query(account)
        .into_model::<DirtyRow>()
        .all(db)
        .map_err(backend)?;
    Ok(rows
        .into_iter()
        .map(|row| DirtyMessage {
            id: MessageId::new(row.id),
            mailbox: MailboxId::new(row.mailbox_id),
            remote: row.remote,
            uid: row.uid,
            flags: flags(row.seen, row.flagged, row.answered, row.draft),
        })
        .collect())
}

#[derive(Debug, FromQueryResult)]
struct LocationRow {
    account_id: i64,
    mailbox_id: i64,
    remote: String,
    uid: u32,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
}

pub(crate) fn location(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<MessageLocation>, StorageError> {
    use message::Column;

    let row = message::Entity::find_by_id(id.get())
        .select_only()
        .columns([
            Column::MailboxId,
            Column::Uid,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
        ])
        .columns([mailbox::Column::AccountId, mailbox::Column::Remote])
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
        .into_model::<LocationRow>()
        .one(db)
        .map_err(backend)?;
    Ok(row.map(|row| MessageLocation {
        account: AccountId::new(row.account_id),
        mailbox: MailboxId::new(row.mailbox_id),
        remote: row.remote,
        uid: row.uid,
        flags: flags(row.seen, row.flagged, row.answered, row.draft),
    }))
}

pub(crate) fn body(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<Vec<u8>>, StorageError> {
    message_body::Entity::find_by_id(id.get())
        .select_only()
        .column(message_body::Column::Raw)
        .into_tuple::<Vec<u8>>()
        .one(db)
        .map_err(backend)
}

/// Keeps the raw bytes and the preview; `None` when the message is gone.
pub(crate) fn set_body(
    db: &DatabaseConnection,
    id: MessageId,
    raw: Vec<u8>,
    preview: String,
) -> Result<Option<MessageSummary>, StorageError> {
    write(db, |txn| {
        let Some(row) = summary_select()
            .filter(message::Column::Id.eq(id.get()))
            .into_model::<SummaryRow>()
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let mut summary = row.into_summary()?;
        summary.preview = Some(preview.clone());
        message::Entity::update_many()
            .set(message::ActiveModel {
                preview: Set(Some(preview)),
                ..Default::default()
            })
            .filter(message::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        message_body::Entity::insert(message_body::ActiveModel {
            message_id: Set(id.get()),
            raw: Set(raw),
        })
        .on_conflict(
            OnConflict::column(message_body::Column::MessageId)
                .update_column(message_body::Column::Raw)
                .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(Some(summary))
    })
}

#[cfg(test)]
mod tests;
