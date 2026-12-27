//! The files of a message that is only on the server, in MIME order.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "attachment_archive_files")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub archive_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub ordinal: i64,
    #[sea_orm(column_type = "Text")]
    pub part: String,
    #[sea_orm(column_type = "Text")]
    pub name: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub mime_type: String,
    pub size: i64,
    pub category: i64,
    #[sea_orm(column_type = "Text")]
    pub search: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::attachment_archive::Entity",
        from = "Column::ArchiveId",
        to = "super::attachment_archive::Column::Id",
        on_delete = "Cascade"
    )]
    Archive,
}

impl ActiveModelBehavior for ActiveModel {}
