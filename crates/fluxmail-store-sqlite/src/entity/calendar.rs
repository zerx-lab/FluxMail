//! A calendar the person keeps events in: local ones and, per account, the
//! calendar that shows its invitations. `color` is the JSON of the proto
//! `KeywordHue`; `kind` is `local` or `invitations`.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "calendars")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text")]
    pub color: String,
    #[sea_orm(column_type = "Text")]
    pub kind: String,
    pub account_id: Option<i64>,
    #[sea_orm(column_type = "Integer")]
    pub enabled: bool,
    #[sea_orm(column_type = "Integer")]
    pub read_only: bool,
    /// Zero for a visible calendar, otherwise the owning calendar_parking row.
    #[sea_orm(default_value = 0)]
    pub parking: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
