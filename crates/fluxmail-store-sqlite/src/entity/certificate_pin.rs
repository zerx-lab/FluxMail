//! The one certificate a person trusts for a server, whoever issued it.
//! `id` keeps the order the servers were pinned in.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "certificate_pins")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text", unique_key = "host_port")]
    pub host: String,
    #[sea_orm(column_type = "Integer", unique_key = "host_port")]
    pub port: u16,
    /// SHA-256 of the certificate's DER encoding; uppercase hex.
    #[sea_orm(column_type = "Text")]
    pub sha256: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
