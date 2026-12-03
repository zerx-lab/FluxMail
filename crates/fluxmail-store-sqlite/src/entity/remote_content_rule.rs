//! A sender or a domain whose messages may load their remote content (the
//! images and styles a message fetches from the web).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "remote_content_rules")]
pub struct Model {
    /// `sender` or `domain`.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub kind: String,
    /// The address or the domain, lowercase.
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub value: String,
}

pub const SENDER: &str = "sender";
pub const DOMAIN: &str = "domain";

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
