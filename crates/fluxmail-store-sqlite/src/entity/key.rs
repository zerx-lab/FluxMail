//! An OpenPGP key or S/MIME certificate: public material and metadata. A
//! secret part lives in the secret store, never here.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "keys")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// JSON of `CryptoScheme`.
    #[sea_orm(column_type = "Text", unique_key = "scheme_fingerprint")]
    pub scheme: String,
    /// Uppercase hex.
    #[sea_orm(column_type = "Text", unique_key = "scheme_fingerprint")]
    pub fingerprint: String,
    /// JSON array, lowercase.
    #[sea_orm(column_type = "Text")]
    pub addresses: String,
    /// JSON array.
    #[sea_orm(column_type = "Text")]
    pub names: String,
    #[sea_orm(column_type = "Integer")]
    pub secret: bool,
    pub account_id: Option<i64>,
    pub created: i64,
    pub expires: Option<i64>,
    /// JSON of `KeyOrigin`.
    #[sea_orm(column_type = "Text")]
    pub origin: String,
    #[sea_orm(column_type = "Blob")]
    pub public: Vec<u8>,
    /// The secret part in the secret store is protected by a passphrase.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub protected: bool,
    /// An S/MIME key pair that awaits its certificate.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub pending: bool,
    /// When the person verified the key (seconds since the Unix epoch);
    /// `NULL` while they have not.
    pub verified_at: Option<i64>,
    /// The public key carries a revocation signature.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub revoked: bool,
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
}

impl ActiveModelBehavior for ActiveModel {}
