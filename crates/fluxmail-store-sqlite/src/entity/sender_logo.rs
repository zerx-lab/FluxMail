//! What was last found of a sender domain's brand logo (BIMI), by the
//! domain of the `From` address.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "sender_logos")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub domain: String,
    /// JSON of the proto `SenderLogo`; `NULL` when the domain shows none.
    #[sea_orm(column_type = "Text", nullable)]
    pub logo: Option<String>,
    /// When a message of the domain was last checked, seconds since the
    /// Unix epoch.
    pub checked_at: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
