//! Parsed MIME order and metadata, excluding the mutable decoded-part cache.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "attachment_files")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub ordinal: i64,
    #[sea_orm(column_type = "Text")]
    pub part: String,
    #[sea_orm(column_type = "Text")]
    pub name: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub mime_type: String,
    pub size: i64,
    #[sea_orm(column_type = "Text")]
    pub content_id: Option<String>,
    #[sea_orm(column_type = "Integer")]
    pub inline: bool,
    #[sea_orm(column_type = "Integer")]
    pub local: bool,
    pub category: i64,
    #[sea_orm(column_type = "Text")]
    pub search: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::attachment_index::Entity",
        from = "Column::MessageId",
        to = "super::attachment_index::Column::MessageId",
        on_delete = "Cascade"
    )]
    Index,
}

impl ActiveModelBehavior for ActiveModel {}
