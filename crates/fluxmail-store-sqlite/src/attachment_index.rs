//! Derived attachment metadata. Source writes maintain eligibility and
//! generations in SQLite, including bulk deletes and cascading foreign keys.

use fluxmail_engine::{AttachmentListing, StorageError};
use fluxmail_proto::{
    AccountId, AttachmentFilter, AttachmentLocation, Correspondent, MessageId, MessageSummary,
    PartId,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};

use crate::attachment_usage;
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

pub(crate) fn token(
    db: &impl ConnectionTrait,
    message: MessageId,
) -> Result<Option<u64>, StorageError> {
    number(
        db,
        "SELECT token AS n FROM attachment_index WHERE message_id = ?",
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

pub(crate) fn part_len(
    db: &impl ConnectionTrait,
    message: MessageId,
    part: PartId,
) -> Result<Option<u64>, StorageError> {
    let length = |id: MessageId| {
        number(
            db,
            "SELECT length(data) AS n FROM message_parts WHERE message_id = ? AND part = ?",
            vec![id.get().into(), part.0.as_str().into()],
        )
    };
    let direct = length(message)?;
    if direct.is_none()
        && let Some(owner) = attachment_usage::pinned_copy(db, message, &part)?
    {
        return length(owner);
    }
    Ok(direct)
}

pub(crate) fn pending(
    db: &DatabaseConnection,
    account: Option<AccountId>,
    before: Option<MessageId>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    // Keep both partial indexes seekable. In particular, don't fold account
    // scope into a nullable OR or require the cursor itself to be pending.
    let mut sql =
        String::from("SELECT message_id FROM attachment_index WHERE pending = 1 AND eligible = 1");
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
    // Keep the queue and its summaries in a single snapshot even if another
    // connection writes between the lookup and hydration.
    let tx = db.begin_with_options(Default::default()).map_err(backend)?;
    let rows = query(&tx, &sql, args)?;
    let ids = rows
        .iter()
        .map(|row| column(row, "message_id"))
        .collect::<Result<Vec<i64>, _>>()?;
    let mut summaries = summaries_of(&tx, &ids)?;
    tx.commit().map_err(backend)?;
    Ok(ids
        .into_iter()
        .filter_map(|id| summaries.remove(&MessageId::new(id)))
        .collect())
}

/// Writes the search context of a listed message again from its summary.
pub(crate) fn refresh_context(
    db: &impl ConnectionTrait,
    message: &MessageSummary,
) -> Result<(), StorageError> {
    if exec(
        db,
        "UPDATE attachment_index SET context = ? WHERE message_id = ? AND file_count > 0",
        vec![
            AttachmentFilter::context(message).into(),
            message.id.get().into(),
        ],
    )? != 0
    {
        write_contacts(db, message)?;
    }
    Ok(())
}

pub(crate) fn retry(
    db: &DatabaseConnection,
    account: Option<AccountId>,
) -> Result<(), StorageError> {
    let mut refused = String::from("refused = 1");
    let mut args: Vec<Value> = Vec::new();
    if let Some(id) = account {
        refused.push_str(" AND account_id = ?");
        args.push(id.get().into());
    }
    write(db, |txn| {
        // What the server described before is what could not be read. It may
        // be all that says the message has files, so the hint stays behind.
        exec(
            txn,
            &format!(
                "UPDATE attachment_index SET legacy_imap = 1
                 WHERE {refused} AND message_id IN (SELECT message_id FROM message_structures)"
            ),
            args.clone(),
        )?;
        exec(
            txn,
            &format!(
                "DELETE FROM message_structures WHERE message_id IN (
                     SELECT message_id FROM attachment_index WHERE {refused})"
            ),
            args.clone(),
        )?;
        let waiting = exec(
            txn,
            &format!(
                "UPDATE attachment_index SET pending = 1, refused = 0, incomplete = 0,
                     token = (SELECT revision + 1 FROM attachment_revision)
                 WHERE {refused}"
            ),
            args.clone(),
        )?;
        if waiting > 0 {
            exec(
                txn,
                "UPDATE attachment_revision SET source = source + 1, revision = revision + 1",
                vec![],
            )?;
        }
        Ok(())
    })
}

pub(crate) fn folded<'a>(contacts: impl Iterator<Item = &'a Correspondent>) -> String {
    let mut result = String::new();
    for contact in contacts {
        for value in contact.name.iter().chain(std::iter::once(&contact.address)) {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str(&value.to_lowercase());
        }
    }
    result
}

/// A reader may have published files without saving a body or structure
/// from which a scanner could reconstruct them. Only read their headers.
pub(super) fn backfill_contacts(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    let mut select = db.prepare(
        "SELECT m.id, m.sender, m.recipients, m.cc
         FROM attachment_index i JOIN messages m ON m.id = i.message_id
         WHERE i.file_count > 0",
    )?;
    let mut insert = db.prepare(
        "INSERT INTO attachment_contacts (message_id, sender, recipients) VALUES (?, ?, ?)",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        // A damaged header should not prevent opening the entire mailbox.
        let sender: Option<Correspondent> = row
            .get_ref(1)?
            .as_str_or_null()?
            .and_then(|json| serde_json::from_str(json).ok());
        let to: Vec<Correspondent> =
            serde_json::from_str(row.get_ref(2)?.as_str()?).unwrap_or_default();
        let cc: Vec<Correspondent> =
            serde_json::from_str(row.get_ref(3)?.as_str()?).unwrap_or_default();
        insert.execute(rusqlite::params![
            row.get::<_, i64>(0)?,
            folded(sender.iter()),
            folded(to.iter().chain(&cc)),
        ])?;
    }
    Ok(())
}

fn write_contacts(db: &impl ConnectionTrait, message: &MessageSummary) -> Result<(), StorageError> {
    exec(
            db,
            "INSERT INTO attachment_contacts (message_id, sender, recipients) VALUES (?, ?, ?)
             ON CONFLICT (message_id) DO UPDATE SET sender = excluded.sender, recipients = excluded.recipients",
            vec![
                message.id.get().into(),
                folded(message.from.iter()).into(),
                folded(message.to.iter().chain(&message.cc)).into(),
            ],
        )?;
    Ok(())
}

pub(crate) fn publish(
    db: &DatabaseConnection,
    message: MessageId,
    token: Option<u64>,
    listing: AttachmentListing,
) -> Result<bool, StorageError> {
    let AttachmentListing {
        mut files,
        incomplete,
        refused,
    } = listing;
    write(db, |txn| {
        let rows = query(
            txn,
            "SELECT token, pending, listed, incomplete FROM attachment_index WHERE message_id = ?",
            vec![message.get().into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(false);
        };
        let pending: bool = column(row, "pending")?;
        if let Some(token) = token {
            if u64::try_from(column::<i64>(row, "token")?).ok() != Some(token) {
                return Ok(false);
            }
            // A concurrent scan won publication of the same parse. Do not
            // overwrite its result or count it as an unavailable file.
            if !pending {
                return Ok(true);
            }
        }
        let listed: bool = column(row, "listed")?;
        let preserve = listed && incomplete && files.is_empty();
        let mut same = listed;
        // The files that are what they were, whatever became of the others.
        let mut kept: Vec<&str> = Vec::new();
        if listed && !preserve {
            let held = query(
                txn,
                if incomplete {
                    "SELECT *, 0 AS cached FROM attachment_files
                     WHERE message_id = ? ORDER BY ordinal"
                } else {
                    "SELECT part, name, mime_type FROM attachment_files
                     WHERE message_id = ? ORDER BY ordinal"
                },
                vec![message.get().into()],
            )?;
            // An incomplete scan may omit even a known file (e.g. an
            // ambiguous CID). A different file at its part still replaces it.
            // MIME replacement already cleared `listed` in the source triggers.
            if incomplete {
                for (at, row) in held.iter().enumerate() {
                    let part: String = column(row, "part")?;
                    if !files.iter().any(|file| file.part.0 == part) {
                        let file = crate::attachment_results::attachment(row)?;
                        files.insert(at.min(files.len()), file);
                    }
                }
            }
            same = held.len() == files.len();
            for (at, row) in held.iter().enumerate() {
                let part: String = column(row, "part")?;
                let name: Option<String> = column(row, "name")?;
                let mime_type: String = column(row, "mime_type")?;
                let found = files.iter().position(|file| {
                    file.part.0 == part && file.name == name && file.mime_type == mime_type
                });
                same = same && found == Some(at);
                kept.extend(
                    found
                        .and_then(|at| files.get(at))
                        .map(|file| file.part.0.as_str()),
                );
            }
        }
        // A scan reads its own results; whoever else lists a message has to
        // say so when that shows. A waiting message showed nothing.
        let news = token.is_none()
            && if pending {
                incomplete || !files.is_empty()
            } else {
                !same || column::<bool>(row, "incomplete")? != incomplete
            };
        exec(
            txn,
            "UPDATE attachment_revision SET source = source + ?, revision = revision + 1",
            vec![i64::from(news).into()],
        )?;
        if preserve {
            exec(
                txn,
                "UPDATE attachment_index SET pending = 0, incomplete = 1, refused = ?
                 WHERE message_id = ?",
                vec![refused.into(), message.get().into()],
            )?;
            return Ok(true);
        }
        if listed {
            if same {
                exec(
                    txn,
                    "DELETE FROM attachment_files WHERE message_id = ?",
                    vec![message.get().into()],
                )?;
            } else {
                // The other part ids handed out name other files now, and so
                // may the parts cached under them.
                let ties = attachment_usage::ties(txn, message.get(), &kept)?;
                exec(
                    txn,
                    "DELETE FROM message_parts WHERE message_id = ?
                         AND part NOT IN (SELECT value FROM json_each(?))",
                    vec![message.get().into(), crate::convert::encode(&kept)?.into()],
                )?;
                exec(
                    txn,
                    "UPDATE attachment_index
                     SET generation = (SELECT revision FROM attachment_revision)
                     WHERE message_id = ?",
                    vec![message.get().into()],
                )?;
                attachment_usage::tie(txn, message.get(), ties)?;
            }
        }
        // The subject may have changed since the parse was begun.
        let context = if files.is_empty() {
            String::new()
        } else {
            let summaries = summaries_of(txn, &[message.get()])?;
            let summary = summaries
                .get(&message)
                .ok_or_else(|| StorageError::backend(rusqlite::Error::QueryReturnedNoRows))?;
            write_contacts(txn, summary)?;
            AttachmentFilter::context(summary)
        };
        let count = i64::try_from(files.len()).map_err(StorageError::backend)?;
        exec(
            txn,
            "UPDATE attachment_index SET pending = 0, listed = 1, context = ?, incomplete = ?,
                 refused = ?, file_count = ?
             WHERE message_id = ?",
            vec![
                context.into(),
                incomplete.into(),
                refused.into(),
                count.into(),
                message.get().into(),
            ],
        )?;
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
        Ok(true)
    })
}
