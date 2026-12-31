//! An event of a calendar. Times are the JSON of the proto `EventTime`;
//! `start_seconds` and `end_seconds` are the same instants as seconds since
//! the Unix epoch for the range query. Recurrence exceptions and attendees
//! are JSON.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "calendar_events")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub calendar_id: i64,
    #[sea_orm(column_type = "Text")]
    pub uid: String,
    #[sea_orm(column_type = "Text")]
    pub summary: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub description: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub location: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub start_json: String,
    #[sea_orm(column_type = "Text")]
    pub end_json: String,
    pub start_seconds: i64,
    pub end_seconds: i64,
    #[sea_orm(column_type = "Text", nullable)]
    pub recurrence: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub exdates: String,
    #[sea_orm(column_type = "Text")]
    pub overrides: String,
    #[sea_orm(column_type = "Text")]
    pub status: String,
    #[sea_orm(column_type = "Text")]
    pub organizer: String,
    #[sea_orm(column_type = "Text")]
    pub attendees: String,
    #[sea_orm(column_type = "Text")]
    pub reminders: String,
    pub message_id: Option<i64>,
    pub created: i64,
    pub updated: i64,
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub transparent: bool,
    #[sea_orm(column_type = "Text", nullable)]
    pub schedule: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
