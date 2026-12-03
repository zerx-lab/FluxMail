//! The keyserver list and the key publications of the
//! [`Storage`](fluxmail_engine::Storage) impl.

use fluxmail_engine::StorageError;
use fluxmail_proto::{KeyId, KeyPublication, Keyserver};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};

use crate::convert::{Refused, decode, encode};
use crate::db::{backend, write};
use crate::entity::{key, key_publication, key_setting};

/// The only row of `key_settings`.
const SETTINGS_ROW: i64 = 1;

pub(crate) fn keyservers(
    db: &impl ConnectionTrait,
) -> Result<Option<Vec<Keyserver>>, StorageError> {
    key_setting::Entity::find_by_id(SETTINGS_ROW)
        .one(db)
        .map_err(backend)?
        .map(|row| decode(&row.keyservers))
        .transpose()
}

pub(crate) fn set_keyservers(
    db: &DatabaseConnection,
    servers: &[Keyserver],
) -> Result<(), StorageError> {
    let keyservers = encode(&servers)?;
    key_setting::Entity::insert(key_setting::ActiveModel {
        id: Set(SETTINGS_ROW),
        keyservers: Set(keyservers),
    })
    .on_conflict(
        OnConflict::column(key_setting::Column::Id)
            .update_column(key_setting::Column::Keyservers)
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<KeyPublication>, StorageError> {
    key_publication::Entity::find()
        .order_by_asc(key_publication::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| {
            Ok(KeyPublication {
                key: KeyId::new(row.key_id),
                target: decode(&row.target)?,
                state: decode(&row.state)?,
                updated: row.updated,
            })
        })
        .collect()
}

pub(crate) fn put(
    db: &DatabaseConnection,
    publication: &KeyPublication,
) -> Result<(), StorageError> {
    let target = encode(&publication.target)?;
    let state = encode(&publication.state)?;
    write(db, |txn| {
        if key::Entity::find_by_id(publication.key.get())
            .one(txn)
            .map_err(backend)?
            .is_none()
        {
            return Err(StorageError::backend(Refused("no such key")));
        }
        key_publication::Entity::insert(key_publication::ActiveModel {
            key_id: Set(publication.key.get()),
            target: Set(target),
            state: Set(state),
            updated: Set(publication.updated),
            ..Default::default()
        })
        .on_conflict(
            OnConflict::columns([
                key_publication::Column::KeyId,
                key_publication::Column::Target,
            ])
            .update_columns([
                key_publication::Column::State,
                key_publication::Column::Updated,
            ])
            .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(())
    })
}
