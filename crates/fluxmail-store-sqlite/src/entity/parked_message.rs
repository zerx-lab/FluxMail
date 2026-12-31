//! What only this device knows of a message whose account switched to
//! another mailbox, kept until the account opens the old one again and the
//! message is stored again, including local records and one-click history.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "parked_messages")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub account_id: i64,
    /// The mailbox the message is in, as `accounts.opened_mailbox` names it.
    #[sea_orm(column_type = "Text")]
    pub opened: String,
    /// The server's id of the folder it was in.
    #[sea_orm(column_type = "Text")]
    pub folder: String,
    #[sea_orm(column_type = "Text")]
    pub remote_id: Option<String>,
    /// The Message-ID.
    #[sea_orm(column_type = "Text")]
    pub link: Option<String>,
    /// The sender's address in lower case; empty without one.
    #[sea_orm(column_type = "Text")]
    pub sender: String,
    pub date: i64,
    pub snoozed_until: Option<i64>,
    /// When it last came back from a snooze.
    pub returned_at: Option<i64>,
    /// The ids of its tags, JSON.
    #[sea_orm(column_type = "Text")]
    pub tags: String,
    /// When its reply reminder is due; `NULL` without one.
    pub reminder_due: Option<i64>,
    #[sea_orm(column_type = "Integer")]
    pub reminder_fired: bool,
    #[sea_orm(column_type = "Text")]
    pub required_replies: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub record: Option<String>,
    pub unsubscribe_requested_at: Option<i64>,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub pinned: bool,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub set_aside: bool,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub muted: bool,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub screening: i64,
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
