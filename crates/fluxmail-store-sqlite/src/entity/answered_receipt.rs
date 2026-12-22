//! A request for a read receipt that was answered or dismissed. The row
//! names the message, not its stored copy, so it outlasts both the keywords
//! a server overwrites and the ids a server renumbers.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "answered_receipts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    /// The Message-ID; empty without one.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub link: String,
    /// The sender's address in lower case; empty without one.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub sender: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub date: i64,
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

impl Related<super::account::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Account.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
