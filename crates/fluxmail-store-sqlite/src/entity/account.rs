//! An account and, once configured, its server settings: the JSON of
//! `ServerSettings`, `NULL` until then.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "accounts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text")]
    pub display_name: String,
    /// Unique regardless of case (`COLLATE NOCASE` in the migration).
    #[sea_orm(column_type = "Text", unique)]
    pub address: String,
    #[sea_orm(column_type = "Text")]
    pub settings: Option<String>,
    /// The account's `Autocrypt` header says `prefer-encrypt=mutual`.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub autocrypt_prefer_encrypt: bool,
    /// Optional per-account sync interval override, in seconds.
    #[sea_orm(column_type = "Integer", nullable)]
    pub sync_interval_secs: Option<i64>,
    /// The mailbox of the login that is open, by a name no other mailbox
    /// has; `NULL` until the server told, or where a login has only one.
    #[sea_orm(column_type = "Text", nullable)]
    pub opened_mailbox: Option<String>,
    /// The last successful full message sync for the current server setup.
    pub last_mail_sync: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::mailbox::Entity")]
    Mailbox,
}

impl Related<super::mailbox::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Mailbox.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
