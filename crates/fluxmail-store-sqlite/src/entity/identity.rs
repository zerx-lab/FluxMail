//! A name and address an account sends as. A partial unique index of the
//! steps keeps one default per account.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "identities")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique_key = "account_remote")]
    pub account_id: i64,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text")]
    pub address: String,
    #[sea_orm(column_type = "Text")]
    pub reply_to: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub signature: String,
    #[sea_orm(column_type = "Text")]
    pub signature_html: Option<String>,
    #[sea_orm(column_type = "Integer")]
    pub is_default: bool,
    #[sea_orm(column_type = "Text", unique_key = "account_remote")]
    pub remote_id: Option<String>,
    /// Where the signature goes in a message that quotes another: `0` below
    /// the quote, `1` above it.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub signature_position: i64,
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
