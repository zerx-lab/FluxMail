//! Bodies and parts: the raw message, its text, its structure and the parts
//! cached from it.

use fluxmail_engine::{BodyState, MessageText, StorageError};
use fluxmail_proto::{MailboxId, MessageId, MessageSummary, PartId};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QuerySelect, Set,
};

use crate::attachment_index::refresh_context;
use crate::db::{CHUNK, backend, column, exec, id_values, placeholders, query, write};
use crate::entity::{message, message_body, message_part, message_structure};
use crate::messages::{cursor_of, summaries_of};

pub(crate) fn body(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<Vec<u8>>, StorageError> {
    Ok(message_body::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(|row| row.raw))
}

/// The message as stored, when it exists.
fn summary(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<MessageSummary>, StorageError> {
    Ok(summaries_of(db, &[id.get()])?.remove(&id))
}

pub(crate) fn set_body(
    db: &DatabaseConnection,
    id: MessageId,
    raw: Vec<u8>,
    preview: String,
) -> Result<Option<MessageSummary>, StorageError> {
    write(db, |txn| {
        let updated = message::Entity::update_many()
            .set(message::ActiveModel {
                preview: Set(Some(preview)),
                ..Default::default()
            })
            .filter(message::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        if updated.rows_affected == 0 {
            return Ok(None);
        }
        let notice = fluxmail_engine::NewMerge::report(&raw);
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
        let message = summary(txn, id)?;
        if let (Some(report), Some(message)) = (notice, &message) {
            crate::merge::notice(txn, message.account, &report)?;
        }
        Ok(message)
    })
}

/// What search holds of the message's body: its text and the names and
/// media types of its files, each `NULL` before the body was read.
struct Indexed {
    body: Option<String>,
    attachments: Option<String>,
    media_types: Option<String>,
}

fn indexed_text(db: &impl ConnectionTrait, id: MessageId) -> Result<Option<Indexed>, StorageError> {
    let rows = query(
        db,
        "SELECT body, attachments, media_types FROM message_search WHERE rowid = ?",
        vec![id.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(Indexed {
        body: column(row, "body")?,
        attachments: column(row, "attachments")?,
        media_types: column(row, "media_types")?,
    }))
}

/// How the names of `text` sit in the index: one per line.
fn lines(values: &[String]) -> String {
    values.join("\n")
}

pub(crate) fn set_text(
    db: &DatabaseConnection,
    id: MessageId,
    text: &MessageText,
) -> Result<Option<MessageSummary>, StorageError> {
    write(db, |txn| set_text_within(txn, id, text))
}

/// [`set_text`] as part of the caller's transaction.
pub(crate) fn set_text_within(
    txn: &DatabaseTransaction,
    id: MessageId,
    text: &MessageText,
) -> Result<Option<MessageSummary>, StorageError> {
    let Some(current) = summary(txn, id)? else {
        return Ok(None);
    };
    let (attachments, media_types) = (lines(&text.attachment_names), lines(&text.attachment_types));
    let held = indexed_text(txn, id)?;
    let unchanged = current.preview.as_deref() == Some(text.preview.as_str())
        && current.has_attachments == Some(text.has_attachments)
        && held.is_some_and(|held| {
            held.body.as_deref() == Some(text.text.as_str())
                && held.attachments.as_deref() == Some(attachments.as_str())
                && held.media_types.as_deref() == Some(media_types.as_str())
        });
    if unchanged {
        return Ok(Some(current));
    }
    message::Entity::update_many()
        .set(message::ActiveModel {
            preview: Set(Some(text.preview.clone())),
            has_attachments: Set(Some(text.has_attachments)),
            body_indexed: Set(true),
            ..Default::default()
        })
        .filter(message::Column::Id.eq(id.get()))
        .exec(txn)
        .map_err(backend)?;
    exec(
        txn,
        "UPDATE message_search SET body = ?, attachments = ?, media_types = ?
         WHERE rowid = ?",
        vec![
            text.text.as_str().into(),
            attachments.into(),
            media_types.into(),
            id.get().into(),
        ],
    )?;
    summary(txn, id)
}

pub(crate) fn set_subject(
    db: &DatabaseConnection,
    id: MessageId,
    subject: &str,
) -> Result<Option<MessageSummary>, StorageError> {
    write(db, |txn| {
        let Some(current) = summary(txn, id)? else {
            return Ok(None);
        };
        if current.subject == subject {
            return Ok(None);
        }
        message::Entity::update_many()
            .set(message::ActiveModel {
                subject: Set(subject.to_owned()),
                ..Default::default()
            })
            .filter(message::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        exec(
            txn,
            "UPDATE message_search SET subject = ? WHERE rowid = ?",
            vec![subject.into(), id.get().into()],
        )?;
        let renamed = summary(txn, id)?;
        if let Some(renamed) = &renamed {
            refresh_context(txn, renamed)?;
        }
        Ok(renamed)
    })
}

pub(crate) fn state(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<BodyState>, StorageError> {
    let rows = query(
        db,
        "SELECT EXISTS (SELECT 1 FROM message_bodies WHERE message_id = m.id) AS raw,
                (SELECT body IS NOT NULL FROM message_search WHERE rowid = m.id) AS text
         FROM messages AS m WHERE m.id = ?",
        vec![id.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(if column::<i64>(row, "raw")? != 0 {
        BodyState::Complete
    } else if column::<Option<i64>>(row, "text")?.is_some_and(|text| text != 0) {
        BodyState::Partial
    } else {
        BodyState::Missing
    }))
}

pub(crate) fn unindexed(
    db: &impl ConnectionTrait,
    limit: u32,
) -> Result<Vec<MessageId>, StorageError> {
    let rows = query(
        db,
        "SELECT b.message_id AS id FROM message_bodies AS b
         JOIN message_search AS s ON s.rowid = b.message_id
         WHERE s.body IS NULL OR s.attachments IS NULL
         ORDER BY b.message_id LIMIT ?",
        vec![i64::from(limit).into()],
    )?;
    rows.iter()
        .map(|row| column::<i64>(row, "id").map(MessageId::new))
        .collect()
}

/// A single metadata query for a trip's worth of selected mail. Access only
/// the primary key of message_bodies, even for very large attachments.
pub(crate) fn originals(
    db: &impl ConnectionTrait,
    scope: fluxmail_proto::OriginalScope,
) -> Result<Vec<fluxmail_proto::MailOriginal>, StorageError> {
    use fluxmail_proto::{AccountId, MailOriginal, ORIGINALS_PER_FOLDER, OriginalScope};
    let (filter, limit, mut args) = match scope {
        OriginalScope::Selection(ids) => {
            let selected: Vec<i64> = ids.into_iter().map(|id| id.get()).collect();
            (
                "m.id IN (SELECT value FROM json_each(?))",
                "",
                vec![crate::convert::encode(&selected)?.into()],
            )
        }
        OriginalScope::Folder(mailbox) => (
            "m.mailbox_id = ? AND m.pending = 0 AND body.message_id IS NULL",
            " LIMIT ?",
            vec![mailbox.get().into()],
        ),
        OriginalScope::FolderUpTo { mailbox, max_bytes } => (
            "m.mailbox_id = ? AND m.pending = 0 AND body.message_id IS NULL AND m.size BETWEEN 1 AND ?",
            " LIMIT ?",
            vec![mailbox.get().into(), i64::from(max_bytes).into()],
        ),
    };
    let sql = format!(
        "SELECT m.id, m.mailbox_id, a.account_id, a.generation, m.size,
                body.message_id IS NOT NULL AS stored
           FROM messages m JOIN attachment_index a ON a.message_id = m.id
           LEFT JOIN message_bodies body ON body.message_id = m.id
          WHERE {filter} ORDER BY m.date DESC, m.id DESC{limit}"
    );
    if !limit.is_empty() {
        args.push(i64::from(ORIGINALS_PER_FOLDER).into());
    }
    query(db, &sql, args)?
        .iter()
        .map(|row| {
            Ok(MailOriginal {
                message: MessageId::new(column(row, "id")?),
                account: AccountId::new(column(row, "account_id")?),
                mailbox: MailboxId::new(column(row, "mailbox_id")?),
                generation: u64::try_from(column::<i64>(row, "generation")?)
                    .map_err(StorageError::backend)?,
                size: u32::try_from(column::<i64>(row, "size")?).map_err(StorageError::backend)?,
                local: column::<i64>(row, "stored")? != 0,
            })
        })
        .collect()
}

pub(crate) fn unpreviewed(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    before: Option<MessageId>,
    below: u32,
    limit: u32,
) -> Result<Vec<MessageId>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT m.id AS id FROM messages AS m
         WHERE m.mailbox_id = ? AND m.pending = 0 AND m.preview IS NULL AND m.size < ?
           AND NOT EXISTS (SELECT 1 FROM message_bodies AS b WHERE b.message_id = m.id)",
    );
    let mut values = vec![mailbox.get().into(), i64::from(below).into()];
    if let Some(before) = before {
        let Some((date, id)) = cursor_of(db, before)? else {
            return Ok(Vec::new());
        };
        sql.push_str(" AND (m.date, m.id) < (?, ?)");
        values.push(date.into());
        values.push(id.into());
    }
    sql.push_str(" ORDER BY m.date DESC, m.id DESC LIMIT ?");
    values.push(i64::from(limit).into());
    query(db, &sql, values)?
        .iter()
        .map(|row| column::<i64>(row, "id").map(MessageId::new))
        .collect()
}

pub(crate) fn structure(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<Vec<u8>>, StorageError> {
    Ok(message_structure::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(|row| row.structure))
}

pub(crate) fn set_structure(
    db: &DatabaseConnection,
    id: MessageId,
    structure: Vec<u8>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let exists = message::Entity::find_by_id(id.get())
            .select_only()
            .column(message::Column::Id)
            .into_tuple::<i64>()
            .one(txn)
            .map_err(backend)?
            .is_some();
        if !exists {
            return Ok(false);
        }
        let current = message_structure::Entity::find_by_id(id.get())
            .one(txn)
            .map_err(backend)?;
        if current.is_some_and(|row| row.structure == structure) {
            return Ok(false);
        }
        message_structure::Entity::insert(message_structure::ActiveModel {
            message_id: Set(id.get()),
            structure: Set(structure),
        })
        .on_conflict(
            OnConflict::column(message_structure::Column::MessageId)
                .update_column(message_structure::Column::Structure)
                .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(true)
    })
}

pub(crate) fn part(
    db: &impl ConnectionTrait,
    id: MessageId,
    part: &PartId,
) -> Result<Option<Vec<u8>>, StorageError> {
    let read = |message: MessageId| {
        message_part::Entity::find()
            .filter(message_part::Column::MessageId.eq(message.get()))
            .filter(message_part::Column::Part.eq(part.0.as_str()))
            .one(db)
            .map_err(backend)
            .map(|row| row.map(|row| row.data))
    };
    let direct = read(id)?;
    if direct.is_none()
        && let Some(owner) = crate::attachment_usage::pinned_copy(db, id, part)?
    {
        return read(owner);
    }
    Ok(direct)
}

pub(crate) fn set_part(
    db: &DatabaseConnection,
    id: MessageId,
    part: &PartId,
    data: Vec<u8>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let exists = message::Entity::find_by_id(id.get())
            .select_only()
            .column(message::Column::Id)
            .into_tuple::<i64>()
            .one(txn)
            .map_err(backend)?
            .is_some();
        if !exists {
            return Ok(false);
        }
        exec(
            txn,
            "INSERT INTO message_parts (message_id, part, data) VALUES (?, ?, ?)
             ON CONFLICT (message_id, part) DO UPDATE SET data = excluded.data
             WHERE data IS NOT excluded.data AND NOT EXISTS (
                 SELECT 1 FROM attachment_pins p
                 WHERE p.message_id = excluded.message_id AND p.part = excluded.part
             )",
            vec![id.get().into(), part.0.as_str().into(), data.into()],
        )?;
        Ok(true)
    })
}

/// The same scope for the space estimate and the deletion. Resolve the
/// current owner from the message, independent of attachment index state.
pub(crate) fn part_scope(
    account: Option<fluxmail_proto::AccountId>,
) -> (&'static str, Vec<sea_orm::sea_query::Value>) {
    if let Some(owner) = account {
        (
            "m.message_id IN (SELECT msg.id FROM messages msg JOIN mailboxes box ON box.id = msg.mailbox_id WHERE box.account_id = ?)",
            vec![owner.get().into()],
        )
    } else {
        ("1", Vec::new())
    }
}

/// Deletes the oldest evictable parts until their total fits `max_bytes`.
pub(crate) fn prune_parts(
    db: &DatabaseConnection,
    account: Option<fluxmail_proto::AccountId>,
    max_bytes: u64,
) -> Result<u64, StorageError> {
    let (scope, args) = part_scope(account);
    let evictable = format!(
        "{scope} AND NOT EXISTS (SELECT 1 FROM attachment_pins p
                               WHERE p.message_id = m.message_id AND p.part = m.part)"
    );
    write(db, |txn| {
        let rows = query(
            txn,
            &format!(
                "SELECT COALESCE(SUM(length(data)), 0) AS total FROM message_parts m WHERE {evictable}"
            ),
            args.clone(),
        )?;
        let Some(row) = rows.first() else {
            return Ok(0);
        };
        let mut total =
            u64::try_from(column::<i64>(row, "total")?).map_err(StorageError::backend)?;
        if total <= max_bytes {
            return Ok(0);
        }
        let mut doomed: Vec<i64> = Vec::new();
        let mut freed = 0;
        let held = query(
            txn,
            &format!(
                "SELECT id, length(data) AS size FROM message_parts m WHERE {evictable} ORDER BY id"
            ),
            args,
        )?;
        for row in &held {
            if total <= max_bytes {
                break;
            }
            let size = u64::try_from(column::<i64>(row, "size")?).map_err(StorageError::backend)?;
            doomed.push(column::<i64>(row, "id")?);
            total -= size;
            freed += size;
        }
        for chunk in doomed.chunks(CHUNK) {
            exec(
                txn,
                &format!(
                    "DELETE FROM message_parts WHERE id IN ({})",
                    placeholders(chunk.len())
                ),
                id_values(chunk),
            )?;
        }
        Ok(freed)
    })
}
