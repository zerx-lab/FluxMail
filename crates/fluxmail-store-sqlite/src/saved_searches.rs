//! Saved searches: a name and the JSON of a `Search`, listed by name.

use fluxmail_engine::StorageError;
use fluxmail_proto::{SavedSearch, SavedSearchId, Search};
use sea_orm::sea_query::{Expr, Order};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::{backend, duplicate_or_backend, write};
use crate::entity::saved_search;

fn convert(row: saved_search::Model) -> Result<SavedSearch, StorageError> {
    Ok(SavedSearch {
        id: SavedSearchId::new(row.id),
        name: row.name,
        search: decode(&row.search)?,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<SavedSearch>, StorageError> {
    saved_search::Entity::find()
        .order_by(Expr::cust("name COLLATE NOCASE"), Order::Asc)
        .order_by_asc(saved_search::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn insert(
    db: &DatabaseConnection,
    name: &str,
    search: &Search,
) -> Result<SavedSearch, StorageError> {
    let search = encode(search)?;
    write(db, |txn| {
        let row = saved_search::ActiveModel {
            name: Set(name.to_owned()),
            search: Set(search),
            ..Default::default()
        }
        .insert(txn)
        .map_err(duplicate_or_backend)?;
        convert(row)
    })
}

pub(crate) fn update(
    db: &DatabaseConnection,
    id: SavedSearchId,
    name: &str,
    search: &Search,
) -> Result<Option<SavedSearch>, StorageError> {
    let search = encode(search)?;
    write(db, |txn| {
        let Some(row) = saved_search::Entity::find_by_id(id.get())
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let mut row: saved_search::ActiveModel = row.into();
        row.name = Set(name.to_owned());
        row.search = Set(search);
        let row = row.update(txn).map_err(duplicate_or_backend)?;
        convert(row).map(Some)
    })
}

pub(crate) fn delete(db: &DatabaseConnection, id: SavedSearchId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let deleted = saved_search::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted.rows_affected > 0)
    })
}
