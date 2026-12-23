//! Calendar invitations in mail, the engine's side of iTIP (RFC 5546): the
//! iCalendar objects it writes for invitations, answers and cancellations,
//! and the record it keeps of each event so that later messages are read in
//! the light of earlier ones (a higher `SEQUENCE` replaces a lower, a
//! cancellation stays, an answer reaches the attendee list).
//!
//! The parser is [`crate::parse::ical`].

use fluxmail_proto::{
    AccountId, EventStatus, EventTime, EventZone, Invitation, InvitationMethod, InvitationResponse,
    NewInvitation, Participant, ParticipantRole, ParticipationStatus,
};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use crate::{InvitationAttendee, InvitationRecord};

/// `PRODID` of the objects the engine writes.
const PRODID: &str = "-//FluxMail//Calendar//EN";

/// The `METHOD` an iTIP object (and the `method` parameter of its part)
/// names the method with.
pub(crate) fn method_name(method: InvitationMethod) -> &'static str {
    match method {
        InvitationMethod::Request => "REQUEST",
        InvitationMethod::Reply => "REPLY",
        InvitationMethod::Cancel => "CANCEL",
        InvitationMethod::Counter => "COUNTER",
        InvitationMethod::DeclineCounter => "DECLINECOUNTER",
        InvitationMethod::Refresh => "REFRESH",
        InvitationMethod::Add => "ADD",
        InvitationMethod::Publish => "PUBLISH",
    }
}

// -------------------------------------------------------------- writing

/// An iTIP message the engine writes.
pub(crate) struct Event<'a> {
    pub method: InvitationMethod,
    pub uid: &'a str,
    pub sequence: u32,
    /// `DTSTAMP`, seconds since the Unix epoch.
    pub stamp: i64,
    pub recurrence_id: Option<&'a EventTime>,
    pub summary: Option<&'a str>,
    pub location: Option<&'a str>,
    pub description: Option<&'a str>,
    pub start: Option<&'a EventTime>,
    pub end: Option<&'a EventTime>,
    pub recurrence: Option<&'a str>,
    pub status: Option<EventStatus>,
    pub comment: Option<&'a str>,
    pub organizer: &'a Participant,
    pub attendees: &'a [Participant],
}

fn civil(seconds: i64) -> Option<DateTime> {
    Some(
        Timestamp::from_second(seconds)
            .ok()?
            .to_zoned_datetime(TimeZone::UTC)
            .datetime(),
    )
}

/// The value of a date or date-time property for `time`: `20261216` for a
/// date, `20261216T090000Z` for an instant (a named zone is written as the
/// instant in UTC), `20261216T090000` for a floating time. `None` for a time
/// the calendar cannot write (a year outside 0000..=9999).
pub(crate) fn time_value(time: &EventTime) -> Option<String> {
    let at = civil(time.seconds)?;
    if !(0..=9999).contains(&at.year()) {
        return None;
    }
    let date = format!("{:04}{:02}{:02}", at.year(), at.month(), at.day());
    if time.all_day {
        return Some(date);
    }
    let zone = match time.zone {
        EventZone::Floating => "",
        EventZone::Utc | EventZone::Named(_) => "Z",
    };
    Some(format!(
        "{date}T{:02}{:02}{:02}{zone}",
        at.hour(),
        at.minute(),
        at.second()
    ))
}

/// The key of the instance a `RECURRENCE-ID` names in an
/// [`InvitationRecord`]: empty for the event itself.
pub(crate) fn instance_key(recurrence_id: Option<&EventTime>) -> String {
    recurrence_id.and_then(time_value).unwrap_or_default()
}

fn time_line(out: &mut String, name: &str, time: &EventTime) {
    let Some(value) = time_value(time) else {
        return;
    };
    if time.all_day {
        property(out, name, &[("VALUE", "DATE")], &value);
    } else {
        property(out, name, &[], &value);
    }
}

/// A `TEXT` value with the characters that iCalendar escapes escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            ch if ch.is_control() && ch != '\t' => {}
            ch => out.push(ch),
        }
    }
    out
}

/// A parameter value, quoted when it holds `:`, `;` or `,`, with RFC 6868's
/// caret escapes for what a quoted string cannot hold.
fn param_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    let quote = value.contains([':', ';', ',']);
    if quote {
        out.push('"');
    }
    for ch in value.chars() {
        match ch {
            '^' => out.push_str("^^"),
            '"' => out.push_str("^'"),
            '\n' | '\r' => out.push_str("^n"),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    if quote {
        out.push('"');
    }
    out
}

/// Appends a content line, folded at 75 octets (RFC 5545 section 3.1).
fn fold(line: &str, out: &mut String) {
    let mut width = 0_usize;
    for ch in line.chars() {
        let size = ch.len_utf8();
        if width + size > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += size;
    }
    out.push_str("\r\n");
}

/// Appends `NAME;PARAM=value:value`; `value` is already escaped for its type.
fn property(out: &mut String, name: &str, params: &[(&str, &str)], value: &str) {
    let mut line = String::from(name);
    for (param, param_text) in params {
        line.push(';');
        line.push_str(param);
        line.push('=');
        line.push_str(&param_value(param_text));
    }
    line.push(':');
    line.push_str(value);
    fold(&line, out);
}

fn text_line(out: &mut String, name: &str, text: Option<&str>) {
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        property(out, name, &[], &escape(text));
    }
}

fn status_name(status: ParticipationStatus) -> &'static str {
    match status {
        ParticipationStatus::NeedsAction => "NEEDS-ACTION",
        ParticipationStatus::Accepted => "ACCEPTED",
        ParticipationStatus::Declined => "DECLINED",
        ParticipationStatus::Tentative => "TENTATIVE",
        ParticipationStatus::Delegated => "DELEGATED",
    }
}

fn role_name(role: ParticipantRole) -> &'static str {
    match role {
        ParticipantRole::Chair => "CHAIR",
        ParticipantRole::Required => "REQ-PARTICIPANT",
        ParticipantRole::Optional => "OPT-PARTICIPANT",
        ParticipantRole::NonParticipant => "NON-PARTICIPANT",
    }
}

fn person_line(out: &mut String, name: &str, person: &Participant, full: bool) {
    let mut params: Vec<(&str, &str)> = Vec::new();
    if full {
        params.push(("ROLE", role_name(person.role)));
    }
    if name == "ATTENDEE" {
        params.push(("PARTSTAT", status_name(person.status)));
        if full {
            params.push(("RSVP", if person.rsvp { "TRUE" } else { "FALSE" }));
        }
    }
    if let Some(cn) = person.name.as_deref().filter(|cn| !cn.trim().is_empty()) {
        params.push(("CN", cn));
    }
    property(
        out,
        name,
        &params,
        &format!("mailto:{}", person.address.trim()),
    );
}

/// The iCalendar object for `event`, lines ended by CRLF.
pub(crate) fn write(event: &Event<'_>) -> String {
    let mut out = String::new();
    let mut line = |text: &str| fold(text, &mut out);
    line("BEGIN:VCALENDAR");
    line("VERSION:2.0");
    line(&format!("PRODID:{PRODID}"));
    line("CALSCALE:GREGORIAN");
    line(&format!("METHOD:{}", method_name(event.method)));
    line("BEGIN:VEVENT");
    property(&mut out, "UID", &[], &escape(event.uid));
    time_line(
        &mut out,
        "DTSTAMP",
        &EventTime {
            seconds: event.stamp,
            zone: EventZone::Utc,
            all_day: false,
        },
    );
    property(&mut out, "SEQUENCE", &[], &event.sequence.to_string());
    if let Some(instance) = event.recurrence_id {
        time_line(&mut out, "RECURRENCE-ID", instance);
    }
    if let Some(start) = event.start {
        time_line(&mut out, "DTSTART", start);
    }
    if let Some(end) = event.end {
        time_line(&mut out, "DTEND", end);
    }
    text_line(&mut out, "SUMMARY", event.summary);
    text_line(&mut out, "LOCATION", event.location);
    text_line(&mut out, "DESCRIPTION", event.description);
    if let Some(rule) = event.recurrence.filter(|rule| !rule.trim().is_empty()) {
        property(&mut out, "RRULE", &[], rule.trim());
    }
    match event.status {
        Some(EventStatus::Tentative) => property(&mut out, "STATUS", &[], "TENTATIVE"),
        Some(EventStatus::Confirmed) => property(&mut out, "STATUS", &[], "CONFIRMED"),
        Some(EventStatus::Cancelled) => property(&mut out, "STATUS", &[], "CANCELLED"),
        None => {}
    }
    let full = matches!(
        event.method,
        InvitationMethod::Request | InvitationMethod::Cancel | InvitationMethod::Publish
    );
    person_line(&mut out, "ORGANIZER", event.organizer, false);
    for attendee in event.attendees {
        person_line(&mut out, "ATTENDEE", attendee, full);
    }
    text_line(&mut out, "COMMENT", event.comment);
    let mut line = |text: &str| fold(text, &mut out);
    line("END:VEVENT");
    line("END:VCALENDAR");
    out
}

/// `2026-12-16 09:00 UTC`, `2026-12-16 09:00` (floating) or `2026-12-16`.
fn show_time(time: &EventTime) -> Option<String> {
    let at = civil(time.seconds)?;
    let date = format!("{:04}-{:02}-{:02}", at.year(), at.month(), at.day());
    if time.all_day {
        return Some(date);
    }
    let zone = match time.zone {
        EventZone::Floating => "",
        EventZone::Utc | EventZone::Named(_) => " UTC",
    };
    Some(format!("{date} {:02}:{:02}{zone}", at.hour(), at.minute()))
}

fn who(person: &Participant) -> String {
    match person
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        Some(name) => format!("{} <{}>", name.trim(), person.address),
        None => person.address.clone(),
    }
}

/// The plain-text rendering of an event for the `text/plain` part beside
/// its calendar part: what a mail reader without calendar support shows.
pub(crate) fn describe(event: &Event<'_>) -> String {
    let mut out = String::new();
    out.push_str(event.summary.unwrap_or("(no title)"));
    out.push('\n');
    if let Some(start) = event.start.and_then(show_time) {
        out.push_str("When: ");
        out.push_str(&start);
        // The end of an all-day event is the day after its last day.
        let end = event
            .end
            .filter(|end| end.seconds != event.start.map_or(0, |start| start.seconds))
            .and_then(show_time);
        if let Some(end) = end {
            out.push_str(" - ");
            out.push_str(&end);
        }
        out.push('\n');
    }
    if let Some(location) = event.location.filter(|text| !text.trim().is_empty()) {
        out.push_str("Where: ");
        out.push_str(location.trim());
        out.push('\n');
    }
    out.push_str("Organizer: ");
    out.push_str(&who(event.organizer));
    out.push('\n');
    if !event.attendees.is_empty() {
        out.push_str("Who: ");
        let names: Vec<String> = event.attendees.iter().map(who).collect();
        out.push_str(&names.join(", "));
        out.push('\n');
    }
    if let Some(comment) = event.comment.filter(|text| !text.trim().is_empty()) {
        out.push('\n');
        out.push_str(comment.trim());
        out.push('\n');
    }
    if let Some(description) = event.description.filter(|text| !text.trim().is_empty()) {
        out.push('\n');
        out.push_str(description.trim());
        out.push('\n');
    }
    out
}

/// An invitation or cancellation a draft sends: the iCalendar object and
/// the model of it, which updates the sender's own record.
pub(crate) struct Prepared {
    pub ics: String,
    pub text: String,
    pub invitation: Invitation,
}

/// Writes the invitation `new` as the organizer `organizer`, at `now`.
/// `fallback_title` names an event that has no summary of its own and
/// `fresh_uid` is the UID of a new event. The error says what is wrong with
/// `new`.
pub(crate) fn prepare(
    new: &NewInvitation,
    organizer: &Participant,
    fallback_title: &str,
    fresh_uid: impl FnOnce() -> String,
    now: i64,
) -> Result<Prepared, String> {
    if !matches!(
        new.method,
        InvitationMethod::Request | InvitationMethod::Cancel
    ) {
        return Err("a draft can only send an invitation or a cancellation".to_owned());
    }
    let uid = match new.uid.as_deref().map(str::trim) {
        Some("") => return Err("the event's UID is empty".to_owned()),
        Some(uid) if uid.chars().any(char::is_control) => {
            return Err("the event's UID holds control characters".to_owned());
        }
        Some(uid) => uid.to_owned(),
        None if new.method == InvitationMethod::Cancel => {
            return Err("a cancellation names the UID of the event".to_owned());
        }
        None => fresh_uid(),
    };
    if new.attendees.is_empty() {
        return Err("an invitation needs at least one attendee".to_owned());
    }
    if time_value(&new.start).is_none()
        || new
            .end
            .as_ref()
            .is_some_and(|end| time_value(end).is_none())
    {
        return Err("the event's time is outside the years 0000 to 9999".to_owned());
    }
    if new
        .end
        .as_ref()
        .is_some_and(|end| end.seconds < new.start.seconds)
    {
        return Err("the event ends before it starts".to_owned());
    }
    let recurring = new
        .recurrence
        .as_deref()
        .is_some_and(|rule| !rule.trim().is_empty());
    if recurring && matches!(new.start.zone, EventZone::Named(_)) {
        return Err(
            "a recurring event cannot start in a named time zone: the invitation carries UTC times"
                .to_owned(),
        );
    }
    let attendees: Vec<Participant> = new
        .attendees
        .iter()
        .map(|attendee| Participant {
            address: attendee.address.trim().to_owned(),
            status: ParticipationStatus::NeedsAction,
            ..attendee.clone()
        })
        .collect();
    let summary = new
        .summary
        .as_deref()
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or(fallback_title);
    let cancel = new.method == InvitationMethod::Cancel;
    let status = cancel.then_some(EventStatus::Cancelled);
    let recurrence = new.recurrence.as_deref().filter(|_| recurring);
    let event = Event {
        method: new.method,
        uid: &uid,
        sequence: new.sequence,
        stamp: now,
        recurrence_id: None,
        summary: Some(summary),
        location: new.location.as_deref(),
        description: new.description.as_deref(),
        start: Some(&new.start),
        end: new.end.as_ref(),
        recurrence,
        status,
        comment: None,
        organizer,
        attendees: &attendees,
    };
    let ics = write(&event);
    let mut text = describe(&event);
    if cancel {
        text.insert_str(0, "Cancelled: ");
    }
    let invitation = Invitation {
        method: new.method,
        uid: uid.clone(),
        sequence: new.sequence,
        recurrence_id: None,
        stamp: Some(now),
        summary: Some(summary.to_owned()),
        location: new.location.clone(),
        description: new.description.clone(),
        start: Some(new.start.clone()),
        end: new.end.clone(),
        recurrence: recurrence.map(str::to_owned),
        status,
        comment: None,
        organizer: Some(organizer.clone()),
        attendees,
        exdates: Vec::new(),
        state: fluxmail_proto::InvitationState::default(),
    };
    Ok(Prepared {
        ics,
        text,
        invitation,
    })
}

// ------------------------------------------------------------- the record

fn same_address(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

fn attendee(participant: &Participant, stamp: i64) -> InvitationAttendee {
    InvitationAttendee {
        participant: participant.clone(),
        stamp,
    }
}

/// The record after `invitation` was read or sent, given the record `held`
/// before it; `None` when the record stays as it is.
///
/// - A request, publication or addition with a higher `SEQUENCE` than the
///   record's replaces the event: the attendees start over from what it
///   lists and the person's own answer no longer counts. With the same
///   `SEQUENCE` it only adds attendees the record lacks; with a lower one
///   it changes nothing.
/// - A cancellation with at least the record's `SEQUENCE` withdraws the
///   event until a request with a higher one revives it.
/// - A reply with at least the record's `SEQUENCE` sets the status of the
///   attendee that answered, unless the record holds a later answer of
///   theirs (`DTSTAMP`).
/// - Counter proposals, refresh requests and refusals of counters leave no
///   trace.
pub(crate) fn track(
    account: AccountId,
    held: Option<&InvitationRecord>,
    invitation: &Invitation,
) -> Option<InvitationRecord> {
    let stamp = invitation.stamp.unwrap_or(0);
    let mut record = match held {
        Some(held) => held.clone(),
        None => InvitationRecord {
            account,
            uid: invitation.uid.clone(),
            instance: instance_key(invitation.recurrence_id.as_ref()),
            sequence: invitation.sequence,
            cancelled: false,
            organizer: None,
            response: None,
            attendees: Vec::new(),
        },
    };
    let fresh = held.is_none();
    let newer = invitation.sequence > record.sequence;
    let current = invitation.sequence >= record.sequence;
    match invitation.method {
        InvitationMethod::Request | InvitationMethod::Publish | InvitationMethod::Add => {
            if fresh || newer {
                record.sequence = invitation.sequence;
                record.cancelled = invitation.status == Some(EventStatus::Cancelled);
                record.response = None;
                record.attendees = invitation
                    .attendees
                    .iter()
                    .map(|person| attendee(person, stamp))
                    .collect();
            } else if current {
                for person in &invitation.attendees {
                    if !record
                        .attendees
                        .iter()
                        .any(|held| same_address(&held.participant.address, &person.address))
                    {
                        record.attendees.push(attendee(person, stamp));
                    }
                }
            }
        }
        InvitationMethod::Cancel => {
            if fresh || current {
                record.sequence = invitation.sequence;
                record.cancelled = true;
            }
        }
        InvitationMethod::Reply => {
            if fresh || current {
                record.sequence = invitation.sequence;
                for person in &invitation.attendees {
                    let held = record
                        .attendees
                        .iter_mut()
                        .find(|held| same_address(&held.participant.address, &person.address));
                    match held {
                        Some(held) if stamp >= held.stamp => {
                            held.participant.status = person.status;
                            if person.name.is_some() {
                                held.participant.name.clone_from(&person.name);
                            }
                            held.stamp = stamp;
                        }
                        Some(_) => {}
                        None => record.attendees.push(attendee(person, stamp)),
                    }
                }
            }
        }
        InvitationMethod::Counter
        | InvitationMethod::DeclineCounter
        | InvitationMethod::Refresh => {
            return None;
        }
    }
    if record.organizer.is_none() {
        record.organizer = invitation
            .organizer
            .as_ref()
            .map(|organizer| organizer.address.clone());
    }
    (held != Some(&record)).then_some(record)
}

/// The record after the person answered the invitation `invitation` with
/// `response` as the attendee `address`, at `now`.
pub(crate) fn answered(
    account: AccountId,
    held: Option<InvitationRecord>,
    invitation: &Invitation,
    address: &str,
    response: InvitationResponse,
    now: i64,
) -> InvitationRecord {
    let mut record = held.unwrap_or_else(|| InvitationRecord {
        account,
        uid: invitation.uid.clone(),
        instance: instance_key(invitation.recurrence_id.as_ref()),
        sequence: invitation.sequence,
        cancelled: false,
        organizer: invitation
            .organizer
            .as_ref()
            .map(|organizer| organizer.address.clone()),
        response: None,
        attendees: invitation
            .attendees
            .iter()
            .map(|person| attendee(person, 0))
            .collect(),
    });
    record.response = Some(response);
    let status = ParticipationStatus::from(response);
    match record
        .attendees
        .iter_mut()
        .find(|held| same_address(&held.participant.address, address))
    {
        Some(held) => {
            held.participant.status = status;
            held.stamp = now;
        }
        None => record.attendees.push(attendee(
            &Participant {
                address: address.to_owned(),
                name: None,
                role: ParticipantRole::Required,
                status,
                rsvp: false,
            },
            now,
        )),
    }
    record
}

/// Adds what `record` knows to `invitation`, a message's own reading of the
/// event: whether it is withdrawn or out of date, how the person answered,
/// and the answers of the attendees it lists.
pub(crate) fn overlay(record: &InvitationRecord, invitation: &mut Invitation) {
    let current = invitation.sequence == record.sequence;
    let cancelled_here = invitation.method == InvitationMethod::Cancel
        || invitation.status == Some(EventStatus::Cancelled);
    invitation.state.superseded = invitation.sequence < record.sequence;
    invitation.state.cancelled =
        cancelled_here || (record.cancelled && invitation.sequence <= record.sequence);
    let describes_event = matches!(
        invitation.method,
        InvitationMethod::Request | InvitationMethod::Publish | InvitationMethod::Add
    );
    if describes_event && current {
        invitation.state.response = record.response;
        for person in &mut invitation.attendees {
            if let Some(held) = record
                .attendees
                .iter()
                .find(|held| same_address(&held.participant.address, &person.address))
                && held.participant.status != ParticipationStatus::NeedsAction
            {
                person.status = held.participant.status;
            }
        }
    }
}

#[cfg(test)]
mod tests;
