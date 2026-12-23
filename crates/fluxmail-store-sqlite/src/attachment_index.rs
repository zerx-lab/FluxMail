//! Derived attachment metadata. Source writes maintain eligibility and
//! generations in SQLite, including bulk deletes and cascading foreign keys.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    AccountId, Attachment, AttachmentLocation, MessageId, MessageSummary, PartId,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};

use crate::db::{backend, column, exec, query, write};
use crate::messages::summaries_of;

fn number(
    db: &impl ConnectionTrait,
    sql: &str,
    args: Vec<Value>,
) -> Result<Option<u64>, StorageError> {
    db.query_one_raw(Statement::from_sql_and_values(DbBackend::Sqlite, sql, args))
        .map_err(backend)?
        .map(|row| u64::try_from(column::<i64>(&row, "n")?).map_err(StorageError::backend))
        .transpose()
}

pub(crate) fn source(db: &DatabaseConnection) -> Result<u64, StorageError> {
    number(
        db,
        "SELECT source AS n FROM attachment_revision WHERE id = 1",
        vec![],
    )?
    .ok_or_else(|| StorageError::backend(rusqlite::Error::QueryReturnedNoRows))
}

pub(crate) fn generation(
    db: &impl ConnectionTrait,
    message: MessageId,
) -> Result<Option<u64>, StorageError> {
    number(
        db,
        "SELECT generation AS n FROM attachment_index WHERE message_id = ?",
        vec![message.get().into()],
    )
}

pub(crate) fn body_len(
    db: &impl ConnectionTrait,
    message: MessageId,
) -> Result<Option<u64>, StorageError> {
    number(
        db,
        "SELECT length(raw) AS n FROM message_bodies WHERE message_id = ?",
        vec![message.get().into()],
    )
}

pub(crate) fn part_cached(
    db: &impl ConnectionTrait,
    message: MessageId,
    part: PartId,
) -> Result<bool, StorageError> {
    Ok(number(
        db,
        "SELECT 1 AS n FROM message_parts WHERE message_id = ? AND part = ?",
        vec![message.get().into(), part.0.into()],
    )?
    .is_some())
}

pub(crate) fn pending(
    db: &DatabaseConnection,
    account: Option<AccountId>,
    before: Option<MessageId>,
    limit: u32,
) -> Result<Vec<(MessageSummary, u64)>, StorageError> {
    // Keep both partial indexes seekable. In particular, don't fold account
    // scope into a nullable OR or require the cursor itself to be pending.
    let mut sql = String::from(
        "SELECT message_id, generation FROM attachment_index WHERE pending = 1 AND eligible = 1",
    );
    let mut args = Vec::with_capacity(3);
    if let Some(id) = account {
        sql.push_str(" AND account_id = ?");
        args.push(id.get().into());
    }
    if let Some(id) = before {
        sql.push_str(" AND (date, message_id) < (SELECT date, id FROM messages WHERE id = ?)");
        args.push(id.get().into());
    }
    sql.push_str(" ORDER BY date DESC, message_id DESC LIMIT ?");
    args.push(i64::from(limit).into());
    // Keep the tokens and their summaries in a single snapshot even if
    // another connection writes between the queue lookup and hydration.
    let tx = db.begin_with_options(Default::default()).map_err(backend)?;
    let rows = query(&tx, &sql, args)?;
    let ids = rows
        .iter()
        .map(|row| column(row, "message_id"))
        .collect::<Result<Vec<i64>, _>>()?;
    let mut summaries = summaries_of(&tx, &ids)?;
    tx.commit().map_err(backend)?;
    let mut pending = Vec::with_capacity(ids.len());
    for (id, row) in ids.into_iter().zip(rows) {
        if let Some(summary) = summaries.remove(&MessageId::new(id)) {
            let generation =
                u64::try_from(column::<i64>(&row, "generation")?).map_err(StorageError::backend)?;
            pending.push((summary, generation));
        }
    }
    Ok(pending)
}

pub(crate) fn publish(
    db: &DatabaseConnection,
    message: MessageId,
    generation: u64,
    context: String,
    files: Vec<Attachment>,
    incomplete: bool,
) -> Result<bool, StorageError> {
    let Ok(token) = i64::try_from(generation) else {
        return Ok(false);
    };
    let count = i64::try_from(files.len()).map_err(StorageError::backend)?;
    write(db, |txn| {
        let changed = exec(
            txn,
            "UPDATE attachment_index SET pending = 0, context = ?, incomplete = ?, file_count = ?
             WHERE message_id = ? AND generation = ? AND eligible = 1 AND pending = 1",
            vec![
                context.into(),
                incomplete.into(),
                count.into(),
                message.get().into(),
                token.into(),
            ],
        )?;
        if changed == 0 {
            // A concurrent scan may have won publication of this generation.
            // Do not overwrite its result or count it as an unavailable file.
            return Ok(number(
                txn,
                "SELECT 1 AS n FROM attachment_index
                 WHERE message_id = ? AND generation = ? AND eligible = 1 AND pending = 0",
                vec![message.get().into(), token.into()],
            )?
            .is_some());
        }
        for (ordinal, file) in files.into_iter().enumerate() {
            let ordinal = i64::try_from(ordinal).map_err(StorageError::backend)?;
            let size = i64::try_from(file.size).map_err(StorageError::backend)?;
            let search = file.name.as_deref().unwrap_or_default().to_lowercase();
            let category = file.category().code();
            exec(txn,
                "INSERT INTO attachment_files
                 (message_id, ordinal, part, name, mime_type, size, content_id, inline, local, category, search)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                vec![message.get().into(), ordinal.into(), file.part.0.into(), file.name.into(),
                     file.mime_type.into(), size.into(), file.content_id.into(), file.inline.into(),
                     (file.location == AttachmentLocation::LocalMessage).into(), category.into(), search.into()],
            )?;
        }
        exec(
            txn,
            "UPDATE attachment_revision SET revision = revision + 1",
            vec![],
        )?;
        Ok(true)
    })
}
