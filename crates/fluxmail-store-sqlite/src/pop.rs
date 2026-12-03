//! POP3 bookkeeping: the UIDLs an account downloaded, whether or not the
//! messages are still stored, so that a message deleted here and left on the
//! server is not downloaded again.

use std::collections::HashMap;

use fluxmail_engine::StorageError;
use fluxmail_proto::AccountId;
use fluxmail_proto::MailboxRole;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, JoinType, QueryFilter,
    QuerySelect, RelationTrait,
};

use crate::convert::{Refused, role_text};
use crate::db::{CHUNK, backend, exec, placeholders, write};
use crate::entity::{account, mailbox, message, pop_download};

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
