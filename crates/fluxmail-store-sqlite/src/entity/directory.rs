//! An LDAP directory searched for correspondents and their S/MIME
//! certificates. `id` keeps the order they were added in; the bind password
//! lives in the secret store, never here.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "directories")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text")]
    pub host: String,
    #[sea_orm(column_type = "Integer")]
    pub port: u16,
    /// JSON of `Security`.
    #[sea_orm(column_type = "Text")]
    pub security: String,
    #[sea_orm(column_type = "Text")]
    pub base_dn: String,
    #[sea_orm(column_type = "Text")]
    pub bind_dn: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
