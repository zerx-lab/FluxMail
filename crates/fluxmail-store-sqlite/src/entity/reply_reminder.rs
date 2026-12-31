//! A reminder to follow up on a sent message nobody answers; it goes with
//! its message.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "reply_reminders")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: i64,
    pub account_id: i64,
    /// When to look for an answer, seconds since the Unix epoch.
    pub due: i64,
    /// The time came and nobody had answered.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub fired: bool,
    /// JSON of explicitly required recipients, absent for any-reply mode.
    #[sea_orm(column_type = "Text")]
    pub required_replies: Option<String>,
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
    #[sea_orm(
        belongs_to = "super::account::Entity",
        from = "Column::AccountId",
        to = "super::account::Column::Id",
        on_delete = "Cascade"
    )]
    Account,
}

impl ActiveModelBehavior for ActiveModel {}
