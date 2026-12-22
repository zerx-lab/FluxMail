//! An operation waiting to reach an account's server. `id` orders the
//! queue; `payload` is the engine's own encoding, never read here.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "queued_ops")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub account_id: i64,
    /// The text of `OpKind`; see `convert::op_kind_text`.
    #[sea_orm(column_type = "Text")]
    pub kind: String,
    #[sea_orm(column_type = "Blob")]
    pub payload: Vec<u8>,
    /// Seconds since the Unix epoch.
    pub queued_at: i64,
    /// How many attempts failed so far.
    #[sea_orm(default_value = 0)]
    pub attempts: u32,
    /// Why the last attempt failed.
    #[sea_orm(column_type = "Text")]
    pub failure: Option<String>,
    /// The person gave the operation up: the driver takes it back instead
    /// of sending it.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub discarded: bool,
    /// What tells whether an unanswered attempt was carried out, in the
    /// engine's own encoding.
    #[sea_orm(column_type = "Blob")]
    pub mark: Option<Vec<u8>>,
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
