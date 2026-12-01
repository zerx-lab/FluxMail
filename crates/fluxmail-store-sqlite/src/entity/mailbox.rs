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
