//! POP3 bookkeeping: the UIDLs an account downloaded, whether or not the
//! messages are still stored, so that a message deleted here and left on the
//! server is not downloaded again.

use std::collections::HashMap;

use fluxmail_engine::{MaildropRename, StorageError};
use fluxmail_proto::{Account, AccountId, Identity, MailboxRole, ServerSettings};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, JoinType, QueryFilter,
    QuerySelect, RelationTrait,
};

use crate::convert::{Refused, role_text};
use crate::db::{CHUNK, backend, exec, placeholders, write};
use crate::entity::{account, mailbox, message, pop_download};
use crate::{accounts, mailboxes};

pub(crate) fn downloaded(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<HashMap<String, i64>, StorageError> {
    Ok(pop_download::Entity::find()
        .select_only()
        .columns([
            pop_download::Column::Uidl,
            pop_download::Column::DownloadedAt,
        ])
        .filter(pop_download::Column::AccountId.eq(account.get()))
        .into_tuple::<(String, i64)>()
        .all(db)
        .map_err(backend)?
        .into_iter()
        .collect())
}

/// The remote ids of the account's messages outside its trash mailboxes.
pub(crate) fn outside_trash(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<String>, StorageError> {
    message::Entity::find()
        .select_only()
        .column(message::Column::RemoteId)
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
        .filter(mailbox::Column::AccountId.eq(account.get()))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Trash)))
        .filter(message::Column::RemoteId.is_not_null())
        .into_tuple::<String>()
        .all(db)
        .map_err(backend)
}

pub(crate) fn mark(
    db: &DatabaseConnection,
    account: AccountId,
    uidls: &[String],
    at: i64,
) -> Result<(), StorageError> {
    if uidls.is_empty() {
        return Ok(());
    }
    write(db, |txn| {
        let known = account::Entity::find_by_id(account.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Err(StorageError::backend(Refused("no such account")));
        }
        for chunk in uidls.chunks(CHUNK / 3) {
            let mut values = Vec::with_capacity(chunk.len() * 3);
            for uidl in chunk {
                values.push(account.get().into());
                values.push(uidl.as_str().into());
                values.push(at.into());
            }
            exec(
                txn,
                &format!(
                    "INSERT OR IGNORE INTO pop_downloads (account_id, uidl, downloaded_at) VALUES {}",
                    vec!["(?, ?, ?)"; chunk.len()].join(",")
                ),
                values,
            )?;
        }
        Ok(())
    })
}

/// Stores the account's new settings and gives its maildrop the name they
/// make for it, in the ledger, the remote ids and the inbox's sync state.
pub(crate) fn move_maildrop(
    db: &DatabaseConnection,
    account: AccountId,
    settings: &ServerSettings,
    rename: &MaildropRename,
) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
    write(db, |txn| {
        let Some(stored) = accounts::set_settings_in(txn, account, settings)? else {
            return Ok(None);
        };
        let from = rename.from.as_str();
        let to = rename.to.as_str();
        exec(
            txn,
            "INSERT INTO pop_downloads (account_id, uidl, downloaded_at)
             SELECT account_id, ?3 || substr(uidl, length(?2) + 1), downloaded_at
             FROM pop_downloads
             WHERE account_id = ?1 AND substr(uidl, 1, length(?2)) = ?2
             ON CONFLICT (account_id, uidl) DO UPDATE
             SET downloaded_at = min(downloaded_at, excluded.downloaded_at)",
            vec![account.get().into(), from.into(), to.into()],
        )?;
        exec(
            txn,
            "DELETE FROM pop_downloads
             WHERE account_id = ?1 AND substr(uidl, 1, length(?2)) = ?2",
            vec![account.get().into(), from.into()],
        )?;
        // The rows name the messages they named before. A settled row that
        // takes another remote id would lose what is cached of its message
        // (trigger `attachment_message_source`), so none is settled meanwhile.
        exec(
            txn,
            "UPDATE messages SET remote_id = ?3 || substr(remote_id, length(?2) + 1),
                 pending = pending + 2
             WHERE mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)
               AND substr(remote_id, 1, length(?2)) = ?2",
            vec![account.get().into(), from.into(), to.into()],
        )?;
        exec(
            txn,
            "UPDATE messages SET pending = pending - 2
             WHERE pending >= 2
               AND mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?1)",
            vec![account.get().into()],
        )?;
        if let Some((mailbox, state)) = &rename.sync_state {
            mailboxes::set_sync_state(txn, *mailbox, Some(state))?;
        }
        Ok(Some(stored))
    })
}

pub(crate) fn forget(
    db: &DatabaseConnection,
    account: AccountId,
    uidls: &[String],
) -> Result<(), StorageError> {
    if uidls.is_empty() {
        return Ok(());
    }
    write(db, |txn| {
        for chunk in uidls.chunks(CHUNK) {
            let mut values = vec![account.get().into()];
            values.extend(chunk.iter().map(|uidl| uidl.as_str().into()));
            exec(
                txn,
                &format!(
                    "DELETE FROM pop_downloads WHERE account_id = ? AND uidl IN ({})",
                    placeholders(chunk.len())
                ),
                values,
            )?;
        }
        Ok(())
    })
}
