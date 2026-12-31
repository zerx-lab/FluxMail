//! Reply reminders: one row per sent message to follow up on. A reminder
//! goes with its message (and with its account).

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, MessageId, ReplyReminder};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::db::{CHUNK, backend, write};
use crate::entity::reply_reminder as reminder_table;

fn convert(row: reminder_table::Model) -> ReplyReminder {
    ReplyReminder {
        message: MessageId::new(row.message_id),
        account: AccountId::new(row.account_id),
        due: row.due,
        fired: row.fired,
    }
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<ReplyReminder>, StorageError> {
    Ok(reminder_table::Entity::find()
        .order_by_asc(reminder_table::Column::Due)
        .order_by_asc(reminder_table::Column::MessageId)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect())
}

pub(crate) fn required(
    db: &DatabaseConnection,
    message: MessageId,
) -> Result<Vec<String>, StorageError> {
    let row = reminder_table::Entity::find_by_id(message.get())
        .one(db)
        .map_err(backend)?;
    row.and_then(|r| r.required_replies)
        .map_or_else(|| Ok(Vec::new()), |data| crate::convert::decode(&data))
}

pub(crate) fn put(
    db: &DatabaseConnection,
    reminder: &ReplyReminder,
    required: Option<&[String]>,
) -> Result<(), StorageError> {
    let mut columns = vec![
        reminder_table::Column::AccountId,
        reminder_table::Column::Due,
        reminder_table::Column::Fired,
    ];
    if required.is_some() {
        columns.push(reminder_table::Column::RequiredReplies);
    }
    let addresses = required
        .filter(|v| !v.is_empty())
        .map(|v| crate::convert::encode(&v))
        .transpose()?;
    write(db, |txn| {
        reminder_table::Entity::insert(reminder_table::ActiveModel {
            message_id: Set(reminder.message.get()),
            account_id: Set(reminder.account.get()),
            due: Set(reminder.due),
            fired: Set(reminder.fired),
            required_replies: Set(addresses),
        })
        .on_conflict(
            OnConflict::column(reminder_table::Column::MessageId)
                .update_columns(columns)
                .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(())
    })
}

pub(crate) fn delete(db: &DatabaseConnection, message: MessageId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let deleted = reminder_table::Entity::delete_by_id(message.get())
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted.rows_affected > 0)
    })
}

pub(crate) fn among(
    db: &impl ConnectionTrait,
    messages: &[MessageId],
) -> Result<Vec<MessageId>, StorageError> {
    let mut found = Vec::new();
    for chunk in messages.chunks(CHUNK) {
        let rows = reminder_table::Entity::find()
            .filter(reminder_table::Column::MessageId.is_in(chunk.iter().map(|id| id.get())))
            .all(db)
            .map_err(backend)?;
        found.extend(rows.into_iter().map(|row| MessageId::new(row.message_id)));
    }
    Ok(found)
}
