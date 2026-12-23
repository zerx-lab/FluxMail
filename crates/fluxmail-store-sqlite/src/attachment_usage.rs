//! Offline copies live in the decoded cache. History and queued references
//! contain only part identities, never names, addresses or message bytes.

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, AttachmentRef, OutboxId};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

use crate::db::{backend, column, exec, query, write};

pub(crate) fn member(
    db: &impl ConnectionTrait,
    source: &AttachmentRef,
) -> Result<bool, StorageError> {
    let Ok(generation) = i64::try_from(source.generation) else {
        return Ok(false);
    };
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT 1 FROM attachment_index i JOIN attachment_files f USING (message_id)
         WHERE i.message_id = ? AND i.generation = ? AND i.eligible = 1 AND i.pending = 0
           AND f.part = ? LIMIT 1",
        [
            source.message.get().into(),
            generation.into(),
            source.part.0.as_str().into(),
        ],
    ))
    .map(|row| row.is_some())
    .map_err(backend)
}

fn advance(db: &impl ConnectionTrait) -> Result<(), StorageError> {
    exec(
        db,
        "UPDATE attachment_revision SET revision = revision + 1",
        vec![],
    )?;
    Ok(())
}

pub(crate) fn retain(
    db: &DatabaseConnection,
    source: AttachmentRef,
    data: Option<Vec<u8>>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        if !member(txn, &source)? {
            return Ok(false);
        }
        let message = source.message.get();
        let part = source.part.0;
        let changed = if let Some(bytes) = data {
            let marked = exec(
                txn,
                "INSERT INTO attachment_pins (message_id, part) VALUES (?, ?)
                 ON CONFLICT DO NOTHING",
                vec![message.into(), part.as_str().into()],
            )?;
            let stored = exec(
                txn,
                "INSERT INTO message_parts (message_id, part, data) VALUES (?, ?, ?)
                 ON CONFLICT (message_id, part) DO UPDATE SET data = excluded.data
                 WHERE data IS NOT excluded.data",
                vec![message.into(), part.into(), bytes.into()],
            )?;
            marked + stored
        } else {
            exec(
                txn,
                "DELETE FROM attachment_pins WHERE message_id = ? AND part = ?",
                vec![message.into(), part.into()],
            )?
        };
        if changed != 0 {
            advance(txn)?;
        }
        Ok(true)
    })
}

// The results revision is already a durable, strictly increasing clock.
// Never order by a wall clock (ties, clock corrections and restarts).
fn record(db: &impl ConnectionTrait, message: i64, part: String) -> Result<(), StorageError> {
    advance(db)?;
    exec(
        db,
        "INSERT INTO attachment_recent (message_id, part, sequence)
         VALUES (?, ?, (SELECT revision FROM attachment_revision))
         ON CONFLICT (message_id, part) DO UPDATE SET sequence = excluded.sequence",
        vec![message.into(), part.into()],
    )?;
    exec(
        db,
        "DELETE FROM attachment_recent WHERE sequence < (
             SELECT sequence FROM attachment_recent ORDER BY sequence DESC LIMIT 1 OFFSET 49
         )",
        vec![],
    )?;
    Ok(())
}

pub(crate) fn record_use(
    db: &DatabaseConnection,
    source: AttachmentRef,
) -> Result<(), StorageError> {
    write(db, |txn| {
        if member(txn, &source)? {
            record(txn, source.message.get(), source.part.0)?;
        }
        Ok(())
    })
}

pub(crate) fn clear(
    db: &DatabaseConnection,
    account: Option<AccountId>,
    now: i64,
) -> Result<(), StorageError> {
    write(db, |txn| {
        // An accepted send can survive a failed recent-use write and a
        // filing retry. Forget those links too, scoped by the *source*
        // account; queued, cancelable and still-held sends are not uses.
        exec(
            txn,
            "DELETE FROM attachment_sends AS s
             WHERE (?1 IS NULL OR EXISTS (
                 SELECT 1 FROM attachment_index i
                 WHERE i.message_id = s.message_id AND i.account_id = ?1
             )) AND (EXISTS (
                 SELECT 1 FROM outbox o WHERE o.id = s.outbox_id
                   AND (json_extract(o.envelope, '$.delivered') = 1
                        OR json_extract(o.envelope, '$.phase.server_held.until') <= ?3)
             ) OR EXISTS (
                 SELECT 1 FROM outbox_copies c
                 WHERE c.outbox_id = s.outbox_id AND c.state = ?2
             ))",
            vec![
                account.map(AccountId::get).into(),
                crate::convert::encode(&fluxmail_engine::CopyState::Delivered)?.into(),
                now.into(),
            ],
        )?;
        let removed = match account {
            Some(id) => exec(
                txn,
                "DELETE FROM attachment_recent AS r WHERE EXISTS (
                     SELECT 1 FROM attachment_index i WHERE i.message_id = r.message_id AND i.account_id = ?
                 )",
                vec![id.get().into()],
            )?,
            None => exec(txn, "DELETE FROM attachment_recent", vec![])?,
        };
        if removed != 0 {
            advance(txn)?;
        }
        Ok(())
    })
}

pub(crate) fn track_send(
    db: &DatabaseConnection,
    id: OutboxId,
    files: Vec<AttachmentRef>,
) -> Result<(), StorageError> {
    write(db, |txn| {
        for source in files {
            if member(txn, &source)? {
                exec(
                    txn,
                    "INSERT INTO attachment_sends (outbox_id, message_id, part) VALUES (?, ?, ?)
                     ON CONFLICT DO NOTHING",
                    vec![
                        id.get().into(),
                        source.message.get().into(),
                        source.part.0.into(),
                    ],
                )?;
            }
        }
        Ok(())
    })
}

pub(crate) fn finish_send(db: &DatabaseConnection, id: OutboxId) -> Result<bool, StorageError> {
    write(db, |txn| {
        // Only a MIME replacement or deletion invalidates a tracked identity.
        // A move may have requeued publication in the meantime. Consuming the
        // links with the update prevents later copies from reviving cleared use.
        let sources = query(
            txn,
            "SELECT message_id, part FROM attachment_sends WHERE outbox_id = ? ORDER BY rowid",
            vec![id.get().into()],
        )?;
        if sources.is_empty() {
            return Ok(false);
        }
        exec(
            txn,
            "DELETE FROM attachment_sends WHERE outbox_id = ?",
            vec![id.get().into()],
        )?;
        for row in sources {
            record(txn, column(&row, "message_id")?, column(&row, "part")?)?;
        }
        Ok(true)
    })
}
