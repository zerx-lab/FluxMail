//! The calendar reminders already announced, so a restart during an ongoing
//! event does not announce them again. The key is the event, the occurrence's
//! effective start and the reminder's minutes before it.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "calendar_reminder_fires")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub event_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub occurrence: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub minutes_before: i64,
    pub fired_at: i64,
    pub instance_start: Option<i64>,
    #[sea_orm(column_type = "Text", unique)]
    pub notice_token: Option<String>,
    pub snoozed_until: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
