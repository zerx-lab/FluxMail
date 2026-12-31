//! Offline copies live in the decoded cache. History and queued references
//! contain only part identities, never names, addresses or message bytes.

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, AttachmentRef, MessageId, OutboxId, PartId};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

use crate::db::{backend, column, exec, query, write};

/// The pin of a hidden label that the visible listing (i, f) can use.
/// Look up just this account's server identity in the copy index. A header
/// Message-ID, a subject or a filename by itself is never an identity.
/// A differing decoded copy, or an original body we cannot match, wins over
/// the inference from the server and prevents sharing in either direction.
fn matching_pins() -> String {
    let same = crate::messages::same_server_message_sql("shown", "hidden");
    format!(
        "SELECT mark.message_id
         FROM attachment_index twin INDEXED BY attachment_copies
         CROSS JOIN attachment_pins mark ON mark.message_id = twin.message_id AND mark.part = f.part
         JOIN message_parts kept ON kept.message_id = mark.message_id AND kept.part = mark.part
         JOIN attachment_files peer ON peer.message_id = twin.message_id AND peer.part = f.part
         JOIN messages hidden ON hidden.id = twin.message_id
         JOIN messages shown ON shown.id = i.message_id
         JOIN mailboxes src ON src.id = hidden.mailbox_id
         JOIN mailboxes dst ON dst.id = shown.mailbox_id
         WHERE twin.account_id = i.account_id AND twin.copy_key = i.copy_key
           AND twin.copy_key IS NOT NULL AND twin.eligible = 0 AND i.eligible = 1
           AND twin.pending = 0 AND i.pending = 0
           AND src.account_id = dst.account_id AND src.local = 0 AND dst.local = 0
           AND src.role NOT IN ('trash','junk','drafts') AND dst.role NOT IN ('trash','junk','drafts')
           AND hidden.snoozed_until IS NULL AND shown.snoozed_until IS NULL
           AND shown.draft = 0 AND hidden.draft = 0 AND shown.pending = 0 AND hidden.pending = 0
           AND length(trim(coalesce(shown.remote_id, shown.email_id), char(9,10,11,12,13,32))) > 0
           AND {same} AND shown.size = hidden.size
           AND (shown.email_id IS NULL OR hidden.email_id IS NULL OR shown.email_id = hidden.email_id)
           AND peer.name IS f.name AND peer.mime_type = f.mime_type AND peer.size = f.size
           AND peer.content_id IS f.content_id AND peer.inline = f.inline
           AND NOT EXISTS (
               SELECT 1 FROM attachment_index rival INDEXED BY attachment_copies
               CROSS JOIN message_parts bytes ON bytes.message_id = rival.message_id AND bytes.part = f.part
               WHERE rival.account_id = i.account_id AND rival.copy_key = i.copy_key
                 AND rival.copy_key IS NOT NULL AND rival.message_id <> twin.message_id
                 AND bytes.data IS NOT kept.data
           )
           AND NOT EXISTS (
               SELECT 1 FROM message_bodies own
               LEFT JOIN message_bodies original ON original.message_id = mark.message_id
               WHERE own.message_id = i.message_id AND own.raw IS NOT original.raw
           )"
    )
}

/// Use the same owner for the offline filter, actual size, ranking and pin
/// indicator. Messages with no server copy key keep the direct cache lookup.
pub(crate) fn cache_join() -> String {
    let matching = matching_pins();
    format!(
        "LEFT JOIN message_parts c ON c.part = f.part AND c.message_id =
           CASE WHEN i.copy_key IS NULL THEN f.message_id
                ELSE coalesce(({matching} LIMIT 1), f.message_id) END"
    )
}

fn owners(
    db: &impl ConnectionTrait,
    message: MessageId,
    part: &PartId,
) -> Result<Vec<i64>, StorageError> {
    let matching = matching_pins();
    query(
        db,
        &format!(
            "SELECT p.message_id AS owner FROM attachment_index i
             JOIN attachment_files f ON f.message_id = i.message_id
             CROSS JOIN attachment_pins p ON p.message_id IN ({matching}) AND p.part = f.part
             WHERE i.message_id = ? AND i.copy_key IS NOT NULL AND f.part = ?"
        ),
        vec![message.get().into(), part.0.as_str().into()],
    )?
    .iter()
    .map(|row| column(row, "owner"))
    .collect()
}

pub(crate) fn pinned_copy(
    db: &impl ConnectionTrait,
    message: MessageId,
    part: &PartId,
) -> Result<Option<MessageId>, StorageError> {
    Ok(owners(db, message, part)?
        .first()
        .copied()
        .map(MessageId::new))
}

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

/// Whether `source` still names a file of that listing, shown or not: mail
/// in the trash or put off keeps its files, which can be let go there too.
fn listed(db: &impl ConnectionTrait, source: &AttachmentRef) -> Result<bool, StorageError> {
    let Ok(generation) = i64::try_from(source.generation) else {
        return Ok(false);
    };
    let found = query(
        db,
        "SELECT 1 FROM attachment_index i JOIN attachment_files f USING (message_id)
         WHERE i.message_id = ? AND i.generation = ? AND f.part = ? LIMIT 1",
        vec![
            source.message.get().into(),
            generation.into(),
            source.part.0.as_str().into(),
        ],
    )?;
    Ok(!found.is_empty())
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
        let known = if data.is_some() {
            member(txn, &source)?
        } else {
            listed(txn, &source)?
        };
        if !known {
            return Ok(false);
        }
        let mut shared = owners(txn, source.message, &source.part)?;
        let message = source.message.get();
        let part = source.part.0;
        let changed = if let Some(bytes) = data {
            if let Some(owner) = shared.first() {
                // A mixed selection may include this already-kept file.
                // Never duplicate it or replace it with a late download.
                return Ok(!query(
                    txn,
                    "SELECT 1 FROM message_parts WHERE message_id = ? AND part = ? AND data = ?",
                    vec![(*owner).into(), part.into(), bytes.into()],
                )?
                .is_empty());
            }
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
            // A label change may have left more than one identical pin on
            // older installations. Release only confirmed owners, atomically.
            shared.push(message);
            exec(
                txn,
                "DELETE FROM attachment_pins WHERE message_id IN (SELECT value FROM json_each(?)) AND part = ?",
                vec![crate::convert::encode(&shared)?.into(), part.into()],
            )?
        };
        if changed != 0 {
            advance(txn)?;
        }
        Ok(true)
    })
}

fn advance_recent(db: &impl ConnectionTrait) -> Result<(), StorageError> {
    exec(
        db,
        "UPDATE attachment_revision SET recent = recent + 1",
        vec![],
    )?;
    Ok(())
}

// A durable, strictly increasing clock. Never order by a wall clock (ties,
// clock corrections and restarts).
fn record(db: &impl ConnectionTrait, message: i64, part: String) -> Result<(), StorageError> {
    advance_recent(db)?;
    exec(
        db,
        "INSERT INTO attachment_recent (message_id, part, sequence)
         VALUES (?, ?, (SELECT recent FROM attachment_revision))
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
            advance_recent(txn)?;
        }
        Ok(())
    })
}

/// What refers to the files of a message besides its listing.
pub(crate) struct Ties {
    recent: Vec<(String, i64)>,
    sends: Vec<(i64, String)>,
}

/// The uses of the `parts` of a message, to [`tie`] them again once a new
/// listing has dropped them all.
pub(crate) fn ties(
    db: &impl ConnectionTrait,
    message: i64,
    parts: &[&str],
) -> Result<Ties, StorageError> {
    let kept = |part: &String| parts.contains(&part.as_str());
    let mut ties = Ties {
        recent: Vec::new(),
        sends: Vec::new(),
    };
    for row in query(
        db,
        "SELECT part, sequence FROM attachment_recent WHERE message_id = ?",
        vec![message.into()],
    )? {
        let part = column(&row, "part")?;
        if kept(&part) {
            ties.recent.push((part, column(&row, "sequence")?));
        }
    }
    for row in query(
        db,
        "SELECT outbox_id, part FROM attachment_sends WHERE message_id = ? ORDER BY rowid",
        vec![message.into()],
    )? {
        let part = column(&row, "part")?;
        if kept(&part) {
            ties.sends.push((column(&row, "outbox_id")?, part));
        }
    }
    Ok(ties)
}

pub(crate) fn tie(db: &impl ConnectionTrait, message: i64, ties: Ties) -> Result<(), StorageError> {
    for (part, sequence) in ties.recent {
        exec(
            db,
            "INSERT INTO attachment_recent (message_id, part, sequence) VALUES (?, ?, ?)",
            vec![message.into(), part.into(), sequence.into()],
        )?;
    }
    for (outbox, part) in ties.sends {
        exec(
            db,
            "INSERT INTO attachment_sends (outbox_id, message_id, part) VALUES (?, ?, ?)",
            vec![outbox.into(), message.into(), part.into()],
        )?;
    }
    Ok(())
}

/// Gives the files kept, used or on their way out of the message `from` to
/// `to`, another row of the same message, which stays in its place. A listing
/// of `to` that names a part differently does not get it. One not listed yet
/// gets the listing too, for its own to be compared with. It counts as read
/// when nothing of `to` is stored to read: its account may not tell more.
/// The body of `from` is not handed over, so none of the files is local.
pub(crate) fn hand_over(db: &impl ConnectionTrait, from: i64, to: i64) -> Result<(), StorageError> {
    const SAME: &str = "EXISTS (
             SELECT 1 FROM attachment_files old JOIN attachment_files new
               ON new.part = old.part AND new.name IS old.name AND new.mime_type = old.mime_type
             WHERE old.message_id = ?1 AND new.message_id = ?2 AND old.part = t.part
         )";
    // A refused, retrying or partial scan does not rule out the files it omitted.
    // Keep its retry state, and never overwrite a part it did identify.
    if exec(
        db,
        "INSERT INTO attachment_files
         (message_id, ordinal, part, name, mime_type, size, content_id, inline, local, category, search)
         SELECT ?2, i.file_count + row_number() OVER (ORDER BY f.ordinal) - 1,
                f.part, f.name, f.mime_type, f.size, f.content_id, f.inline, 0, f.category, f.search
         FROM attachment_files f JOIN attachment_index i ON i.message_id = ?2
         WHERE f.message_id = ?1 AND (i.listed = 0 OR i.incomplete = 1 OR i.pending = 1)
           AND NOT EXISTS (SELECT 1 FROM attachment_files d WHERE d.message_id = ?2 AND d.part = f.part)",
        vec![from.into(), to.into()],
    )? != 0
    {
        exec(
            db,
            "UPDATE attachment_index SET pending = 0,
                 (incomplete, refused) = (
                     SELECT incomplete, refused FROM attachment_index WHERE message_id = ?1
                 )
             WHERE message_id = ?2 AND listed = 0
               AND EXISTS (SELECT 1 FROM attachment_index
                           WHERE message_id = ?1 AND pending = 0 AND file_count > 0)
               AND NOT EXISTS (SELECT 1 FROM message_bodies WHERE message_id = ?2)
               AND NOT EXISTS (SELECT 1 FROM message_structures WHERE message_id = ?2)",
            vec![from.into(), to.into()],
        )?;
        exec(
            db,
            "UPDATE attachment_index SET listed = 1,
                 file_count = (SELECT count(*) FROM attachment_files WHERE message_id = ?1)
             WHERE message_id = ?1",
            vec![to.into()],
        )?;
        let summaries = crate::messages::summaries_of(db, &[to])?;
        let summary = summaries
            .get(&fluxmail_proto::MessageId::new(to))
            .ok_or_else(|| StorageError::backend(rusqlite::Error::QueryReturnedNoRows))?;
        crate::attachment_index::refresh_context(db, summary)?;
    }
    for sql in [
        // The bytes first: a file is only kept with them.
        "INSERT INTO message_parts (message_id, part, data)
         SELECT ?2, t.part, t.data FROM message_parts t
         JOIN attachment_pins pin ON pin.message_id = t.message_id AND pin.part = t.part
         WHERE t.message_id = ?1 AND {same} ON CONFLICT DO NOTHING",
        "INSERT INTO attachment_pins (message_id, part)
         SELECT ?2, t.part FROM attachment_pins t
         WHERE t.message_id = ?1 AND {same} ON CONFLICT DO NOTHING",
        "INSERT INTO attachment_recent (message_id, part, sequence)
         SELECT ?2, t.part, t.sequence FROM attachment_recent t
         WHERE t.message_id = ?1 AND {same}
         ON CONFLICT (message_id, part) DO UPDATE SET sequence = max(sequence, excluded.sequence)",
        "INSERT INTO attachment_sends (outbox_id, message_id, part)
         SELECT t.outbox_id, ?2, t.part FROM attachment_sends t
         WHERE t.message_id = ?1 AND {same} ORDER BY t.rowid ON CONFLICT DO NOTHING",
    ] {
        exec(
            db,
            &sql.replace("{same}", SAME),
            vec![from.into(), to.into()],
        )?;
    }
    Ok(())
}

pub(crate) fn track_send(
    db: &DatabaseConnection,
    id: OutboxId,
    files: Vec<AttachmentRef>,
) -> Result<(), StorageError> {
    write(db, |txn| {
        for source in files {
            // Refresh can temporarily hide a staged file without changing its identity.
            if listed(txn, &source)? {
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
