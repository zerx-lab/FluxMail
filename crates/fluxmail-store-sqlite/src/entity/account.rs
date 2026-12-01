//! An account and, once configured, its server settings.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "accounts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text")]
    pub display_name: String,
    /// Unique regardless of case (`COLLATE NOCASE` in the migration).
    #[sea_orm(column_type = "Text", unique)]
    pub address: String,
    #[sea_orm(column_type = "Text")]
    pub incoming_host: Option<String>,
    #[sea_orm(column_type = "Integer")]
    pub incoming_port: Option<u16>,
    #[sea_orm(column_type = "Text")]
    pub incoming_security: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub outgoing_host: Option<String>,
    #[sea_orm(column_type = "Integer")]
    pub outgoing_port: Option<u16>,
    #[sea_orm(column_type = "Text")]
    pub outgoing_security: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub username: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::mailbox::Entity")]
    Mailbox,
}

impl Related<super::mailbox::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Mailbox.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
