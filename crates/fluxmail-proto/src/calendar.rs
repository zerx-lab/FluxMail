//! Calendar invitations in mail: iTIP messages (RFC 5546) carried by iMIP
//! (RFC 6047), as a client shows them and as a person answers or sends them.

use serde::{Deserialize, Serialize};

/// What an iTIP message asks of its recipient (the `METHOD` of the
/// iCalendar object, RFC 5546 section 1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvitationMethod {
    /// The organizer invites, or updates an invitation sent before.
    Request,
    /// An attendee answers.
    Reply,
    /// The organizer withdraws the event.
    Cancel,
    /// An attendee proposes other terms.
    Counter,
    /// The organizer refuses an attendee's counter proposal.
    DeclineCounter,
    /// An attendee asks for the latest version.
    Refresh,
    /// The organizer adds instances to a recurring event.
    Add,
    /// An event announced without asking for an answer; also what a
    /// calendar file without a `METHOD` is.
    Publish,
}

/// How a person answers an invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvitationResponse {
    Accepted,
    Tentative,
    Declined,
}

/// Where an attendee stands (`PARTSTAT`, RFC 5545 section 3.2.12), for an
/// event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipationStatus {
    /// Has not answered.
    #[default]
    NeedsAction,
    Accepted,
    Declined,
    Tentative,
    /// Handed the invitation to somebody else.
    Delegated,
}

impl From<InvitationResponse> for ParticipationStatus {
    fn from(response: InvitationResponse) -> Self {
        match response {
            InvitationResponse::Accepted => Self::Accepted,
            InvitationResponse::Tentative => Self::Tentative,
            InvitationResponse::Declined => Self::Declined,
        }
    }
}

/// What an attendee is for the event (`ROLE`, RFC 5545 section 3.2.16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    /// Runs the event.
    Chair,
    #[default]
    Required,
    Optional,
    /// Is told of the event and takes no part.
    NonParticipant,
}

/// The organizer or an attendee of an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    /// The address, without `mailto:`, as the event wrote it.
    pub address: String,
    /// The `CN` parameter.
    pub name: Option<String>,
    pub role: ParticipantRole,
    pub status: ParticipationStatus,
    /// The organizer wants an answer (`RSVP=TRUE`).
    pub rsvp: bool,
}

/// The zone an event time was written in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventZone {
    Utc,
    /// No zone: the wall-clock time in whatever zone the reader is in. Also
    /// what a `TZID` is that neither the calendar's own `VTIMEZONE` nor the
    /// IANA database resolves.
    Floating,
    /// An IANA zone name (`Europe/Berlin`) or the name the calendar's
    /// `VTIMEZONE` defines.
    Named(String),
}

/// A time of an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTime {
    /// Seconds since the Unix epoch. For a [`Utc`](EventZone::Utc) or
    /// [`Named`](EventZone::Named) time, the instant. For a floating or
    /// all-day time, the wall-clock time read as if it were UTC: the
    /// reader's own zone decides what instant it is.
    pub seconds: i64,
    pub zone: EventZone,
    /// A date without a time of day. `seconds` is the date's midnight; as an
    /// end, the day after the last day of the event, as iCalendar has it.
    pub all_day: bool,
}

/// How the organizer calls an event's state (`STATUS`, RFC 5545 section
/// 3.8.1.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Tentative,
    Confirmed,
    Cancelled,
}

/// What this account knows of an invitation beyond what its message says:
/// what later messages and the person's own answer made of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationState {
    /// The organizer withdrew the event, in this message or a later one.
    pub cancelled: bool,
    /// A later message carries a higher `SEQUENCE` of the event: this one is
    /// out of date.
    pub superseded: bool,
    /// How the person answered the version this message holds; `None` when
    /// they did not.
    pub response: Option<InvitationResponse>,
}

/// The event of an iTIP message: the first `VEVENT` of its `text/calendar`
/// part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invitation {
    pub method: InvitationMethod,
    /// The event's identity (`UID`), the same in every message about it.
    pub uid: String,
    /// The version of the event; a higher number replaces a lower one.
    pub sequence: u32,
    /// The instance of a recurring event the message is about (`RECURRENCE-ID`);
    /// `None` for the event itself.
    pub recurrence_id: Option<EventTime>,
    /// When the sender made the message (`DTSTAMP`), seconds since the Unix
    /// epoch.
    pub stamp: Option<i64>,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start: Option<EventTime>,
    /// The end, or the start plus the `DURATION`; for a date without a time
    /// and no end, the next day.
    pub end: Option<EventTime>,
    /// The `RRULE` as written, for a client that expands it.
    pub recurrence: Option<String>,
    pub status: Option<EventStatus>,
    /// A comment of the sender (`COMMENT`): what an attendee wrote with an
    /// answer.
    pub comment: Option<String>,
    pub organizer: Option<Participant>,
    pub attendees: Vec<Participant>,
    #[serde(default)]
    pub state: InvitationState,
}

/// An invitation or a cancellation a draft sends as the organizer, from the
/// draft's identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewInvitation {
    /// [`Request`](InvitationMethod::Request) invites or, with a higher
    /// `sequence`, updates; [`Cancel`](InvitationMethod::Cancel) withdraws.
    /// No other method is sent.
    pub method: InvitationMethod,
    /// The event's `UID`; `None` makes the engine choose one. An update or
    /// a cancellation names the event's own.
    #[serde(default)]
    pub uid: Option<String>,
    /// 0 for a new event, one more for each change the attendees should
    /// answer again.
    #[serde(default)]
    pub sequence: u32,
    /// The event's title; the draft's subject when `None`.
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub start: EventTime,
    #[serde(default)]
    pub end: Option<EventTime>,
    /// An `RRULE` value (`FREQ=WEEKLY;BYDAY=MO`), written as it is. Not
    /// allowed with a time in a named zone: the invitation carries times in
    /// UTC, and a recurrence in UTC would drift across a change to summer
    /// time.
    #[serde(default)]
    pub recurrence: Option<String>,
    /// Who is invited; only their address, name, role and `rsvp` count, their
    /// status starts as not answered.
    pub attendees: Vec<Participant>,
}
