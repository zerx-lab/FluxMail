//! A folder of an account, with what the last sync learned of it.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "mailboxes")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique_key = "account_remote")]
    pub account_id: i64,
    /// The server's name for it, as sent back to the server.
    #[sea_orm(column_type = "Text", unique_key = "account_remote")]
    pub remote: String,
    /// JSON array of the display path, outermost first.
    #[sea_orm(column_type = "Text")]
    pub path: String,
    /// The text of `MailboxRole`; see `convert::role_text`.
    #[sea_orm(column_type = "Text")]
    pub role: String,
    #[sea_orm(default_value = 0)]
    pub total: u32,
    #[sea_orm(default_value = 0)]
    pub unread: u32,
    /// The UIDVALIDITY the stored messages were numbered under.
    pub uid_validity: Option<u32>,
    /// What the server last reported (`MailboxStatus`). All five are `NULL`
    /// before the first sync and after a reset; `status_exists` and
    /// `status_unseen` are set with `status_uid_validity` (a `CHECK`).
    pub status_uid_validity: Option<u32>,
    pub status_uid_next: Option<u32>,
    pub status_exists: Option<u32>,
    pub status_unseen: Option<u32>,
    /// HIGHESTMODSEQ. SeaORM's rusqlite driver cannot read a `u64`; the value
    /// is below 2^63 (RFC 7162), which `convert::mod_seq_to_db` checks.
    pub status_mod_seq: Option<i64>,
    /// `SIZE` (RFC 8438): the bytes of the mailbox's messages when the
    /// status was last reported; `NULL` when the server does not tell. Stored
    /// like `status_mod_seq`, checked by `convert::mod_seq_to_db`.
    pub status_size: Option<i64>,
    /// The person subscribes to it. Folders of protocols without
    /// subscriptions are all subscribed.
    #[sea_orm(column_type = "Integer", default_value = 1)]
    pub subscribed: bool,
    /// It can hold messages (not IMAP `\Noselect`).
    #[sea_orm(column_type = "Integer", default_value = 1)]
    pub selectable: bool,
    /// It exists on this device only: no server has it.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub local: bool,
    /// The parent's `remote`, for servers that organize folders by id.
    #[sea_orm(column_type = "Text")]
    pub parent_remote: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub color: Option<String>,
    /// Where the mailbox's delta sync stands (JMAP, Graph).
    #[sea_orm(column_type = "Text")]
    pub sync_state: Option<String>,
    /// The server holds messages older than the oldest stored one.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub has_older: bool,
    /// Every message the server had from this uid up to `status_uid_next`
    /// was read (IMAP); `NULL` before the first complete sync.
    pub history_from: Option<u32>,
    /// It lies in another user's or a shared namespace (IMAP, RFC 2342).
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub shared: bool,
    /// JSON of what the account may do in it (`MailboxRights`, from IMAP's
    /// `MYRIGHTS`); `NULL` when the server did not say.
    #[sea_orm(column_type = "Text")]
    pub rights: Option<String>,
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
    #[sea_orm(has_many = "super::message::Entity")]
    Message,
}

impl Related<super::account::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Account.def()
    }
}

impl Related<super::message::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Message.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
