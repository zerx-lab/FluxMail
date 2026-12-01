//! A message as lists show it. Its raw bytes live in `message_bodies`, so a
//! list never reads them.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "messages")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique_key = "mailbox_uid")]
    pub mailbox_id: i64,
    #[sea_orm(unique_key = "mailbox_uid")]
    pub uid: u32,
    #[sea_orm(column_type = "Text")]
    pub subject: String,
    /// JSON of the sender, `NULL` when the message names none.
    #[sea_orm(column_type = "Text")]
    pub sender: Option<String>,
    /// JSON array of the recipients.
    #[sea_orm(column_type = "Text")]
    pub recipients: String,
    /// Seconds since the Unix epoch, UTC.
    pub date: i64,
    #[sea_orm(column_type = "Integer")]
    pub seen: bool,
    #[sea_orm(column_type = "Integer")]
    pub flagged: bool,
    #[sea_orm(column_type = "Integer")]
    pub answered: bool,
    #[sea_orm(column_type = "Integer")]
    pub draft: bool,
    pub size: u32,
    /// The flags changed here and have yet to reach the server.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub dirty: bool,
    #[sea_orm(column_type = "Text")]
    pub preview: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::mailbox::Entity",
        from = "Column::MailboxId",
        to = "super::mailbox::Column::Id",
        on_delete = "Cascade"
    )]
    Mailbox,
    #[sea_orm(has_one = "super::message_body::Entity")]
    Body,
}

impl Related<super::mailbox::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Mailbox.def()
    }
}

impl Related<super::message_body::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Body.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
