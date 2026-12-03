//! How identities sign their outgoing mail (DKIM): the setup of each, and
//! the record that publishes its key.

use fluxmail_engine::{DkimSetup, StorageError};
use fluxmail_proto::{AccountId, IdentityId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, JoinType,
    QueryFilter, QueryOrder, QuerySelect, RelationTrait, Set,
};

use crate::convert::{decode, encode};
use crate::db::{backend, write};
use crate::entity::{dkim_key, identity};

fn convert(row: dkim_key::Model) -> Result<DkimSetup, StorageError> {
    Ok(DkimSetup {
        identity: IdentityId::new(row.identity_id),
        domain: row.domain,
        selector: row.selector,
        algorithm: decode(&row.algorithm)?,
        record: row.record,
    })
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    identity: IdentityId,
) -> Result<Option<DkimSetup>, StorageError> {
    dkim_key::Entity::find_by_id(identity.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<DkimSetup>, StorageError> {
    dkim_key::Entity::find()
        .join(JoinType::InnerJoin, dkim_key::Relation::Identity.def())
        .filter(identity::Column::AccountId.eq(account.get()))
        .order_by_asc(dkim_key::Column::IdentityId)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn put(db: &DatabaseConnection, setup: &DkimSetup) -> Result<bool, StorageError> {
    write(db, |txn| {
        let known = identity::Entity::find_by_id(setup.identity.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Ok(false);
        }
        match get(txn, setup.identity)? {
            Some(held) if held == *setup => {}
            held => {
                let row = dkim_key::ActiveModel {
                    identity_id: Set(setup.identity.get()),
                    domain: Set(setup.domain.clone()),
                    selector: Set(setup.selector.clone()),
                    algorithm: Set(encode(&setup.algorithm)?),
                    record: Set(setup.record.clone()),
                };
                if held.is_some() {
                    dkim_key::Entity::update_many()
                        .set(row)
                        .filter(dkim_key::Column::IdentityId.eq(setup.identity.get()))
                        .exec(txn)
                        .map_err(backend)?;
                } else {
                    row.insert(txn).map_err(backend)?;
                }
            }
        }
        Ok(true)
    })
}

pub(crate) fn delete(
    db: &impl ConnectionTrait,
    identity: IdentityId,
) -> Result<bool, StorageError> {
    let deleted = dkim_key::Entity::delete_by_id(identity.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
