//! What links a message to others in a conversation: its own Message-ID,
//! the ids its In-Reply-To and References headers name, and the server's
//! thread id. A new message finds its conversation through the
//! `(account_id, link)` index.

use sea_orm::entity::prelude::*;

/// The message's own `Message-ID`.
pub const OWN: i64 = 0;
/// An id in the message's `In-Reply-To` or `References`.
pub const REFERENCED: i64 = 1;
/// The server's conversation id (Gmail `X-GM-THRID`, JMAP `threadId`, Graph
/// `conversationId`).
pub const SERVER_THREAD: i64 = 2;
/// The ordered RFC 5322 In-Reply-To and References lists, encoded as JSON.
pub const ORDERED_HEADERS: i64 = 3;
/// The base subject of a message that names no other (no In-Reply-To or
/// References) and carries no reply marker: a conversation's possible
/// start, which a reply that lost its headers is filed under.
pub const SUBJECT_PLAIN: i64 = 4;
/// The base subject of a message that names no other and carries a reply
/// marker (`Re:`, `Fwd:`, `AW:`...).
pub const SUBJECT_REPLY: i64 = 5;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "message_links")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub kind: i64,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub link: String,
    /// The message's account, so one index answers "which messages of this
    /// account have this link".
    pub account_id: i64,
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
}

impl ActiveModelBehavior for ActiveModel {}
