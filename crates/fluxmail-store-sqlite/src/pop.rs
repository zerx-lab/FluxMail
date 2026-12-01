//! POP3 bookkeeping: the UIDLs an account downloaded, whether or not the
//! messages are still stored, so that a message deleted here and left on the
//! server is not downloaded again.

use std::collections::HashSet;

use fluxmail_engine::StorageError;
use fluxmail_proto::AccountId;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect,
};

use crate::convert::Refused;
use crate::db::{CHUNK, backend, exec, placeholders, write};
use crate::entity::{account, pop_download};

pub(crate) fn downloaded(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<HashSet<String>, StorageError> {
    Ok(pop_download::Entity::find()
        .select_only()
        .column(pop_download::Column::Uidl)
        .filter(pop_download::Column::AccountId.eq(account.get()))
        .into_tuple::<String>()
        .all(db)
        .map_err(backend)?
        .into_iter()
        .collect())
}

pub(crate) fn mark(
    db: &DatabaseConnection,
    account: AccountId,
    uidls: &[String],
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
        for chunk in uidls.chunks(CHUNK / 2) {
            let mut values = Vec::with_capacity(chunk.len() * 2);
            for uidl in chunk {
                values.push(account.get().into());
                values.push(uidl.as_str().into());
            }
            exec(
                txn,
                &format!(
                    "INSERT OR IGNORE INTO pop_downloads (account_id, uidl) VALUES {}",
                    vec!["(?, ?)"; chunk.len()].join(",")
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
