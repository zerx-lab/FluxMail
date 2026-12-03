//! What an account learned of a correspondent from `Autocrypt` headers.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "autocrypt_peers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    /// Lowercase.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub address: String,
    pub key_id: Option<i64>,
    pub last_seen: i64,
    pub autocrypt_timestamp: i64,
    #[sea_orm(column_type = "Integer")]
    pub prefer_encrypt: bool,
    /// The key an `Autocrypt-Gossip` header of a third party carried.
    pub gossip_key_id: Option<i64>,
    #[sea_orm(default_value = 0)]
    pub gossip_timestamp: i64,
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
    #[sea_orm(
        belongs_to = "super::key::Entity",
        from = "Column::KeyId",
        to = "super::key::Column::Id",
        on_delete = "SetNull"
    )]
    Key,
    #[sea_orm(
        belongs_to = "super::key::Entity",
        from = "Column::GossipKeyId",
        to = "super::key::Column::Id",
        on_delete = "SetNull"
    )]
    GossipKey,
}

impl ActiveModelBehavior for ActiveModel {}
