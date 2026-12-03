//! A certificate a person trusts for one address, whoever issued it. `id`
//! keeps the order the trust was given in.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "smime_trusts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// SHA-256 of the certificate's DER encoding; uppercase hex.
    #[sea_orm(column_type = "Text", unique_key = "fingerprint_address")]
    pub fingerprint: String,
    /// Lowercase.
    #[sea_orm(column_type = "Text", unique_key = "fingerprint_address")]
    pub address: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
