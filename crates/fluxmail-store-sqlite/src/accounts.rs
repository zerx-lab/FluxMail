//! Account operations of the [`Storage`](fluxmail_engine::Storage) impl.

use fluxmail_engine::StorageError;
use fluxmail_proto::{Account, AccountId, NewAccount, ServerSettings};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set,
    SqlErr,
};

use crate::convert::{self, security_text};
use crate::db::backend;
use crate::entity::account;

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<Account>, StorageError> {
    account::Entity::find()
        .order_by_asc(account::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert::account)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: AccountId,
) -> Result<Option<Account>, StorageError> {
    account::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert::account)
        .transpose()
}

pub(crate) fn insert(db: &impl ConnectionTrait, new: &NewAccount) -> Result<Account, StorageError> {
    let row = account::ActiveModel {
        display_name: Set(new.display_name.clone()),
        address: Set(new.address.as_str().to_owned()),
        ..Default::default()
    }
    .insert(db)
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => StorageError::Duplicate,
        _ => backend(error),
    })?;
    Ok(Account {
        id: AccountId::new(row.id),
        display_name: row.display_name,
        address: new.address.clone(),
        settings: None,
    })
}

pub(crate) fn set_settings(
    db: &impl ConnectionTrait,
    id: AccountId,
    settings: &ServerSettings,
) -> Result<Option<Account>, StorageError> {
    account::Entity::update_many()
        .set(account::ActiveModel {
            incoming_host: Set(Some(settings.incoming.host.clone())),
            incoming_port: Set(Some(settings.incoming.port)),
            incoming_security: Set(Some(security_text(settings.incoming.security).to_owned())),
            outgoing_host: Set(Some(settings.outgoing.host.clone())),
            outgoing_port: Set(Some(settings.outgoing.port)),
            outgoing_security: Set(Some(security_text(settings.outgoing.security).to_owned())),
            username: Set(Some(settings.username.clone())),
            ..Default::default()
        })
        .filter(account::Column::Id.eq(id.get()))
        .exec_with_returning(db)
        .map_err(backend)?
        .into_iter()
        .next()
        .map(convert::account)
        .transpose()
}

pub(crate) fn delete(db: &impl ConnectionTrait, id: AccountId) -> Result<bool, StorageError> {
    let deleted = account::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
