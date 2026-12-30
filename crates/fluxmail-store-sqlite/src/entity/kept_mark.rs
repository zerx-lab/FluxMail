//! The marks of a message that was dropped, kept until it is stored again:
//! a server that renumbers a mailbox (UIDVALIDITY) or a move by another
//! client drops a message and brings it back under another id. The trigger
//! `messages_keep_marks` writes the rows.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "kept_marks")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub account_id: i64,
    /// The JMAP mailbox open when the copy disappeared. NULL for ordinary
    /// accounts and legacy marks that cannot be attributed to a delegate.
    #[sea_orm(column_type = "Text", nullable)]
    pub opened: Option<String>,
    /// The Message-ID. With the sender and the date it names the message.
    #[sea_orm(column_type = "Text")]
    pub link: String,
    /// The sender's address in lower case; empty without one.
    #[sea_orm(column_type = "Text")]
    pub sender: String,
    pub date: i64,
    /// The conversation it was in, renamed with it. Message ids, which name
    /// conversations, are never given twice.
    pub thread: i64,
    #[sea_orm(column_type = "Integer")]
    pub pinned: bool,
    #[sea_orm(column_type = "Integer")]
    pub set_aside: bool,
    #[sea_orm(column_type = "Integer")]
    pub muted: bool,
    #[sea_orm(column_type = "Integer")]
    pub screening: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
