//! How often a token appeared in the messages an account's junk filter
//! learned as junk and as not junk, each message counting once.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "junk_tokens")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub token: String,
    /// Messages learned as junk that held the token.
    #[sea_orm(default_value = 0)]
    pub junk: u32,
    /// Messages learned as not junk that held the token.
    #[sea_orm(default_value = 0)]
    pub ham: u32,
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
