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
    /// The flags or keywords changed here and have yet to reach the server.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub dirty: bool,
    #[sea_orm(column_type = "Text")]
    pub preview: Option<String>,
    /// The conversation: the lowest id among the messages linked together
    /// and the threads merged into it (see `threads`).
    #[sea_orm(default_value = 0)]
    pub thread: i64,
    /// JSON array of the Cc recipients.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub cc: String,
    /// JSON array of the keywords other than the system flags, sorted.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub keywords: String,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub forwarded: bool,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub has_attachments: bool,
    /// The string id a JMAP, Graph or POP3 server names the message by;
    /// unique within the mailbox (a partial unique index of the steps).
    #[sea_orm(column_type = "Text")]
    pub remote_id: Option<String>,
    /// Moved or copied here before the server answered: see
    /// `Storage::relocate_messages`.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub pending: bool,
    /// Until when the message is snoozed, seconds since the Unix epoch: lists
    /// leave it out until then. `NULL` when it is not snoozed.
    pub snoozed_until: Option<i64>,
    /// Outlook's Focused Inbox classification: `1` Focused, `0` Other,
    /// `NULL` for a message that has none.
    #[sea_orm(column_type = "Integer")]
    pub focused: Option<bool>,
    /// The object id an IMAP server with OBJECTID (RFC 8474) gives the
    /// message, the same wherever the server keeps it: sync recognizes a
    /// message moved by another client by it.
    #[sea_orm(column_type = "Text")]
    pub email_id: Option<String>,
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
