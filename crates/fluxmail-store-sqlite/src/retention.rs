//! Retention policies: one row per mailbox that keeps itself tidy. A policy
//! goes with its mailbox.

use fluxmail_engine::StorageError;
use fluxmail_proto::{MailboxId, RetentionAction, RetentionPolicy};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};

use crate::convert::Unrecognized;
use crate::db::{backend, write};
use crate::entity::retention_policy::{self as policy_table, ARCHIVE, DELETE, TRASH};

fn action_text(action: RetentionAction) -> &'static str {
    match action {
        RetentionAction::Archive => ARCHIVE,
        RetentionAction::Trash => TRASH,
        RetentionAction::Delete => DELETE,
    }
}

fn convert(row: policy_table::Model) -> Result<RetentionPolicy, StorageError> {
    let action = match row.action.as_str() {
        ARCHIVE => RetentionAction::Archive,
        TRASH => RetentionAction::Trash,
        DELETE => RetentionAction::Delete,
        value => {
            return Err(StorageError::backend(Unrecognized {
                what: "retention action",
                value: value.to_owned(),
            }));
        }
    };
    Ok(RetentionPolicy {
        mailbox: MailboxId::new(row.mailbox_id),
        older_than_days: u32::try_from(row.older_than_days).map_err(StorageError::backend)?,
        action,
        archive: row.archive_id.map(MailboxId::new),
        only_read: row.only_read,
        skip_flagged: row.skip_flagged,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<RetentionPolicy>, StorageError> {
    policy_table::Entity::find()
        .order_by_asc(policy_table::Column::MailboxId)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn put(db: &DatabaseConnection, policy: &RetentionPolicy) -> Result<(), StorageError> {
    write(db, |txn| {
        policy_table::Entity::insert(policy_table::ActiveModel {
            mailbox_id: Set(policy.mailbox.get()),
            older_than_days: Set(i64::from(policy.older_than_days)),
            action: Set(action_text(policy.action).to_owned()),
            only_read: Set(policy.only_read),
            skip_flagged: Set(policy.skip_flagged),
            archive_id: Set(policy.archive.map(MailboxId::get)),
        })
        .on_conflict(
            OnConflict::column(policy_table::Column::MailboxId)
                .update_columns([
                    policy_table::Column::OlderThanDays,
                    policy_table::Column::Action,
                    policy_table::Column::OnlyRead,
                    policy_table::Column::SkipFlagged,
                    policy_table::Column::ArchiveId,
                ])
                .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(())
    })
}

pub(crate) fn delete(db: &DatabaseConnection, mailbox: MailboxId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let deleted = policy_table::Entity::delete_by_id(mailbox.get())
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted.rows_affected > 0)
    })
}
