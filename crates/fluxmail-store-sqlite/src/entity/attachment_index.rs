//! A message's parsing generation, queue position and searchable context.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "attachment_index")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: i64,
    pub account_id: i64,
    pub date: i64,
    #[sea_orm(column_type = "Text")]
    pub copy_key: Option<String>,
    pub generation: i64,
    pub token: i64,
    #[sea_orm(column_type = "Integer")]
    pub pending: bool,
    #[sea_orm(column_type = "Integer")]
    pub listed: bool,
    #[sea_orm(column_type = "Integer")]
    pub legacy_imap: bool,
    #[sea_orm(column_type = "Integer")]
    pub eligible: bool,
    #[sea_orm(column_type = "Integer")]
    pub incomplete: bool,
    #[sea_orm(column_type = "Integer")]
    pub refused: bool,
    #[sea_orm(column_type = "Text")]
    pub context: String,
    pub file_count: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::message::Entity",
        from = "Column::MessageId",
        to = "super::message::Column::Id",
        on_delete = "Cascade"
    )]
    Message,
}

impl ActiveModelBehavior for ActiveModel {}
