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
    /// The key store's certificate the directory authenticates with; no
    /// foreign key, so a deleted key makes searches fail instead of
    /// silently becoming anonymous.
    #[sea_orm(column_type = "Integer")]
    pub client_certificate: Option<i64>,
    /// Entries a search returns at most; `NULL` is the default.
    #[sea_orm(column_type = "Integer")]
    pub result_limit: Option<i64>,
    /// The search filter template; `NULL` is the default filter.
    #[sea_orm(column_type = "Text")]
    pub search_filter: Option<String>,
    /// JSON list of the attributes asked for besides the defaults.
    #[sea_orm(column_type = "Text", default_value = "[]")]
    pub extra_attributes: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
