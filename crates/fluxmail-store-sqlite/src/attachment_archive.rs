//! The files of messages that are only on the server, and how far each
//! mailbox was looked through for them. `attachment_results` lists them.

use std::collections::HashMap;

use fluxmail_engine::{
    ARCHIVE_LIMIT, ARCHIVED_BY_DATE, ArchiveCoverage, ArchivedFiles, StorageError,
};
use fluxmail_proto::{
    AccountId, ArchivedId, AttachmentFilter, AttachmentMatch, MailboxId, MessageId,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, Value};

use crate::attachment_index::folded;
use crate::attachment_results::attachment;
use crate::convert::{decode, encode};
use crate::db::{column, exec, query, write};

pub(crate) fn coverage(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
) -> Result<Option<ArchiveCoverage>, StorageError> {
    let rows = query(
        db,
        "SELECT epoch, position, examined, missed, total, oldest, complete
         FROM attachment_coverage WHERE mailbox_id = ?",
        vec![mailbox.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let count = |value: i64| u32::try_from(value).unwrap_or(u32::MAX);
    Ok(Some(ArchiveCoverage {
        epoch: column(row, "epoch")?,
        position: column(row, "position")?,
        examined: count(column(row, "examined")?),
        missed: count(column(row, "missed")?),
        total: column::<Option<i64>>(row, "total")?.map(count),
        oldest: column(row, "oldest")?,
        complete: column(row, "complete")?,
    }))
}

pub(crate) fn keep(
    db: &DatabaseConnection,
    mailbox: MailboxId,
    coverage: ArchiveCoverage,
    found: Vec<ArchivedFiles>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let id = mailbox.get();
        let owner = query(
            txn,
            "SELECT account_id FROM mailboxes WHERE id = ?",
            vec![id.into()],
        )?;
        // The mailbox went while the server was asked.
        let Some(owner) = owner.first() else {
            return Ok(true);
        };
        let account: i64 = column(owner, "account_id")?;
        if self::coverage(txn, mailbox)?.is_some_and(|known| known.epoch != coverage.epoch) {
            exec(
                txn,
                "DELETE FROM attachment_archive WHERE mailbox_id = ?",
                vec![id.into()],
            )?;
        }
        let held = len(txn, AccountId::new(account))?;
        let added = u32::try_from(found.len()).unwrap_or(u32::MAX);
        if added > 0 && held.saturating_add(added) > ARCHIVE_LIMIT {
            return Ok(false);
        }
        for message in found {
            insert(txn, account, id, message)?;
        }
        exec(
            txn,
            "INSERT OR REPLACE INTO attachment_coverage
                 (mailbox_id, epoch, position, examined, missed, total, oldest, complete)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            vec![
                id.into(),
                coverage.epoch.into(),
                coverage.position.into(),
                i64::from(coverage.examined).into(),
                i64::from(coverage.missed).into(),
                coverage.total.map(i64::from).into(),
                coverage.oldest.into(),
                i64::from(coverage.complete).into(),
            ],
        )?;
        Ok(true)
    })
}

/// Adds a message unless it is stored or archived already: neither a UID
/// nor a server's id ever names another one.
fn insert(
    db: &impl ConnectionTrait,
    account: i64,
    mailbox: i64,
    message: ArchivedFiles,
) -> Result<(), StorageError> {
    let ArchivedFiles {
        remote,
        date,
        subject,
        from,
        to,
        files,
    } = message;
    let count = i64::try_from(files.len()).map_err(StorageError::backend)?;
    let context = AttachmentFilter::context_of(&subject, from.iter().chain(&to));
    let added = query(
        db,
        "INSERT INTO attachment_archive
             (account_id, mailbox_id, remote, date, subject, sender, recipients,
              context, sender_search, recipients_search, file_count)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11
         WHERE NOT EXISTS (
             SELECT 1 FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
             WHERE m.remote_id = ?3 AND b.account_id = ?1
         ) AND NOT EXISTS (
             SELECT 1 FROM messages
             WHERE mailbox_id = ?2 AND remote_id IS NULL AND uid = CAST(?3 AS INTEGER)
         ) AND NOT EXISTS (
             -- One message of an object store can be in many folders.
             SELECT 1 FROM attachment_archive a
             JOIN attachment_coverage c ON c.mailbox_id = a.mailbox_id
             WHERE a.account_id = ?1 AND a.remote = ?3 AND a.mailbox_id <> ?2
               AND c.epoch = ?12
         )
         ON CONFLICT (mailbox_id, remote) DO NOTHING
         RETURNING id",
        vec![
            account.into(),
            mailbox.into(),
            remote.into(),
            date.into(),
            subject.into(),
            encode(&from)?.into(),
            encode(&to)?.into(),
            context.into(),
            folded(from.iter()).into(),
            folded(to.iter()).into(),
            count.into(),
            ARCHIVED_BY_DATE.into(),
        ],
    )?;
    let Some(added) = added.first() else {
        return Ok(());
    };
    let archive: i64 = column(added, "id")?;
    for (ordinal, file) in files.into_iter().enumerate() {
        let category = file.category().code();
        let search = file.name.as_deref().unwrap_or_default().to_lowercase();
        exec(
            db,
            "INSERT INTO attachment_archive_files
                 (archive_id, ordinal, part, name, mime_type, size, category, search)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            vec![
                archive.into(),
                i64::try_from(ordinal)
                    .map_err(StorageError::backend)?
                    .into(),
                file.part.0.into(),
                file.name.into(),
                file.mime_type.into(),
                i64::try_from(file.size)
                    .map_err(StorageError::backend)?
                    .into(),
                category.into(),
                search.into(),
            ],
        )?;
    }
    Ok(())
}

/// The messages `ids` stand for, by them. `sql` reads their files and says
/// which ones match; it takes the ids after `values`.
pub(crate) fn groups(
    db: &impl ConnectionTrait,
    sql: &str,
    mut values: Vec<Value>,
    ids: &[i64],
) -> Result<HashMap<MessageId, AttachmentMatch>, StorageError> {
    let mut groups: HashMap<MessageId, AttachmentMatch> = HashMap::new();
    if ids.is_empty() {
        return Ok(groups);
    }
    let ids: Vec<i64> = ids
        .iter()
        .filter_map(|&id| ArchivedId::of(MessageId::new(id)))
        .map(|id| id.0)
        .collect();
    values.push(encode(&ids)?.into());
    for row in &query(db, sql, values)? {
        let id = ArchivedId(column(row, "id")?);
        let group = match groups.entry(id.stand_in()) {
            std::collections::hash_map::Entry::Occupied(group) => group.into_mut(),
            std::collections::hash_map::Entry::Vacant(group) => {
                let message = ArchivedFiles {
                    remote: String::new(),
                    date: column(row, "date")?,
                    subject: column(row, "subject")?,
                    from: decode(&column::<String>(row, "sender")?)?,
                    to: decode(&column::<String>(row, "recipients")?)?,
                    files: Vec::new(),
                };
                group.insert(message.listed(
                    id,
                    AccountId::new(column(row, "account_id")?),
                    MailboxId::new(column(row, "mailbox_id")?),
                    column(row, "sent")?,
                ))
            }
        };
        let file = attachment(row)?;
        if column(row, "matched")? {
            group.matched.push(file.part.clone());
        }
        group.group.attachments.push(file);
    }
    Ok(groups)
}

pub(crate) fn place(
    db: &impl ConnectionTrait,
    id: ArchivedId,
) -> Result<Option<(MailboxId, String)>, StorageError> {
    let rows = query(
        db,
        "SELECT mailbox_id, remote FROM attachment_archive WHERE id = ?",
        vec![id.0.into()],
    )?;
    rows.first()
        .map(|row| {
            Ok((
                MailboxId::new(column(row, "mailbox_id")?),
                column(row, "remote")?,
            ))
        })
        .transpose()
}

pub(crate) fn forget(db: &impl ConnectionTrait, id: ArchivedId) -> Result<(), StorageError> {
    let id: Value = id.0.into();
    exec(db, "DELETE FROM attachment_archive WHERE id = ?", vec![id]).map(|_| ())
}

/// How many messages of the account have files here.
pub(crate) fn len(db: &impl ConnectionTrait, account: AccountId) -> Result<u32, StorageError> {
    let rows = query(
        db,
        "SELECT COUNT(*) AS held FROM attachment_archive WHERE account_id = ?",
        vec![account.get().into()],
    )?;
    let held = rows
        .first()
        .map_or(Ok(0), |row| column::<i64>(row, "held"))?;
    Ok(u32::try_from(held).unwrap_or(u32::MAX))
}

pub(crate) fn clear(
    db: &DatabaseConnection,
    account: Option<AccountId>,
) -> Result<(), StorageError> {
    write(db, |txn| {
        let account = account.map(AccountId::get);
        exec(
            txn,
            "DELETE FROM attachment_archive WHERE ?1 IS NULL OR account_id = ?1",
            vec![account.into()],
        )?;
        exec(
            txn,
            "DELETE FROM attachment_coverage WHERE ?1 IS NULL
                 OR mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)",
            vec![account.into()],
        )?;
        Ok(())
    })
}
