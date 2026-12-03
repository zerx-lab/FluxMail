//! A key of the person's own that they published, where, and how far it
//! came. `id` keeps the order the publications were started in.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "key_publications")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique_key = "key_target")]
    pub key_id: i64,
    /// JSON of `KeyPublishTarget`.
    #[sea_orm(column_type = "Text", unique_key = "key_target")]
    pub target: String,
    /// JSON of `KeyPublicationState`.
    #[sea_orm(column_type = "Text")]
    pub state: String,
    /// Seconds since the Unix epoch.
    pub updated: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::key::Entity",
        from = "Column::KeyId",
        to = "super::key::Column::Id",
        on_delete = "Cascade"
    )]
    Key,
}

impl ActiveModelBehavior for ActiveModel {}
