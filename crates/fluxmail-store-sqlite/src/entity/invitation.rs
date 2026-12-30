//! What an account remembers of a calendar event from the iTIP messages it
//! saw and sent: the highest `SEQUENCE` and the `DTSTAMP` of its version, who
//! may change the event (the organizer and who sends for them), whether it
//! was withdrawn, how the person answered, and the attendees' answers (as
//! JSON, a `Vec<InvitationAttendee>`). `instance` is the `RECURRENCE-ID` of
//! one instance of a recurring event, empty for the event itself.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "invitations")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub account_id: i64,
    /// A shared and a personal mailbox may receive the very same UID.
    #[sea_orm(primary_key, auto_increment = false, default_value = 0)]
    pub parking: i64,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub uid: String,
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub instance: String,
    pub sequence: i64,
    #[sea_orm(column_type = "Integer")]
    pub cancelled: bool,
    #[sea_orm(column_type = "Text", nullable)]
    pub organizer: Option<String>,
    /// `accepted`, `tentative` or `declined`.
    #[sea_orm(column_type = "Text", nullable)]
    pub response: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub attendees: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub sent_by: Option<String>,
    pub stamp: Option<i64>,
    /// The service that sent the event for its organizer; empty when it came
    /// from none, `NULL` when that is not known.
    #[sea_orm(column_type = "Text", nullable)]
    pub sender: Option<String>,
    /// Device-local fingerprint of a confirmed outgoing meeting, as JSON.
    #[sea_orm(column_type = "Text", nullable)]
    pub organizer_proof: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::account::Entity",
        from = "Column::AccountId",
        to = "super::account::Column::Id",
        on_delete = "Cascade"
    )]
    Account,
}

impl ActiveModelBehavior for ActiveModel {}
