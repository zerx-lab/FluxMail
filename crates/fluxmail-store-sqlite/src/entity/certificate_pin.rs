//! A certificate or public key a person trusts for a server, whoever issued
//! the certificate. A server may have several. `id` keeps the order they
//! were pinned in.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "certificate_pins")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text", unique_key = "pin")]
    pub host: String,
    #[sea_orm(column_type = "Integer", unique_key = "pin")]
    pub port: u16,
    /// What the digest is taken over: `certificate` or `public_key`.
    #[sea_orm(
        column_type = "Text",
        default_value = "certificate",
        unique_key = "pin"
    )]
    pub kind: String,
    /// SHA-256 of the certificate's DER encoding, or of its
    /// `SubjectPublicKeyInfo`; uppercase hex.
    #[sea_orm(column_type = "Text", unique_key = "pin")]
    pub sha256: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
