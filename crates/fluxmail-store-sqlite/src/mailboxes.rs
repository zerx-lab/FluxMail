//! Mailbox operations of the [`Storage`](fluxmail_engine::Storage) impl.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{MailboxRecord, MailboxStatus, MailboxesReplaced, StorageError};
use fluxmail_proto::{AccountId, MailboxId, MessageId};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, Set,
};

use crate::convert::{decoded_mailbox, encode, mod_seq_to_db, role_text, stored_mailbox};
use crate::db::{CHUNK, backend, write};
use crate::entity::{mailbox, message};

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: Option<AccountId>,
) -> Result<Vec<fluxmail_engine::StoredMailbox>, StorageError> {
    let mut query = mailbox::Entity::find();
    if let Some(account) = account {
        query = query.filter(mailbox::Column::AccountId.eq(account.get()));
    }
    query
        .order_by_asc(mailbox::Column::AccountId)
        .order_by_asc(mailbox::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(decoded_mailbox)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: MailboxId,
) -> Result<Option<fluxmail_engine::StoredMailbox>, StorageError> {
    mailbox::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(decoded_mailbox)
        .transpose()
}

/// Makes the account's mailboxes those of `listing` with the fewest writes:
/// a known mailbox is touched only when its path or role changed.
pub(crate) fn replace(
    db: &DatabaseConnection,
    account: AccountId,
    listing: &[MailboxRecord],
) -> Result<MailboxesReplaced, StorageError> {
    write(db, |txn| {
        let mut known: HashMap<String, mailbox::Model> = mailbox::Entity::find()
            .filter(mailbox::Column::AccountId.eq(account.get()))
            .all(txn)
            .map_err(backend)?
            .into_iter()
            .map(|row| (row.remote.clone(), row))
            .collect();

        let mut changed = false;
        let mut listed = HashSet::with_capacity(listing.len());
        let mut stored = Vec::with_capacity(listing.len());
        for record in listing {
            // A server that lists a name twice still has one mailbox of it.
            if !listed.insert(record.remote.as_str()) {
                continue;
            }
            let path = encode(&record.path)?;
            let role = role_text(record.role);
            let row = match known.remove(&record.remote) {
                Some(row) if row.path == path && row.role == role => row,
                Some(row) => {
                    mailbox::Entity::update_many()
                        .set(mailbox::ActiveModel {
                            path: Set(path),
                            role: Set(role.to_owned()),
                            ..Default::default()
                        })
                        .filter(mailbox::Column::Id.eq(row.id))
                        .exec(txn)
                        .map_err(backend)?;
                    changed = true;
                    row
                }
                None => {
                    changed = true;
                    mailbox::ActiveModel {
                        account_id: Set(account.get()),
                        remote: Set(record.remote.clone()),
                        path: Set(path),
                        role: Set(role.to_owned()),
                        ..Default::default()
                    }
                    .insert(txn)
                    .map_err(backend)?
                }
            };
            stored.push(stored_mailbox(row, record.path.clone(), record.role)?);
        }

        let mut removed = Vec::new();
        let gone: Vec<i64> = known.values().map(|row| row.id).collect();
        for chunk in gone.chunks(CHUNK) {
            let ids = message::Entity::find()
                .select_only()
                .column(message::Column::Id)
                .filter(message::Column::MailboxId.is_in(chunk.iter().copied()))
                .into_tuple::<i64>()
                .all(txn)
                .map_err(backend)?;
            removed.extend(ids.into_iter().map(MessageId::new));
            mailbox::Entity::delete_many()
                .filter(mailbox::Column::Id.is_in(chunk.iter().copied()))
                .exec(txn)
                .map_err(backend)?;
            changed = true;
        }

        Ok(MailboxesReplaced {
            stored,
            removed,
            changed,
        })
    })
}

pub(crate) fn set_counts(
    db: &impl ConnectionTrait,
    id: MailboxId,
    total: u32,
    unread: u32,
) -> Result<bool, StorageError> {
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            total: Set(total),
            unread: Set(unread),
            ..Default::default()
        })
        .filter(mailbox::Column::Id.eq(id.get()))
        .filter(
            Condition::any()
                .add(Expr::col(mailbox::Column::Total).is_not(total))
                .add(Expr::col(mailbox::Column::Unread).is_not(unread)),
        )
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn set_status(
    db: &impl ConnectionTrait,
    id: MailboxId,
    status: &MailboxStatus,
) -> Result<bool, StorageError> {
    use mailbox::Column;

    let mod_seq = mod_seq_to_db(status.highest_mod_seq)?;
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            total: Set(status.exists),
            unread: Set(status.unseen),
            status_uid_validity: Set(Some(status.uid_validity)),
            status_uid_next: Set(status.uid_next),
            status_exists: Set(Some(status.exists)),
            status_unseen: Set(Some(status.unseen)),
            status_mod_seq: Set(mod_seq),
            ..Default::default()
        })
        .filter(Column::Id.eq(id.get()))
        .filter(
            Condition::any()
                .add(Expr::col(Column::Total).is_not(status.exists))
                .add(Expr::col(Column::Unread).is_not(status.unseen))
                .add(Expr::col(Column::StatusUidValidity).is_not(status.uid_validity))
                .add(Expr::col(Column::StatusUidNext).is_not(status.uid_next))
                .add(Expr::col(Column::StatusExists).is_not(status.exists))
                .add(Expr::col(Column::StatusUnseen).is_not(status.unseen))
                .add(Expr::col(Column::StatusModSeq).is_not(mod_seq)),
        )
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn reset(
    db: &DatabaseConnection,
    id: MailboxId,
    uid_validity: u32,
) -> Result<Vec<MessageId>, StorageError> {
    use mailbox::Column;

    write(db, |txn| {
        let delete = message::Entity::delete_many()
            .filter(message::Column::MailboxId.eq(id.get()))
            .into_query()
            .returning(Query::returning().column(message::Column::Id))
            .to_owned();
        let deleted = txn
            .query_all(&delete)
            .map_err(backend)?
            .iter()
            .map(|row| {
                row.try_get::<i64>("", "id")
                    .map(MessageId::new)
                    .map_err(backend)
            })
            .collect::<Result<Vec<_>, _>>()?;

        mailbox::Entity::update_many()
            .set(mailbox::ActiveModel {
                uid_validity: Set(Some(uid_validity)),
                status_uid_validity: Set(None),
                status_uid_next: Set(None),
                status_exists: Set(None),
                status_unseen: Set(None),
                status_mod_seq: Set(None),
                ..Default::default()
            })
            .filter(Column::Id.eq(id.get()))
            .filter(
                Condition::any()
                    .add(Expr::col(Column::UidValidity).is_not(uid_validity))
                    .add(Expr::col(Column::StatusUidValidity).is_not_null()),
            )
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted)
    })
}
