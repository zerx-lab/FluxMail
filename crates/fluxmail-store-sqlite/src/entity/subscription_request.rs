//! Last successful one-click request per list, independent of how long
//! any particular issue is kept. Never stores the request URL.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "subscription_requests")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    /// As in accounts.opened_mailbox, empty for an unshared account.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub opened: String,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub sender: String,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub list_id: String,
    pub requested_at: i64,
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
