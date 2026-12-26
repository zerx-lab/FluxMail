//! The queue of operations waiting to reach an account's server: durable,
//! and in the order the operations were queued. The payload is the engine's
//! own encoding; storage never reads it.

use fluxmail_engine::{NewOp, OpId, QueuedOp, StorageError};
use fluxmail_proto::AccountId;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::convert::{Refused, op_kind_from_text, op_kind_text};
use crate::db::{backend, exec, write};
use crate::entity::{account, queued_op};

fn convert(row: queued_op::Model) -> Result<QueuedOp, StorageError> {
    Ok(QueuedOp {
        id: OpId(row.id),
        account: AccountId::new(row.account_id),
        kind: op_kind_from_text(&row.kind)?,
        payload: row.payload,
        queued_at: row.queued_at,
        attempts: row.attempts,
        failure: row.failure,
        discarded: row.discarded,
    })
}

pub(crate) fn enqueue(
    db: &DatabaseConnection,
    account: AccountId,
    kind: fluxmail_engine::OpKind,
    payload: Vec<u8>,
    queued_at: i64,
) -> Result<QueuedOp, StorageError> {
    let new = NewOp {
        account,
        kind,
        payload,
        queued_at,
    };
    write(db, |txn| enqueue_within(txn, new))
}

/// [`enqueue`] as part of the caller's transaction.
pub(crate) fn enqueue_within(
    txn: &DatabaseTransaction,
    new: NewOp,
) -> Result<QueuedOp, StorageError> {
    let known = account::Entity::find_by_id(new.account.get())
        .one(txn)
        .map_err(backend)?;
    if known.is_none() {
        return Err(StorageError::backend(Refused("no such account")));
    }
    let row = queued_op::ActiveModel {
        account_id: Set(new.account.get()),
        kind: Set(op_kind_text(new.kind).to_owned()),
        payload: Set(new.payload),
        queued_at: Set(new.queued_at),
        attempts: Set(0),
        failure: Set(None),
        discarded: Set(false),
        mark: Set(None),
        ..Default::default()
    }
    .insert(txn)
    .map_err(backend)?;
    convert(row)
}

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<QueuedOp>, StorageError> {
    queued_op::Entity::find()
        .filter(queued_op::Column::AccountId.eq(account.get()))
        .order_by_asc(queued_op::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn replace_payload(
    db: &impl ConnectionTrait,
    id: OpId,
    payload: Vec<u8>,
) -> Result<bool, StorageError> {
    let changed = exec(
        db,
        "UPDATE queued_ops SET payload = ? WHERE id = ?",
        vec![payload.into(), id.0.into()],
    )?;
    Ok(changed > 0)
}

pub(crate) fn fail(
    db: &impl ConnectionTrait,
    id: OpId,
    failure: &str,
) -> Result<bool, StorageError> {
    let changed = exec(
        db,
        "UPDATE queued_ops SET attempts = attempts + 1, failure = ? WHERE id = ?",
        vec![failure.into(), id.0.into()],
    )?;
    Ok(changed > 0)
}

pub(crate) fn set_mark(
    db: &impl ConnectionTrait,
    id: OpId,
    mark: Vec<u8>,
) -> Result<bool, StorageError> {
    let changed = exec(
        db,
        "UPDATE queued_ops SET mark = ? WHERE id = ?",
        vec![mark.into(), id.0.into()],
    )?;
    Ok(changed > 0)
}

pub(crate) fn mark(db: &impl ConnectionTrait, id: OpId) -> Result<Option<Vec<u8>>, StorageError> {
    Ok(queued_op::Entity::find_by_id(id.0)
        .one(db)
        .map_err(backend)?
        .and_then(|row| row.mark))
}

pub(crate) fn finish(db: &impl ConnectionTrait, id: OpId) -> Result<bool, StorageError> {
    let deleted = queued_op::Entity::delete_by_id(id.0)
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

pub(crate) fn discard(db: &impl ConnectionTrait, id: OpId) -> Result<bool, StorageError> {
    let changed = exec(
        db,
        "UPDATE queued_ops SET discarded = 1 WHERE id = ?",
        vec![id.0.into()],
    )?;
    Ok(changed > 0)
}
