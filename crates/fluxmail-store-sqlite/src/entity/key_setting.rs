//! What the person set about keys: the keyservers they are looked up on and
//! published to. At most one row, with `id` 1; without one the engine's
//! default list applies.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "key_settings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    /// JSON list of `Keyserver`, in the order they are asked.
    #[sea_orm(column_type = "Text")]
    pub keyservers: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
