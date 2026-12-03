//! An account's junk filter: whether it acts on arriving mail, and how many
//! messages it learned as junk and as not junk. Its token counts are in
//! `junk_tokens`, how each message was learned in `junk_trainings`.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "junk_filters")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub enabled: bool,
    /// Messages learned as junk.
    #[sea_orm(default_value = 0)]
    pub junk_messages: u32,
    /// Messages learned as not junk.
    #[sea_orm(default_value = 0)]
    pub ham_messages: u32,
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
