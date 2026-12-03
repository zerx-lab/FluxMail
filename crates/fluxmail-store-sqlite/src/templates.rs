//! Message templates: a name and the JSON of a `TemplateDraft`, listed by
//! name.

use fluxmail_engine::StorageError;
use fluxmail_proto::{Template, TemplateDraft, TemplateId};
use sea_orm::sea_query::{Expr, Order};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::{backend, duplicate_or_backend, write};
use crate::entity::template;

fn convert(row: template::Model) -> Result<Template, StorageError> {
    Ok(Template {
        id: TemplateId::new(row.id),
        name: row.name,
        draft: decode(&row.draft)?,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<Template>, StorageError> {
    template::Entity::find()
        .order_by(Expr::cust("name COLLATE NOCASE"), Order::Asc)
        .order_by_asc(template::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: TemplateId,
) -> Result<Option<Template>, StorageError> {
    template::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn insert(
    db: &DatabaseConnection,
    name: &str,
    draft: &TemplateDraft,
) -> Result<Template, StorageError> {
    let draft = encode(draft)?;
    write(db, |txn| {
        let row = template::ActiveModel {
            name: Set(name.to_owned()),
            draft: Set(draft),
            ..Default::default()
        }
        .insert(txn)
        .map_err(duplicate_or_backend)?;
        convert(row)
    })
}

pub(crate) fn update(
    db: &DatabaseConnection,
    id: TemplateId,
    name: &str,
    draft: &TemplateDraft,
) -> Result<Option<Template>, StorageError> {
    let draft = encode(draft)?;
    write(db, |txn| {
        let Some(row) = template::Entity::find_by_id(id.get())
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let mut row: template::ActiveModel = row.into();
        row.name = Set(name.to_owned());
        row.draft = Set(draft);
        let row = row.update(txn).map_err(duplicate_or_backend)?;
        convert(row).map(Some)
    })
}

pub(crate) fn delete(db: &DatabaseConnection, id: TemplateId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let deleted = template::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        Ok(deleted.rows_affected > 0)
    })
}
