//! The network settings that are neither the proxy, an authority nor a pin:
//! how the global proxy is chosen, which hosts skip it and whether
//! revocation is checked. At most one row, with `id` 1.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "network_options")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    /// JSON of `ProxyMode`.
    #[sea_orm(column_type = "Text")]
    pub mode: String,
    /// JSON list of bypass rules.
    #[sea_orm(column_type = "Text")]
    pub bypass: String,
    /// JSON of `RevocationPolicy`.
    #[sea_orm(column_type = "Text")]
    pub revocation: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
