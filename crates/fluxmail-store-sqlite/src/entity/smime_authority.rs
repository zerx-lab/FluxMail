//! A certificate authority a person added for S/MIME: signatures whose
//! signer's certificate chains to it are valid. `id` keeps the order they
//! were added in.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "smime_authorities")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// SHA-256 of `der`; uppercase hex.
    #[sea_orm(column_type = "Text", unique)]
    pub sha256: String,
    /// The certificate's DER encoding.
    #[sea_orm(column_type = "Blob")]
    pub der: Vec<u8>,
    #[sea_orm(column_type = "Text")]
    pub subject: String,
    #[sea_orm(column_type = "Text")]
    pub issuer: String,
    /// Seconds since the Unix epoch.
    pub not_before: i64,
    pub not_after: i64,
    /// JSON array of the names the certificate is valid for.
    #[sea_orm(column_type = "Text")]
    pub names: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
