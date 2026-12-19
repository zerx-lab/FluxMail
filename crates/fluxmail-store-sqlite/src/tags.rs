//! Local tags: the tag registry and the per-message tag ids.

use fluxmail_engine::StorageError;
use fluxmail_proto::{KeywordHue, MessageId, MessageSummary, Tag, TagId};
use sea_orm::sea_query::{Expr, ExprTrait, Order};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use crate::convert::{tag_color_from_text, tag_color_text, tags_text};
use crate::db::{backend, duplicate_or_backend, write};
use crate::entity::{message, tag};
use crate::messages::summaries_in_order;

fn convert(row: tag::Model) -> Result<Tag, StorageError> {
    Ok(Tag {
        id: TagId::new(row.id),
        name: row.name,
        color: tag_color_from_text(&row.color)?,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<Tag>, StorageError> {
    tag::Entity::find()
        .order_by(Expr::cust("name COLLATE NOCASE"), Order::Asc)
        .order_by_asc(tag::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn get(db: &impl ConnectionTrait, id: TagId) -> Result<Option<Tag>, StorageError> {
    tag::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn insert(
    db: &DatabaseConnection,
    name: &str,
    color: KeywordHue,
) -> Result<Tag, StorageError> {
    let color = tag_color_text(color)?;
    write(db, |txn| {
        let row = tag::ActiveModel {
            name: Set(name.to_owned()),
            color: Set(color.clone()),
            ..Default::default()
        }
        .insert(txn)
        .map_err(duplicate_or_backend)?;
        convert(row)
    })
}

pub(crate) fn update(
    db: &DatabaseConnection,
    id: TagId,
    name: &str,
    color: KeywordHue,
) -> Result<Option<Tag>, StorageError> {
    let color = tag_color_text(color)?;
    write(db, |txn| {
        let Some(row) = tag::Entity::find_by_id(id.get())
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let mut row: tag::ActiveModel = row.into();
        row.name = Set(name.to_owned());
        row.color = Set(color.clone());
        let row = row.update(txn).map_err(duplicate_or_backend)?;
        convert(row).map(Some)
    })
}

pub(crate) fn delete(db: &DatabaseConnection, id: TagId) -> Result<Option<Tag>, StorageError> {
    write(db, |txn| {
        let Some(row) = tag::Entity::find_by_id(id.get())
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let removed = convert(row)?;
        tag::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        crate::db::exec(
            txn,
            "UPDATE messages
             SET tags = COALESCE((
                 SELECT json_group_array(value) FROM json_each(messages.tags) WHERE value <> ?
             ), '[]')
             WHERE EXISTS (
                 SELECT 1 FROM json_each(messages.tags) WHERE value = ?
             )",
            vec![id.get().into(), id.get().into()],
        )?;
        Ok(Some(removed))
    })
}

pub(crate) fn set_message_tags(
    db: &DatabaseConnection,
    changes: &[(MessageId, Vec<TagId>)],
) -> Result<Vec<MessageSummary>, StorageError> {
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        for (id, tags) in changes {
            let tags = tags_text(tags)?;
            message::Entity::update_many()
                .set(message::ActiveModel {
                    tags: Set(tags.clone()),
                    ..Default::default()
                })
                .filter(message::Column::Id.eq(id.get()))
                .filter(Expr::col(message::Column::Tags).is_not(tags))
                .exec(txn)
                .map_err(backend)?;
        }
        let ids: Vec<i64> = changes.iter().map(|(id, _)| id.get()).collect();
        summaries_in_order(txn, &ids)
    })
}

pub(crate) fn tagged_messages(
    db: &impl ConnectionTrait,
    id: TagId,
) -> Result<Vec<MessageSummary>, StorageError> {
    let rows = crate::messages::summary_select()
        .filter(Expr::cust(format!(
            "EXISTS (SELECT 1 FROM json_each(messages.tags) AS t WHERE t.value = {})",
            id.get()
        )))
        .order_by_asc(message::Column::Id)
        .into_model::<crate::convert::SummaryRow>()
        .all(db)
        .map_err(backend)?;
    rows.into_iter().map(|row| row.into_summary()).collect()
}

pub(crate) fn keyword_messages(
    db: &impl ConnectionTrait,
    keyword: &str,
) -> Result<Vec<MessageSummary>, StorageError> {
    let name = keyword.replace('\'', "''");
    let rows = crate::messages::summary_select()
        .filter(Expr::cust(format!(
            "EXISTS (SELECT 1 FROM json_each(messages.keywords) AS k \
             WHERE lower(k.value) = lower('{name}'))"
        )))
        .order_by_asc(message::Column::Id)
        .into_model::<crate::convert::SummaryRow>()
        .all(db)
        .map_err(backend)?;
    rows.into_iter().map(|row| row.into_summary()).collect()
}
