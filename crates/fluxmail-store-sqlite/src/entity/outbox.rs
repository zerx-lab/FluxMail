//! A message waiting to be sent or stored as a draft, with the raw MIME
//! message it will go out as.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "outbox")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// The client's compose window id.
    pub compose: i64,
    pub account_id: i64,
    /// JSON of `OutboxKind`.
    #[sea_orm(column_type = "Text")]
    pub kind: String,
    #[sea_orm(column_type = "Text")]
    pub subject: String,
    /// JSON array of the recipients, for display.
    #[sea_orm(column_type = "Text")]
    pub recipients: String,
    /// JSON of the SMTP envelope; see `convert::EnvelopeRow`.
    #[sea_orm(column_type = "Text")]
    pub envelope: String,
    pub replaces: Option<i64>,
    pub reply_of: Option<i64>,
    pub forward_of: Option<i64>,
    pub queued_at: i64,
    /// JSON of `OutboxState`.
    #[sea_orm(column_type = "Text")]
    pub state: String,
    #[sea_orm(default_value = 0)]
    pub attempts: u32,
    #[sea_orm(column_type = "Blob")]
    pub raw: Vec<u8>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::account::Entity",
        from = "Column::AccountId",
        to = "super::account::Column::Id",
        on_delete = "Cascade"
    )]
    Account,
}

impl ActiveModelBehavior for ActiveModel {}
