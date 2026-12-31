//! The task, expense and unsubscribe request of a message that sync dropped,
//! kept until it is stored again: a server that renumbers a mailbox or a
//! move by another client drops a message before its new copy arrives.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "kept_records")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub account_id: i64,
    /// The JMAP mailbox open when the copy disappeared; NULL for ordinary
    /// accounts.
    #[sea_orm(column_type = "Text", nullable)]
    pub opened: Option<String>,
    /// The Message-ID. With the sender and the date it names the message.
    #[sea_orm(column_type = "Text")]
    pub link: String,
    /// The sender's address in lower case; empty without one.
    #[sea_orm(column_type = "Text")]
    pub sender: String,
    pub date: i64,
    #[sea_orm(column_type = "Text", nullable)]
    pub record: Option<String>,
    pub unsubscribe_requested_at: Option<i64>,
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
