//! Calendar invitations in mail, the engine's side of iTIP (RFC 5546): the
//! iCalendar objects it writes for invitations, answers and cancellations,
//! and the record it keeps of each event so that later messages are read in
//! the light of earlier ones (a higher `SEQUENCE` replaces a lower, a
//! cancellation stays, an answer reaches the attendee list) and only its
//! organizer changes an event.
//!
//! The parser is [`crate::parse::ical`].

mod file;
pub(crate) use file::write_file;

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, EventStatus, EventTime, EventZone, Invitation, InvitationMethod, InvitationResponse,
    NewInvitation, Participant, ParticipantRole, ParticipationStatus,
};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use crate::{InvitationAttendee, InvitationRecord};

/// `PRODID` of the objects the engine writes.
pub(crate) const PRODID: &str = "-//FluxMail//Calendar//EN";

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
        transparent: None,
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
        sent_by: None,
        attendees,
        exceptions: Vec::new(),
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

pub(crate) fn same_address(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
        || ((!left.is_ascii() || !right.is_ascii()) && address_key(left) == address_key(right))
}

fn attendee(participant: &Participant, stamp: i64) -> InvitationAttendee {
    InvitationAttendee {
        participant: participant.clone(),
        stamp,
    }
}

/// Calendar properties can preserve a Unicode domain where the envelope
/// uses its ASCII spelling. Only compare valid, bare mailboxes this way.
/// Never repair an untrusted attendee by dropping characters, case-fold
/// the Unicode local part, or rewrite the address that goes on the wire.
pub(crate) fn address_key(address: &str) -> String {
    if address.chars().any(|ch| {
        ch.is_control()
            || matches!(ch, '，' | '；' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return address.to_ascii_lowercase();
    }
    let original = address.trim().to_ascii_lowercase();
    let Some((local, domain)) = original.rsplit_once('@') else {
        return original;
    };
    if domain.is_ascii() || crate::engine::outgoing::validate_address(&original).is_err() {
        return original;
    }
    let Ok(ascii) = idna::domain_to_ascii_strict(domain) else {
        return original;
    };
    let key = format!("{local}@{ascii}");
    if crate::engine::outgoing::validate_address(&key).is_ok() {
        key
    } else {
        original
    }
}

/// A record of the event of `invitation` that knows nothing of it yet.
fn blank(account: AccountId, invitation: &Invitation) -> InvitationRecord {
    InvitationRecord {
        account,
        uid: invitation.uid.clone(),
        instance: instance_key(invitation.recurrence_id.as_ref()),
        sequence: 0,
        cancelled: false,
        organizer: None,
        sent_by: None,
        sender: None,
        stamp: None,
        response: None,
        attendees: Vec::new(),
    }
}

/// The attendees `invitation` lists, each with the answer `held` has of
/// them where the invitation does not know a later one.
fn listed(invitation: &Invitation, held: &[InvitationAttendee]) -> Vec<InvitationAttendee> {
    let stamp = invitation.stamp.unwrap_or(0);
    let answers: HashMap<String, &InvitationAttendee> = held
        .iter()
        .filter(|held| held.participant.status != ParticipationStatus::NeedsAction)
        .map(|held| (address_key(&held.participant.address), held))
        .collect();
    invitation
        .attendees
        .iter()
        .map(|person| {
            let mut listed = attendee(person, stamp);
            if let Some(answer) = answers.get(&address_key(&person.address))
                && (answer.stamp >= stamp || person.status == ParticipationStatus::NeedsAction)
            {
                listed.participant.status = answer.participant.status;
                listed.stamp = answer.stamp;
            }
            listed
        })
        .collect()
}

/// Makes `record` hold the version of the event `invitation` describes,
/// which nobody but those in `answers` has answered.
fn begin_version(
    record: &mut InvitationRecord,
    invitation: &Invitation,
    answers: &[InvitationAttendee],
) {
    record.sequence = invitation.sequence;
    record.stamp = invitation.stamp;
    record.cancelled = invitation.status == Some(EventStatus::Cancelled);
    record.response = None;
    record.attendees = listed(invitation, answers);
}

/// Whether the method describes the event, rather than answering or
/// withdrawing it.
fn describes(method: InvitationMethod) -> bool {
    matches!(
        method,
        InvitationMethod::Request | InvitationMethod::Publish | InvitationMethod::Add
    )
}

/// Who mailed a message, as its header tells.
#[derive(Debug, Clone, Default)]
pub(crate) struct Mailed {
    /// The address of `From`, empty without one.
    pub(crate) from: String,
    /// The addresses of `Reply-To`.
    pub(crate) reply_to: Vec<String>,
    /// The address of `Sender`, `None` when it is not known.
    pub(crate) sender: Option<String>,
    /// The account's own addresses, known of a `REPLY`: the person answers
    /// in the app, so no mail does it for them.
    pub(crate) own: Vec<String>,
}

impl Mailed {
    /// A message `from` mailed in person.
    pub(crate) fn by(from: &str) -> Self {
        Self {
            from: from.to_owned(),
            ..Self::default()
        }
    }

    /// Whether answers to the message go to `address` alone.
    fn replies_to(&self, address: &str) -> bool {
        matches!(self.reply_to.as_slice(), [only] if same_address(only, address))
    }

    fn is_own(&self, address: &str) -> bool {
        self.own.iter().any(|own| same_address(own, address))
    }
}

fn domain(address: &str) -> Option<String> {
    let (_, domain) = address.trim().rsplit_once('@')?;
    domain.contains('.').then(|| domain.to_ascii_lowercase())
}

/// Whether `domain` is a subdomain of `parent`.
fn is_below(domain: &str, parent: &str) -> bool {
    domain
        .strip_suffix(parent)
        .is_some_and(|rest| rest.ends_with('.'))
}

/// Whether a message shows by itself that who mailed it acts for
/// `organizer`: it is the organizer, or a calendar service that sends from
/// an address of its own and has answers go to the organizer.
///
/// The address of a shared calendar takes no part in mail. There the service
/// that keeps the calendar shows: it hands the message in for the author
/// (`Sender`), at a domain above the calendar's own and foreign to the
/// author, and is not invited itself.
///
/// Anyone can write such a header, so this alone gives nobody a say in an
/// event that is known already (see [`permits`]).
fn speaks_for(mailed: &Mailed, organizer: &str, attendees: &[Participant]) -> bool {
    if same_address(&mailed.from, organizer) || mailed.replies_to(organizer) {
        return true;
    }
    let Some(service) = mailed.sender.as_deref() else {
        return false;
    };
    let (Some(calendar), Some(keeper), Some(author)) =
        (domain(organizer), domain(service), domain(&mailed.from))
    else {
        return false;
    };
    is_below(&calendar, &keeper)
        && author != keeper
        && !is_below(&author, &keeper)
        && !is_below(&keeper, &author)
        && !attendees
            .iter()
            .any(|person| same_address(&person.address, service))
}

/// The [`InvitationRecord::sender`] a message establishes: its `From` when
/// that acts for `organizer` without being it, else empty.
pub(crate) fn acting_sender(mailed: &Mailed, organizer: &str, attendees: &[Participant]) -> String {
    if !same_address(&mailed.from, organizer) && speaks_for(mailed, organizer, attendees) {
        mailed.from.trim().to_owned()
    } else {
        String::new()
    }
}

/// The [`InvitationRecord::sender`] known of an event.
fn known_sender<'a>(
    held: Option<&'a InvitationRecord>,
    series: Option<&'a InvitationRecord>,
) -> Option<&'a str> {
    [held, series]
        .into_iter()
        .flatten()
        .find_map(|known| known.sender.as_deref())
}

/// Whether `mailed` comes from `sender`, the service known of an event.
fn is_from(sender: Option<&str>, mailed: &Mailed) -> bool {
    sender.is_some_and(|sender| !sender.is_empty() && same_address(sender, &mailed.from))
}

/// The attendee the reply `invitation` answers for: who mailed it, or who
/// the service the event came from mailed it for, as `Reply-To` tells.
/// Someone the records list as invited answers only for themselves, and
/// nobody for the account's own addresses.
pub(crate) fn answering<'a>(
    held: Option<&InvitationRecord>,
    series: Option<&InvitationRecord>,
    invitation: &'a Invitation,
    mailed: &Mailed,
) -> Option<&'a Participant> {
    let line = |address: &str| {
        invitation
            .attendees
            .iter()
            .find(|person| same_address(&person.address, address))
    };
    let invited = || {
        [held, series].into_iter().flatten().any(|known| {
            known
                .attendees
                .iter()
                .any(|held| same_address(&held.participant.address, &mailed.from))
        })
    };
    line(&mailed.from)
        .or_else(|| match mailed.reply_to.as_slice() {
            [only] if is_from(known_sender(held, series), mailed) && !invited() => line(only),
            _ => None,
        })
        .filter(|person| !mailed.is_own(&person.address))
}

/// The reply `invitation` with only the line of `from`, who it answers for
/// (see [`answering`]): one attendee does not answer for another.
pub(crate) fn own_answer(invitation: &Invitation, from: &str) -> Invitation {
    Invitation {
        attendees: invitation
            .attendees
            .iter()
            .find(|person| same_address(&person.address, from))
            .cloned()
            .into_iter()
            .collect(),
        ..invitation.clone()
    }
}

/// Whether `invitation` says by itself that its event is withdrawn.
pub(crate) fn withdraws(invitation: &Invitation) -> bool {
    invitation.method == InvitationMethod::Cancel
        || invitation.status == Some(EventStatus::Cancelled)
}

/// Whether who mailed `invitation` may change the event as `known` has it:
/// it names the same organizer and comes from that organizer, from the
/// address `known` has for sending in their name, or from `sender`, the
/// [`InvitationRecord::sender`] known of the event. Who `invitation` itself
/// names as `SENT-BY` proves nothing: anyone can write that.
///
/// `sender` may serve many people, as a calendar service or a mailing list
/// does, so each of its messages must show again that it is for the
/// organizer ([`speaks_for`]).
///
/// Only the first message taken of an event says who that is ([`settle`]):
/// no later one adds anybody, nor does the person's answer to a refused one.
/// The rules for every message, where the record of an instance is its own
/// and, for who may change it, that of its series:
///
/// | Message | Mailed by | Record | Effect |
/// |---|---|---|---|
/// | request, publication, addition | anyone | none | taken, settles who may change the event |
/// | cancellation | the organizer or `SENT-BY` it names, or who shows to act for that organizer | none | remembered, settles the same |
/// | cancellation | anyone else | none | nothing |
/// | any of these | the organizer or `SENT-BY` of the record | organizer known | applied when not older |
/// | any of these | the service of the record, for the organizer | organizer known | applied when not older |
/// | any of these | that service, not showing it is for the organizer | organizer known | refused |
/// | any of these | any of them, naming another organizer | organizer known | refused |
/// | any of these | anyone else, whatever `Reply-To`, `Sender` or `SENT-BY` say | organizer known | refused |
/// | any of these | anyone but the organizer and `SENT-BY` | organizer known, sender not | refused |
/// | any of these | the organizer or `SENT-BY` it names, anyone when it names none | organizer not known | applied, settles |
/// | any of these | anyone else | organizer not known | refused |
/// | reply | an attendee | any | sets their own status |
/// | reply | the service of the record, `Reply-To` an attendee | sender known | sets that attendee's status |
/// | reply | anyone, for an address of the account | any | nothing; refused unless mailed from one |
/// | reply | anyone else | any | refused |
/// | counter, refresh, refused counter | anyone | any | nothing |
///
/// A refused message changes neither the record nor the calendar. The person
/// can still answer a refused request, which takes that one version
/// ([`answered`]).
fn permits(
    known: &InvitationRecord,
    sender: Option<&str>,
    invitation: &Invitation,
    mailed: &Mailed,
) -> bool {
    let Some(organizer) = known.organizer.as_deref() else {
        return false;
    };
    let stated = invitation
        .organizer
        .as_ref()
        .map(|stated| stated.address.as_str());
    if stated.is_some_and(|stated| !same_address(stated, organizer)) {
        return false;
    }
    if same_address(&mailed.from, organizer)
        || known
            .sent_by
            .as_deref()
            .is_some_and(|delegate| same_address(&mailed.from, delegate))
    {
        return true;
    }
    stated.is_some()
        && is_from(sender, mailed)
        && speaks_for(mailed, organizer, &invitation.attendees)
}

/// Whether `invitation` comes from the organizer it names, or from who, as
/// it says, sends for them; for the `first` message of an event also from
/// who shows to act for them. All there is to go by for an event whose
/// organizer is not known.
fn consistent(invitation: &Invitation, mailed: &Mailed, first: bool) -> bool {
    invitation.organizer.as_ref().is_none_or(|organizer| {
        same_address(&mailed.from, &organizer.address)
            || (first && speaks_for(mailed, &organizer.address, &invitation.attendees))
            || invitation
                .sent_by
                .as_deref()
                .is_some_and(|delegate| same_address(delegate, &mailed.from))
    })
}

/// Whether who mailed `invitation` may change the event as its record `held`
/// and that of its `series` have it.
fn permitted(
    held: Option<&InvitationRecord>,
    series: Option<&InvitationRecord>,
    invitation: &Invitation,
    mailed: &Mailed,
) -> bool {
    let known = || [held, series].into_iter().flatten();
    if known().all(|known| known.organizer.is_none()) {
        return consistent(invitation, mailed, known().next().is_none());
    }
    let sender = known_sender(held, series);
    known().any(|known| permits(known, sender, invitation, mailed))
}

/// Makes `record` say who may change its event: who may change its `series`,
/// else who `invitation`, the first message of the event, comes from and
/// names.
fn settle(
    record: &mut InvitationRecord,
    series: Option<&InvitationRecord>,
    invitation: &Invitation,
    mailed: &Mailed,
) {
    if let Some(series) = series.filter(|series| series.organizer.is_some()) {
        record.organizer.clone_from(&series.organizer);
        record.sent_by.clone_from(&series.sent_by);
        record.sender.clone_from(&series.sender);
        return;
    }
    record.organizer = invitation
        .organizer
        .as_ref()
        .map(|organizer| organizer.address.as_str())
        .or(Some(mailed.from.as_str()).filter(|from| !from.trim().is_empty()))
        .map(str::to_owned);
    record.sent_by.clone_from(&invitation.sent_by);
    record.sender = record
        .organizer
        .as_deref()
        .map(|organizer| acting_sender(mailed, organizer, &invitation.attendees));
}

/// Whether `invitation` holds a later version of the event than `record`.
pub(crate) fn newer(record: &InvitationRecord, invitation: &Invitation) -> bool {
    invitation.sequence > record.sequence
        || (invitation.sequence == record.sequence && invitation.stamp > record.stamp)
}

/// Whether `invitation` would change the known event, but who mailed it has
/// no say in that. The arguments are those of [`track`].
pub(crate) fn refuses(
    held: Option<&InvitationRecord>,
    series: Option<&InvitationRecord>,
    invitation: &Invitation,
    mailed: &Mailed,
) -> bool {
    let Some(known) = held.or(series) else {
        return false;
    };
    match invitation.method {
        InvitationMethod::Request | InvitationMethod::Publish | InvitationMethod::Add => {
            held.is_none_or(|held| newer(held, invitation))
                && !permitted(held, series, invitation, mailed)
        }
        InvitationMethod::Cancel => {
            held.is_none_or(|held| !held.cancelled && invitation.sequence >= held.sequence)
                && !permitted(held, series, invitation, mailed)
        }
        InvitationMethod::Reply => {
            invitation.sequence >= known.sequence
                && !invitation.attendees.is_empty()
                && !mailed.is_own(&mailed.from)
                && answering(held, series, invitation, mailed).is_none()
        }
        InvitationMethod::Counter
        | InvitationMethod::DeclineCounter
        | InvitationMethod::Refresh => false,
    }
}

/// Whether the exceptions `invitation` carries belong to the version of the
/// series `record` holds, once the invitation was tracked; `taken` when that
/// changed the record.
pub(crate) fn brings_exceptions(
    record: &InvitationRecord,
    invitation: &Invitation,
    mailed: &Mailed,
    taken: bool,
) -> bool {
    describes(invitation.method)
        && invitation.sequence == record.sequence
        && invitation.stamp >= record.stamp
        && (taken || permits(record, record.sender.as_deref(), invitation, mailed))
}

/// Whether `record` holds a later version of the event than `invitation`: a
/// higher `SEQUENCE`, or the same one with a later `DTSTAMP`.
pub(crate) fn outdated(record: &InvitationRecord, invitation: &Invitation) -> bool {
    invitation.sequence < record.sequence
        || (invitation.sequence == record.sequence && invitation.stamp < record.stamp)
}

/// The record after `invitation`, mailed as `mailed` says, was read or sent,
/// given the record `held` before it; `None` when the record stays as it is.
/// For one instance of a recurring event, `series` is the record of the
/// event itself.
///
/// The first message seen of an event is taken as it is, whoever passed it
/// on, unless it is a cancellation. After that only the organizer the
/// records name, the address they have for the organizer's `SENT-BY`, or the
/// service that mailed the first message for the organizer changes the event
/// (see [`permits`]):
///
/// - A request, publication or addition with a higher `SEQUENCE` than the
///   record's replaces the event: the attendees start over from what it
///   lists and the person's own answer no longer counts. With the same
///   `SEQUENCE` and a later `DTSTAMP` it replaces the event and keeps the
///   answers; with the same `DTSTAMP` it only adds attendees the record
///   lacks; an earlier one changes nothing.
/// - A cancellation with at least the record's `SEQUENCE` withdraws the
///   event until a request with a higher one revives it.
///
/// A reply with at least the record's `SEQUENCE` sets the status of the
/// attendee it answers for (see [`answering`]), unless the record holds a
/// later answer of theirs (`DTSTAMP`). It says nothing else of the event,
/// its `SEQUENCE` included.
/// Counter proposals, refresh requests and refusals of counters leave no
/// trace.
pub(crate) fn track(
    account: AccountId,
    held: Option<&InvitationRecord>,
    series: Option<&InvitationRecord>,
    invitation: &Invitation,
    mailed: &Mailed,
) -> Option<InvitationRecord> {
    let mut record = held.cloned().unwrap_or_else(|| blank(account, invitation));
    let permitted = || permitted(held, series, invitation, mailed);
    match invitation.method {
        InvitationMethod::Request | InvitationMethod::Publish | InvitationMethod::Add => {
            let first = held.is_none() && series.is_none();
            if !first && !permitted() {
                return None;
            }
            if held.is_none() || invitation.sequence > record.sequence {
                // Answers that came before any version of the event still
                // count.
                let answers = if record.organizer.is_none() {
                    std::mem::take(&mut record.attendees)
                } else {
                    Vec::new()
                };
                begin_version(&mut record, invitation, &answers);
            } else if outdated(&record, invitation) {
                return None;
            } else if invitation.stamp > record.stamp {
                record.stamp = invitation.stamp;
                record.cancelled |= withdraws(invitation);
                record.attendees = listed(invitation, &record.attendees);
            } else {
                let mut known: HashSet<String> = record
                    .attendees
                    .iter()
                    .map(|held| address_key(&held.participant.address))
                    .collect();
                for person in &invitation.attendees {
                    if known.insert(address_key(&person.address)) {
                        record
                            .attendees
                            .push(attendee(person, invitation.stamp.unwrap_or(0)));
                    }
                }
            }
        }
        InvitationMethod::Cancel => {
            if !permitted() || invitation.sequence < record.sequence {
                return None;
            }
            if held.is_none() || invitation.sequence > record.sequence {
                record.sequence = invitation.sequence;
                record.stamp = invitation.stamp;
            }
            record.cancelled = true;
        }
        InvitationMethod::Reply => {
            let known = held.or(series);
            if known.is_some_and(|known| invitation.sequence < known.sequence) {
                return None;
            }
            let answer = answering(held, series, invitation, mailed)?;
            let stamp = invitation.stamp.unwrap_or(0);
            let held = record
                .attendees
                .iter_mut()
                .find(|held| same_address(&held.participant.address, &answer.address));
            match held {
                Some(held) if stamp >= held.stamp => {
                    held.participant.status = answer.status;
                    if answer.name.is_some() {
                        held.participant.name.clone_from(&answer.name);
                    }
                    held.stamp = stamp;
                }
                Some(_) => {}
                None => record.attendees.push(attendee(answer, stamp)),
            }
        }
        InvitationMethod::Counter
        | InvitationMethod::DeclineCounter
        | InvitationMethod::Refresh => {
            return None;
        }
    }
    if invitation.method != InvitationMethod::Reply && record.organizer.is_none() {
        settle(&mut record, series, invitation, mailed);
    }
    (held != Some(&record)).then_some(record)
}

/// The record after the person answered the invitation `invitation` with
/// `response` as the attendee `address`, at `now`; `series` is as for
/// [`track`]. A version that was not taken over when it was read, as its
/// sender may not change the event, counts once the person answers it. Who
/// may change the event stays.
pub(crate) fn answered(
    account: AccountId,
    held: Option<InvitationRecord>,
    series: Option<&InvitationRecord>,
    invitation: &Invitation,
    address: &str,
    response: InvitationResponse,
    now: i64,
) -> InvitationRecord {
    let mut record = match held {
        Some(mut held) => {
            if newer(&held, invitation) {
                if invitation.sequence > held.sequence {
                    begin_version(&mut held, invitation, &[]);
                } else {
                    held.stamp = invitation.stamp;
                    held.attendees = listed(invitation, &held.attendees);
                }
            }
            // The calendar's event is of this message from now on, which
            // may be anyone's and does not tell who the first came from.
            held.sender.get_or_insert_default();
            held
        }
        None => {
            let mut record = blank(account, invitation);
            begin_version(&mut record, invitation, &[]);
            settle(&mut record, series, invitation, &Mailed::default());
            record
        }
    };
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
    invitation.state.superseded = invitation.sequence < record.sequence;
    invitation.state.cancelled =
        withdraws(invitation) || (record.cancelled && invitation.sequence <= record.sequence);
    if describes(invitation.method) && current {
        invitation.state.response = record.response;
        let answers: HashMap<String, &InvitationAttendee> = record
            .attendees
            .iter()
            .map(|held| (address_key(&held.participant.address), held))
            .collect();
        for person in &mut invitation.attendees {
            if let Some(held) = answers.get(&address_key(&person.address))
                && held.participant.status != ParticipationStatus::NeedsAction
            {
                person.status = held.participant.status;
            }
        }
    }
}

#[cfg(test)]
mod tests;
