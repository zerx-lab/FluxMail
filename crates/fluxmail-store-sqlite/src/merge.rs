//! The outbox id is monotonic. Keep the small local merge record after
//! filing the sent copy, but delete it with its account.
use fluxmail_engine::{NewMerge, StorageError};
use fluxmail_proto::{
    AccountId, MergeDelivery, MergeHistory, MergeStatus, OutboxId, OutboxItem, Report,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Select, Set,
};

use crate::convert::{Refused, decode, encode};
use crate::db::{backend, write};
use crate::entity::merge_delivery::{ActiveModel, Column, Entity};

pub(crate) fn insert(
    db: &impl ConnectionTrait,
    merge: NewMerge,
    item: &OutboxItem,
) -> Result<(), StorageError> {
    let delivery = merge
        .delivery(item)
        .ok_or_else(|| StorageError::backend(Refused("invalid merge recipient")))?;
    Entity::insert(ActiveModel {
        id: Set(item.id.get()),
        account_id: Set(item.account.get()),
        mailbox: Set(merge.mailbox),
        batch: Set(merge.first.unwrap_or(item.id).get()),
        message_id: Set(merge.message_id),
        delivery: Set(encode(&delivery)?),
    })
    .exec(db)
    .map_err(backend)?;
    Ok(())
}

fn scoped(account: AccountId, mailbox: &str) -> Select<Entity> {
    Entity::find()
        .filter(Column::AccountId.eq(account.get()))
        .filter(Column::Mailbox.eq(mailbox))
}

pub(crate) fn history(
    db: &DatabaseConnection,
    account: AccountId,
    mailbox: &str,
    before: Option<OutboxId>,
) -> Result<Option<MergeHistory>, StorageError> {
    let mut batches = scoped(account, mailbox)
        .select_only()
        .column(Column::Batch)
        .distinct()
        .order_by_desc(Column::Batch)
        .limit(2);
    if let Some(id) = before {
        batches = batches.filter(Column::Batch.lt(id.get()));
    }
    let ids = batches.into_tuple::<i64>().all(db).map_err(backend)?;
    let Some(batch) = ids.first().copied() else {
        return Ok(None);
    };
    let rows = scoped(account, mailbox)
        .filter(Column::Batch.eq(batch))
        .order_by_asc(Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| decode(&row.delivery))
        .collect::<Result<Vec<MergeDelivery>, StorageError>>()?;
    Ok(Some(MergeHistory {
        batch: OutboxId::new(batch),
        rows,
        has_older: ids.len() > 1,
    }))
}

fn save(db: &impl ConnectionTrait, row: &MergeDelivery) -> Result<(), StorageError> {
    Entity::update_many()
        .set(ActiveModel {
            delivery: Set(encode(row)?),
            ..Default::default()
        })
        .filter(Column::Id.eq(row.id.get()))
        .exec(db)
        .map_err(backend)?;
    Ok(())
}

pub(crate) fn finish(
    db: &DatabaseConnection,
    id: OutboxId,
    status: MergeStatus,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        if status == MergeStatus::Sent {
            crate::outbox::remember_direct_reply(txn, id)?;
        }
        if !crate::outbox::delete(txn, id)? {
            return Ok(false);
        }
        if let Some(stored) = Entity::find_by_id(id.get()).one(txn).map_err(backend)? {
            let mut row: MergeDelivery = decode(&stored.delivery)?;
            row.status = status;
            save(txn, &row)?;
        }
        Ok(true)
    })
}

pub(crate) fn confirm(
    db: &DatabaseConnection,
    account: AccountId,
    mailbox: &str,
    id: OutboxId,
    previous: Option<i64>,
    confirmed_at: Option<i64>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let Some(stored) = scoped(account, mailbox)
            .filter(Column::Id.eq(id.get()))
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(false);
        };
        let mut row: MergeDelivery = decode(&stored.delivery)?;
        if row.confirmed_at != previous {
            return Ok(false);
        }
        row.confirmed_at = confirmed_at;
        save(txn, &row)?;
        Ok(true)
    })
}

pub(crate) fn notice(
    db: &impl ConnectionTrait,
    account: AccountId,
    report: &Report,
) -> Result<(), StorageError> {
    let Some(id) = report.original_message_id.as_deref() else {
        return Ok(());
    };
    let Some(owner) = crate::accounts::get(db, account)? else {
        return Ok(());
    };
    let opened = crate::parked::opened(db, account)?;
    let Some(mailbox) = fluxmail_engine::mailbox_evidence_key(&owner, opened.as_deref()) else {
        return Ok(());
    };
    let records = scoped(account, &mailbox)
        .filter(Column::MessageId.eq(id))
        .all(db)
        .map_err(backend)?;
    for stored in records {
        let mut row: MergeDelivery = decode(&stored.delivery)?;
        if NewMerge::apply_report(&mut row, &stored.message_id, report) {
            save(db, &row)?;
        }
    }
    Ok(())
}
