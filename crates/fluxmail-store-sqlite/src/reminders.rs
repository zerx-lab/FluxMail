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

pub(crate) fn put(db: &DatabaseConnection, reminder: &ReplyReminder) -> Result<(), StorageError> {
    write(db, |txn| {
        reminder_table::Entity::insert(reminder_table::ActiveModel {
            message_id: Set(reminder.message.get()),
            account_id: Set(reminder.account.get()),
            due: Set(reminder.due),
            fired: Set(reminder.fired),
        })
        .on_conflict(
            OnConflict::column(reminder_table::Column::MessageId)
                .update_columns([
                    reminder_table::Column::AccountId,
                    reminder_table::Column::Due,
                    reminder_table::Column::Fired,
                ])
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
