//! What was last found of each sender domain's brand logo (the sender
//! logos of the [`Storage`](fluxmail_engine::Storage) impl).

use fluxmail_engine::{SenderLogoRecord, StorageError};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};

use crate::convert::{decode, encode};
use crate::db::backend;
use crate::entity::sender_logo;

fn record(row: sender_logo::Model) -> Result<SenderLogoRecord, StorageError> {
    Ok(SenderLogoRecord {
        logo: row.logo.as_deref().map(decode).transpose()?,
        domain: row.domain,
        checked_at: row.checked_at,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<SenderLogoRecord>, StorageError> {
    sender_logo::Entity::find()
        .order_by_asc(sender_logo::Column::Domain)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(record)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    domain: &str,
) -> Result<Option<SenderLogoRecord>, StorageError> {
    sender_logo::Entity::find_by_id(domain.to_owned())
        .one(db)
        .map_err(backend)?
        .map(record)
        .transpose()
}

pub(crate) fn put(db: &DatabaseConnection, record: &SenderLogoRecord) -> Result<(), StorageError> {
    let logo = record.logo.as_ref().map(encode).transpose()?;
    sender_logo::Entity::insert(sender_logo::ActiveModel {
        domain: Set(record.domain.clone()),
        logo: Set(logo),
        checked_at: Set(record.checked_at),
    })
    .on_conflict(
        OnConflict::column(sender_logo::Column::Domain)
            .update_columns([sender_logo::Column::Logo, sender_logo::Column::CheckedAt])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}
