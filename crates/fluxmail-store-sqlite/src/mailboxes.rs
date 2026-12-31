//! Mailbox operations of the [`Storage`](fluxmail_engine::Storage) impl.

use std::collections::{BTreeSet, HashMap, HashSet};

use fluxmail_engine::{
    MailboxAccess, MailboxRecord, MailboxStatus, MailboxSwitched, MailboxUpdate, MailboxesReplaced,
    StorageError, StoredMailbox, Uid,
};
use fluxmail_proto::{AccountId, MailboxId, MailboxRole, MessageId, OutboxId, ServerSettings};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, Set,
};

use crate::convert::{Refused, decoded_mailbox, encode, mod_seq_to_db, role_text, stored_mailbox};
use crate::db::{CHUNK, backend, duplicate_or_backend, write};
use crate::entity::{account, mailbox, message, outbox, queued_op};
use crate::{accounts, kept_records, parked};

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: Option<AccountId>,
) -> Result<Vec<StoredMailbox>, StorageError> {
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
) -> Result<Option<StoredMailbox>, StorageError> {
    mailbox::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(decoded_mailbox)
        .transpose()
}

/// The ids of the messages the mailboxes hold; deletes the messages when
/// `delete` is set. Cascades take the rest of what hangs on a message.
fn messages_of(
    db: &impl ConnectionTrait,
    mailboxes: &[i64],
    delete: bool,
) -> Result<Vec<MessageId>, StorageError> {
    let mut ids = Vec::new();
    for chunk in mailboxes.chunks(CHUNK) {
        let filter = message::Column::MailboxId.is_in(chunk.iter().copied());
        let rows = if delete {
            let statement = message::Entity::delete_many()
                .filter(filter)
                .into_query()
                .returning(Query::returning().column(message::Column::Id))
                .to_owned();
            db.query_all(&statement)
                .map_err(backend)?
                .iter()
                .map(|row| row.try_get::<i64>("", "id").map_err(backend))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            message::Entity::find()
                .select_only()
                .column(message::Column::Id)
                .filter(filter)
                .order_by_asc(message::Column::Id)
                .into_tuple::<i64>()
                .all(db)
                .map_err(backend)?
        };
        ids.extend(rows.into_iter().map(MessageId::new));
    }
    Ok(ids)
}

fn differs(row: &mailbox::Model, record: &MailboxRecord, path: &str) -> bool {
    row.path != path
        || row.role != role_text(record.role)
        || row.subscribed != record.subscribed
        || row.selectable != record.selectable
        || row.parent_remote != record.parent_remote
}

/// Makes the account's server mailboxes those of `listing` with the fewest
/// writes: a known mailbox is touched only when something it shows changed.
/// Also returns whether a kept task reminder came back.
pub(crate) fn replace(
    db: &DatabaseConnection,
    account: AccountId,
    listing: &[MailboxRecord],
) -> Result<(MailboxesReplaced, bool), StorageError> {
    write(db, |txn| replace_in(txn, account, listing))
}

/// Stores settings that open another mailbox, and forgets the old one's
/// server mailboxes, messages and queued operations, and the outbox entries
/// `abandoned`. What only this device knows of the messages is parked.
pub(crate) fn switch(
    db: &DatabaseConnection,
    id: AccountId,
    settings: &ServerSettings,
    abandoned: &[OutboxId],
) -> Result<Option<MailboxSwitched>, StorageError> {
    write(db, |txn| {
        let Some((account, identity)) = accounts::set_settings_in(txn, id, settings)? else {
            return Ok(None);
        };
        queued_op::Entity::delete_many()
            .filter(queued_op::Column::AccountId.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        if !abandoned.is_empty() {
            outbox::Entity::delete_many()
                .filter(outbox::Column::Id.is_in(abandoned.iter().map(|entry| entry.get())))
                .exec(txn)
                .map_err(backend)?;
        }
        parked::park(txn, id)?;
        // No mailbox is left for a kept record to move to.
        let removed = replace_in(txn, id, &[])?.0.removed;
        Ok(Some(MailboxSwitched {
            account,
            identity,
            removed,
        }))
    })
}

/// [`replace`], as a part of the transaction `txn`.
fn replace_in(
    txn: &DatabaseTransaction,
    account: AccountId,
    listing: &[MailboxRecord],
) -> Result<(MailboxesReplaced, bool), StorageError> {
    let mut known: HashMap<String, mailbox::Model> = mailbox::Entity::find()
        .filter(mailbox::Column::AccountId.eq(account.get()))
        .filter(mailbox::Column::Local.eq(false))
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
        let row = match known.remove(&record.remote) {
            Some(row) if !differs(&row, record, &path) => row,
            Some(mut row) => {
                mailbox::Entity::update_many()
                    .set(mailbox::ActiveModel {
                        path: Set(path.clone()),
                        role: Set(role_text(record.role).to_owned()),
                        subscribed: Set(record.subscribed),
                        selectable: Set(record.selectable),
                        parent_remote: Set(record.parent_remote.clone()),
                        ..Default::default()
                    })
                    .filter(mailbox::Column::Id.eq(row.id))
                    .exec(txn)
                    .map_err(backend)?;
                row.path = path;
                row.role = role_text(record.role).to_owned();
                row.subscribed = record.subscribed;
                row.selectable = record.selectable;
                row.parent_remote.clone_from(&record.parent_remote);
                changed = true;
                row
            }
            None => {
                changed = true;
                new_row(account, record, &path)
                    .insert(txn)
                    .map_err(backend)?
            }
        };
        stored.push(stored_mailbox(row, record.path.clone(), record.role)?);
    }

    let gone: Vec<i64> = known.values().map(|row| row.id).collect();
    let removed = messages_of(txn, &gone, false)?;
    // A folder renamed or deleted elsewhere: its messages can come back.
    let kept = kept_records::keep(txn, &removed)?;
    for chunk in gone.chunks(CHUNK) {
        mailbox::Entity::delete_many()
            .filter(mailbox::Column::Id.is_in(chunk.iter().copied()))
            .exec(txn)
            .map_err(backend)?;
        changed = true;
    }
    // A deleted label leaves the message where else it is.
    let alarm = kept_records::claim_stored(txn, &kept, &mut BTreeSet::new())?;

    let replaced = MailboxesReplaced {
        stored,
        removed,
        changed,
    };
    Ok((replaced, alarm))
}

fn new_row(account: AccountId, record: &MailboxRecord, path: &str) -> mailbox::ActiveModel {
    mailbox::ActiveModel {
        account_id: Set(account.get()),
        remote: Set(record.remote.clone()),
        path: Set(path.to_owned()),
        role: Set(role_text(record.role).to_owned()),
        subscribed: Set(record.subscribed),
        selectable: Set(record.selectable),
        parent_remote: Set(record.parent_remote.clone()),
        ..Default::default()
    }
}

fn account_exists(db: &impl ConnectionTrait, id: AccountId) -> Result<(), StorageError> {
    let found = account::Entity::find_by_id(id.get())
        .select_only()
        .column(account::Column::Id)
        .into_tuple::<i64>()
        .one(db)
        .map_err(backend)?;
    found
        .map(|_| ())
        .ok_or_else(|| StorageError::backend(Refused("no such account")))
}

pub(crate) fn insert(
    db: &DatabaseConnection,
    account: AccountId,
    record: &MailboxRecord,
) -> Result<StoredMailbox, StorageError> {
    write(db, |txn| {
        account_exists(txn, account)?;
        let path = encode(&record.path)?;
        let row = new_row(account, record, &path)
            .insert(txn)
            .map_err(duplicate_or_backend)?;
        stored_mailbox(row, record.path.clone(), record.role)
    })
}

pub(crate) fn restore(
    db: &DatabaseConnection,
    id: MailboxId,
    account: AccountId,
    record: &MailboxRecord,
    uid_validity: Option<u32>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        account_exists(txn, account)?;
        let taken = mailbox::Entity::find()
            .select_only()
            .column(mailbox::Column::Id)
            .filter(
                Condition::any().add(mailbox::Column::Id.eq(id.get())).add(
                    Condition::all()
                        .add(mailbox::Column::AccountId.eq(account.get()))
                        .add(mailbox::Column::Remote.eq(record.remote.as_str())),
                ),
            )
            .into_tuple::<i64>()
            .one(txn)
            .map_err(backend)?
            .is_some();
        if taken {
            return Ok(false);
        }
        ActiveModelTrait::insert(
            mailbox::ActiveModel {
                id: Set(id.get()),
                uid_validity: Set(uid_validity),
                ..new_row(account, record, &encode(&record.path)?)
            },
            txn,
        )
        .map_err(backend)?;
        Ok(true)
    })
}

pub(crate) fn create_local(
    db: &DatabaseConnection,
    account: AccountId,
    path: Vec<String>,
    role: MailboxRole,
) -> Result<StoredMailbox, StorageError> {
    write(db, |txn| {
        account_exists(txn, account)?;
        let record = MailboxRecord {
            remote: String::new(),
            path: path.clone(),
            role,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        };
        let mut row = ActiveModelTrait::insert(
            mailbox::ActiveModel {
                local: Set(true),
                ..new_row(account, &record, &encode(&path)?)
            },
            txn,
        )
        .map_err(backend)?;
        // The name is the row's own id, known only now.
        row.remote = format!("local:{}", row.id);
        mailbox::Entity::update_many()
            .set(mailbox::ActiveModel {
                remote: Set(row.remote.clone()),
                ..Default::default()
            })
            .filter(mailbox::Column::Id.eq(row.id))
            .exec(txn)
            .map_err(backend)?;
        stored_mailbox(row, path, role)
    })
}

pub(crate) fn update(
    db: &DatabaseConnection,
    id: MailboxId,
    update: &MailboxUpdate,
) -> Result<Option<StoredMailbox>, StorageError> {
    write(db, |txn| {
        let Some(current) = get(txn, id)? else {
            return Ok(None);
        };
        let mut next = current.clone();
        if let Some(remote) = &update.remote {
            next.remote.clone_from(remote);
        }
        if let Some(path) = &update.path {
            next.mailbox.path.clone_from(path);
        }
        if let Some(role) = update.role {
            next.mailbox.role = role;
        }
        if let Some(subscribed) = update.subscribed {
            next.mailbox.subscribed = subscribed;
        }
        if let Some(parent) = &update.parent_remote {
            next.parent_remote.clone_from(parent);
        }
        if next == current {
            return Ok(Some(next));
        }
        mailbox::Entity::update_many()
            .set(mailbox::ActiveModel {
                remote: Set(next.remote.clone()),
                path: Set(encode(&next.mailbox.path)?),
                role: Set(role_text(next.mailbox.role).to_owned()),
                subscribed: Set(next.mailbox.subscribed),
                parent_remote: Set(next.parent_remote.clone()),
                ..Default::default()
            })
            .filter(mailbox::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(duplicate_or_backend)?;
        Ok(Some(next))
    })
}

pub(crate) fn delete(
    db: &DatabaseConnection,
    id: MailboxId,
) -> Result<Option<Vec<MessageId>>, StorageError> {
    write(db, |txn| {
        let removed = messages_of(txn, &[id.get()], false)?;
        let deleted = mailbox::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        Ok((deleted.rows_affected > 0).then_some(removed))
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
    let size = mod_seq_to_db(status.size)?;
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            total: Set(status.exists),
            unread: Set(status.unseen),
            status_uid_validity: Set(Some(status.uid_validity)),
            status_uid_next: Set(status.uid_next),
            status_exists: Set(Some(status.exists)),
            status_unseen: Set(Some(status.unseen)),
            status_mod_seq: Set(mod_seq),
            status_size: Set(size),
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
                .add(Expr::col(Column::StatusModSeq).is_not(mod_seq))
                .add(Expr::col(Column::StatusSize).is_not(size)),
        )
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn initialize_uid_validity(
    db: &impl ConnectionTrait,
    id: MailboxId,
    uid_validity: u32,
) -> Result<bool, StorageError> {
    use mailbox::Column;

    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            uid_validity: Set(Some(uid_validity)),
            ..Default::default()
        })
        .filter(Column::Id.eq(id.get()))
        .filter(Column::UidValidity.is_null())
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
        // The server renumbered the folder: its messages come back.
        kept_records::keep(txn, &messages_of(txn, &[id.get()], false)?)?;
        let deleted = messages_of(txn, &[id.get()], true)?;
        mailbox::Entity::update_many()
            .set(mailbox::ActiveModel {
                uid_validity: Set(Some(uid_validity)),
                status_uid_validity: Set(None),
                status_uid_next: Set(None),
                status_exists: Set(None),
                status_unseen: Set(None),
                status_mod_seq: Set(None),
                status_size: Set(None),
                sync_state: Set(None),
                history_from: Set(None),
                ..Default::default()
            })
            .filter(Column::Id.eq(id.get()))
            .filter(
                Condition::any()
                    .add(Expr::col(Column::UidValidity).is_not(uid_validity))
                    .add(Expr::col(Column::StatusUidValidity).is_not_null())
                    .add(Expr::col(Column::HistoryFrom).is_not_null())
                    .add(Expr::col(Column::SyncState).is_not_null()),
            )
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted)
    })
}

pub(crate) fn clear(
    db: &DatabaseConnection,
    id: MailboxId,
) -> Result<Vec<MessageId>, StorageError> {
    use mailbox::Column;

    write(db, |txn| {
        let deleted = messages_of(txn, &[id.get()], true)?;
        mailbox::Entity::update_many()
            .set(mailbox::ActiveModel {
                sync_state: Set(None),
                ..Default::default()
            })
            .filter(Column::Id.eq(id.get()))
            .filter(Column::SyncState.is_not_null())
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted)
    })
}

pub(crate) fn set_sync_state(
    db: &impl ConnectionTrait,
    id: MailboxId,
    state: Option<&str>,
) -> Result<bool, StorageError> {
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            sync_state: Set(state.map(str::to_owned)),
            ..Default::default()
        })
        .filter(mailbox::Column::Id.eq(id.get()))
        .filter(Expr::col(mailbox::Column::SyncState).is_not(state))
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn set_history_from(
    db: &impl ConnectionTrait,
    id: MailboxId,
    from: Uid,
) -> Result<bool, StorageError> {
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            history_from: Set(Some(from)),
            ..Default::default()
        })
        .filter(mailbox::Column::Id.eq(id.get()))
        .filter(Expr::col(mailbox::Column::HistoryFrom).is_not(from))
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn set_has_older(
    db: &impl ConnectionTrait,
    id: MailboxId,
    has_older: bool,
) -> Result<bool, StorageError> {
    let updated = mailbox::Entity::update_many()
        .set(mailbox::ActiveModel {
            has_older: Set(has_older),
            ..Default::default()
        })
        .filter(mailbox::Column::Id.eq(id.get()))
        .filter(Expr::col(mailbox::Column::HasOlder).is_not(has_older))
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

pub(crate) fn set_access(
    db: &DatabaseConnection,
    account: AccountId,
    access: &[MailboxAccess],
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let named: HashMap<&str, &MailboxAccess> = access
            .iter()
            .map(|entry| (entry.remote.as_str(), entry))
            .collect();
        let rows = mailbox::Entity::find()
            .filter(mailbox::Column::AccountId.eq(account.get()))
            .filter(mailbox::Column::Local.eq(false))
            .all(txn)
            .map_err(backend)?;
        let mut changed = false;
        for row in rows {
            let entry = named.get(row.remote.as_str());
            let shared = entry.is_some_and(|entry| entry.shared);
            let rights = entry
                .and_then(|entry| entry.rights)
                .map(|rights| encode(&rights))
                .transpose()?;
            if row.shared == shared && row.rights == rights {
                continue;
            }
            mailbox::Entity::update_many()
                .set(mailbox::ActiveModel {
                    shared: Set(shared),
                    rights: Set(rights),
                    ..Default::default()
                })
                .filter(mailbox::Column::Id.eq(row.id))
                .exec(txn)
                .map_err(backend)?;
            changed = true;
        }
        Ok(changed)
    })
}
