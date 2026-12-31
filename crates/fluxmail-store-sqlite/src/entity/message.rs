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
    /// Mirrors `message_search.body IS NOT NULL` for cheap scope counts.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub body_indexed: bool,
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
    #[sea_orm(column_type = "Integer")]
    pub has_attachments: Option<bool>,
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
    /// When the message last came back from a snooze, seconds since the Unix
    /// epoch; `NULL` when it never did.
    pub returned_at: Option<i64>,
    /// Outlook's Focused Inbox classification: `1` Focused, `0` Other,
    /// `NULL` for a message that has none.
    #[sea_orm(column_type = "Integer")]
    pub focused: Option<bool>,
    /// The object id an IMAP server with OBJECTID (RFC 8474) gives the
    /// message, the same wherever the server keeps it: sync recognizes a
    /// message moved by another client by it.
    #[sea_orm(column_type = "Text")]
    pub email_id: Option<String>,
    /// When the message reached its mailbox: the server's save date (IMAP
    /// `SAVEDATE`, RFC 8514), else when it received the message, seconds
    /// since the Unix epoch. `NULL` when the server tells neither; searches
    /// by save date then go by `date`.
    pub saved_at: Option<i64>,
    /// When the account's server received the message (IMAP `INTERNALDATE`),
    /// seconds since the Unix epoch; `NULL` when it does not say. A move
    /// leaves it alone: signatures are judged as of it.
    pub arrived_at: Option<i64>,
    /// How urgent the sender calls the message: `-1` low, `1` high, `NULL`
    /// normal.
    #[sea_orm(column_type = "Integer")]
    pub priority: Option<i64>,
    /// `Sensitivity` (RFC 2156): `1` personal, `2` private, `3` company
    /// confidential, `NULL` normal.
    #[sea_orm(column_type = "Integer")]
    pub sensitivity: Option<i64>,
    /// The `List-Id` of the mailing list the message came through.
    #[sea_orm(column_type = "Text")]
    pub list_id: Option<String>,
    /// Advertised route only: 1 one-click candidate, 2 mail, 3 web.
    #[sea_orm(column_type = "Integer")]
    pub unsubscribe_hint: Option<i64>,
    /// Until when the follow-up flag asks the message to be dealt with,
    /// seconds since the Unix epoch; `NULL` when it has no due date.
    #[sea_orm(column_type = "Integer")]
    pub follow_up_due: Option<i64>,
    /// When the follow-up flag was marked complete, seconds since the Unix
    /// epoch; `NULL` while it is not.
    #[sea_orm(column_type = "Integer")]
    pub follow_up_done: Option<i64>,
    /// JSON array of the local tag ids on the message, sorted.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub tags: String,
    /// JSON array of the keywords removed here that the server still has,
    /// sorted.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub removed_keywords: String,
    /// The flags changed here that the server has yet to learn, as bits:
    /// `1` seen, `2` flagged, `4` answered, `8` draft, `16` forwarded, and
    /// `32` when the message was changed before edits were kept.
    #[sea_orm(default_value = 0)]
    pub edited_flags: i64,
    /// JSON array of the keywords added here that the server has yet to
    /// get, sorted.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub added_keywords: String,
    /// Pinned on this device.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub pinned: bool,
    /// Set aside on this device.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub set_aside: bool,
    /// Its conversation is muted: the same on every message of a `thread`.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub muted: bool,
    /// Whether its sender keeps it out of the inbox while it lies there:
    /// `0` no, `1` held, `2` blocked.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub screening: i64,
    /// The part of a split inbox it belongs to (see `categories`).
    #[sea_orm(column_type = "Text", default_value = "primary")]
    pub category: String,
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
