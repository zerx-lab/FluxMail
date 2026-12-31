//! Calendar invitations in mail: iTIP messages (RFC 5546) carried by iMIP
//! (RFC 6047), as a client shows them and as a person answers or sends them.

use serde::{Deserialize, Serialize};

use crate::{AccountId, KeywordHue, MessageId};

id!(
    /// A calendar the engine keeps events in.
    CalendarId
);

id!(
    /// An event in a calendar.
    CalendarEventId
);

/// Time fields only, so a recurrence preview never sends notes, contacts
/// or an unfinished title to the backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarPattern {
    pub start: EventTime,
    pub end: EventTime,
    pub rule: String,
    pub exdates: Vec<EventTime>,
    pub exceptions: Vec<PatternException>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternException {
    pub instance: EventTime,
    pub start: Option<EventTime>,
    pub end: Option<EventTime>,
    pub cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarPreviewTime {
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
}

/// A proposed meeting with private buffers. All values are UTC seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSlot {
    pub start: i64,
    pub end: i64,
    pub before: u16,
    pub after: u16,
}

impl CalendarSlot {
    pub fn span(self) -> (i64, i64) {
        (
            self.start.saturating_sub(i64::from(self.before)),
            self.end.saturating_add(i64::from(self.after)),
        )
    }

    pub fn overlaps(self, from: i64, to: i64) -> bool {
        let (start, end) = self.span();
        start < to && end > from
    }
}

/// Local availability reservation. Two to five alternatives become one
/// protected time when the writer decides. None of this is an event or a
/// message, so exports, alarms and outgoing draft bodies never include it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarHold {
    /// Zero on creation. An immutable database key on reads.
    pub id: i64,
    pub account: AccountId,
    pub identity: crate::IdentityId,
    pub sender: crate::EmailAddress,
    pub mailbox: String,
    pub label: String,
    pub expires: i64,
    pub slots: Vec<CalendarSlot>,
}

impl core::fmt::Debug for CalendarHold {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CalendarHold")
            .field("id", &self.id)
            .field("account", &self.account)
            .field("slots", &self.slots.len())
            .finish_non_exhaustive()
    }
}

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

/// How much of the invitation selected in a calendar an answer covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CalendarReplyScope {
    /// The selected meeting, including one occurrence of a series.
    Occurrence,
    /// The series as a whole, leaving individual replies in place. The
    /// originating message may differ from the selected occurrence's.
    Series { message: MessageId },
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
    /// An IANA zone name (`Europe/Berlin`): the one the event names, or the
    /// one that keeps the time of the calendar's `VTIMEZONE`. Only when no
    /// zone does is it the name the `VTIMEZONE` defines.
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
    /// The message would change the event, but its sender has no say in
    /// that: the calendar was not changed.
    #[serde(default)]
    pub refused: bool,
    /// The message specifies a series the calendar cannot fully expand.
    /// Its first visible event is not necessarily a standalone meeting.
    #[serde(default)]
    pub unexpanded_recurrence: bool,
}

/// The event of an iTIP message: the first `VEVENT` of its `text/calendar`
/// part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invitation {
    /// The explicit iCalendar TRANSP property. Omission on an exception
    /// inherits the series and an omitted edit keeps the saved value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparent: Option<bool>,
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
    /// The starts the organizer excluded (`EXDATE`).
    #[serde(default)]
    pub exdates: Vec<EventTime>,
    pub status: Option<EventStatus>,
    /// A comment of the sender (`COMMENT`): what an attendee wrote with an
    /// answer.
    pub comment: Option<String>,
    pub organizer: Option<Participant>,
    /// The address that acts for the organizer (`SENT-BY` of `ORGANIZER`),
    /// without `mailto:`.
    #[serde(default)]
    pub sent_by: Option<String>,
    pub attendees: Vec<Participant>,
    /// The instances of the recurring event that the same calendar changes
    /// or cancels: its other `VEVENT`s of this `UID`, each with its own
    /// `recurrence_id` and without exceptions of its own. Empty when the
    /// message is about a single instance.
    #[serde(default)]
    pub exceptions: Vec<Invitation>,
    #[serde(default)]
    pub state: InvitationState,
}

// ----------------------------------------------------------- calendar

/// Where a calendar's events come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarKind {
    /// A calendar kept on this device.
    Local,
    /// The invitations of one mail account, shown from the account's mail.
    Invitations,
}

/// A calendar the engine keeps events in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calendar {
    pub id: CalendarId,
    /// Trimmed, not empty.
    pub name: String,
    pub color: KeywordHue,
    pub kind: CalendarKind,
    /// The account whose invitations this calendar shows; `None` for a local
    /// calendar.
    pub account: Option<AccountId>,
    /// Hidden calendars keep their events and do not show them.
    pub enabled: bool,
    /// Invitation calendars follow mail; their events are answered from
    /// their message.
    pub read_only: bool,
}

/// How long before an event starts it reminds the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EventReminder {
    /// Minutes before the start; `0` reminds at the start.
    pub minutes_before: u32,
}

/// A change to one instance of a recurring event, keyed by the start of the
/// instance it replaces (`RECURRENCE-ID`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventOverride {
    /// The explicit iCalendar TRANSP property. Omission on an exception
    /// inherits the series and an omitted edit keeps the saved value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparent: Option<bool>,
    pub recurrence_id: EventTime,
    #[serde(default)]
    pub start: Option<EventTime>,
    #[serde(default)]
    pub end: Option<EventTime>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    /// The description this instance shows instead of the event's.
    #[serde(default)]
    pub description: Option<String>,
    /// The reminders this instance uses instead of the event's.
    #[serde(default)]
    pub reminders: Option<Vec<EventReminder>>,
    /// The organizer cancelled this instance.
    #[serde(default)]
    pub cancelled: bool,
    /// Changes to the series list, unless replace_attendees is set.
    #[serde(default)]
    pub attendees: Vec<Participant>,
    /// Explicit local list for just this instance. An empty list means
    /// nobody. Older records and iTIP replies remain incremental changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_attendees: bool,
    /// An exception sent with the series may specify its own participants
    /// and roles while inheriting answers for matching, unanswered guests.
    /// A separate request never infers an answer from the series.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit_answers: bool,
    /// The addresses explicitly invited by the organizer's request for this
    /// instance. Empty on a status-only change or an older record, which
    /// inherits the series list. Individual replies never replace the list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invited_addresses: Vec<String>,
    /// The mail message this change came from, when it came from mail.
    #[serde(default)]
    pub message: Option<MessageId>,
}

/// An event as a calendar holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEvent {
    /// Local provenance for explicitly reviewed schedule updates. Never
    /// serialized into iCalendar files or copied to an invitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleOrigin>,
    /// Show the event and deliver its reminders without reserving the time.
    #[serde(default)]
    pub transparent: bool,
    pub id: CalendarEventId,
    pub calendar: CalendarId,
    /// The iCalendar `UID`, the same across edits and in invitations.
    pub uid: String,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    pub start: EventTime,
    pub end: EventTime,
    /// An `RRULE` value (`FREQ=WEEKLY;BYDAY=MO`), without `RRULE:`.
    #[serde(default)]
    pub recurrence: Option<String>,
    /// Starts of instances excluded from the recurrence (`EXDATE`).
    #[serde(default)]
    pub exdates: Vec<EventTime>,
    #[serde(default)]
    pub overrides: Vec<EventOverride>,
    pub status: EventStatus,
    #[serde(default)]
    pub organizer: Option<Participant>,
    #[serde(default)]
    pub attendees: Vec<Participant>,
    #[serde(default)]
    pub reminders: Vec<EventReminder>,
    /// The mail message this event came from, when it came from mail.
    #[serde(default)]
    pub message: Option<MessageId>,
    /// Seconds since the Unix epoch.
    pub created: i64,
    pub updated: i64,
}

/// An event to create or replace: `id` names the event to edit, `None`
/// makes a new one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEventDraft {
    /// The explicit iCalendar TRANSP property. Omission on an exception
    /// inherits the series and an omitted edit keeps the saved value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparent: Option<bool>,
    #[serde(default)]
    pub id: Option<CalendarEventId>,
    /// The start of the instance an edit changes instead of the event; the
    /// series keeps its rule and its other instances.
    #[serde(default)]
    pub recurrence_id: Option<EventTime>,
    pub calendar: CalendarId,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    pub start: EventTime,
    /// `None` gives one hour, or one day for an all-day event.
    #[serde(default)]
    pub end: Option<EventTime>,
    #[serde(default)]
    pub recurrence: Option<String>,
    #[serde(default)]
    pub exdates: Vec<EventTime>,
    /// When editing a single occurrence, pass one override with its exact
    /// recurrence_id and replace_attendees to change that list. Otherwise
    /// leave empty to keep the existing list, including any exceptions.
    #[serde(default)]
    pub overrides: Vec<EventOverride>,
    #[serde(default)]
    pub reminders: Vec<EventReminder>,
    #[serde(default)]
    pub attendees: Vec<Participant>,
    #[serde(default)]
    pub message: Option<MessageId>,
}

/// One instance of an event in a time range, recurring ones expanded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarOccurrence {
    /// Show the event and deliver its reminders without reserving the time.
    #[serde(default)]
    pub transparent: bool,
    pub event: CalendarEventId,
    pub calendar: CalendarId,
    pub uid: String,
    pub summary: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    /// Seconds since the Unix epoch; for an all-day occurrence, midnight UTC
    /// of the date.
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    /// The event repeats, so this occurrence is one of many.
    pub recurring: bool,
    /// Start of the instance the recurrence names; equal to `start` unless
    /// the instance was moved.
    pub instance: i64,
    pub status: EventStatus,
    #[serde(default)]
    pub organizer: Option<Participant>,
    #[serde(default)]
    pub attendees: Vec<Participant>,
    #[serde(default)]
    pub message: Option<MessageId>,
    /// The reminders this occurrence uses.
    #[serde(default)]
    pub reminders: Vec<EventReminder>,
}

impl CalendarOccurrence {
    /// Used by both the calendar planner and the invitation composer.
    pub fn blocks_time(&self, answer: Option<ParticipationStatus>) -> bool {
        !self.transparent
            && self.status != EventStatus::Cancelled
            && answer != Some(ParticipationStatus::Declined)
    }
}

/// An organizer's view of one accepted, single meeting. The version binds
/// the review to that exact meeting and sending mailbox. It is not authority:
/// the engine reconstructs the actual sender, recipients and UID itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarMeetingReview {
    pub account: AccountId,
    pub event: CalendarEventId,
    pub instance: i64,
    pub identity: crate::IdentityId,
    pub sequence: u32,
    pub version: [u8; 32],
    pub state: CalendarMeetingState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalendarMeetingState {
    Ready,
    /// A change to this version is still in the outbox.
    Pending,
    /// Some or all recipients may already have the change.
    Unconfirmed,
}

/// Only the time and place are editable. Times are UTC seconds for a
/// timed meeting, or midnight civil dates (exclusive end) for all-day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum CalendarMeetingChange {
    Update {
        start: i64,
        end: i64,
        location: Option<String>,
    },
    Cancel,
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

/// A local import uses the same bytes for review and commit. Counts refer to
/// series or standalone events, never the individual dates of a recurrence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarImport {
    pub add: u32,
    pub duplicates: u32,
    pub skipped: u32,
    /// The alarms of the added series that FluxMail cannot keep as reminders.
    #[serde(default)]
    pub alarms_skipped: u32,
}

/// A named rota can arrive as a newly named download each week. A desktop
/// picker also permits an exact path match without retaining the plain path.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduleSource {
    Named(String),
    FileDigest(String),
}

impl core::fmt::Debug for ScheduleSource {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Named(_) => "Named",
            Self::FileDigest(_) => "FileDigest",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleOrigin {
    pub source: ScheduleSource,
    /// Fingerprint of the last imported contents, excluding local alarms.
    pub signature: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleChange {
    pub previous: Option<Box<CalendarEvent>>,
    pub incoming: Box<CalendarEvent>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSchedule {
    pub report: CalendarImport,
    /// Locally edited events and incompatible personal exceptions.
    pub protected: u32,
    pub entries: Vec<ScheduleChange>,
    /// Covers the exact input and the versions reviewed in the destination.
    pub revision: String,
}

impl core::fmt::Debug for CalendarSchedule {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CalendarSchedule")
            .field("report", &self.report)
            .field("protected", &self.protected)
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

/// Keep the in-process iCalendar preview and transfer bounded.
pub const MAX_CALENDAR_BYTES: usize = 8 * 1024 * 1024;

/// The local deletion snapshot lives at most as long as the Undo notice.
pub const CALENDAR_UNDO_SECONDS: u32 = 8;
