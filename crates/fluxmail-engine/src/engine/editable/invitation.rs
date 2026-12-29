//! The narrow invitation format that the single-meeting composer can
//! recreate without losing scheduling data. The UID convention identifies
//! a format, never the author. The draft source and identity are checked by
//! the caller just as they are for other outgoing messages.

use std::collections::HashSet;

use fluxmail_proto::{
    Draft, EditableDraft, EventTime, EventZone, Identity, Invitation, InvitationMethod,
    NewInvitation, ParticipantRole, ParticipationStatus,
};

use crate::{Error, compose, invites};

pub(super) const REFUSED: Error = Error::NotEditable("the invitation cannot be safely recreated");

const AUTO: &str = "fm-request-1a-";
const WRITTEN: &str = "fm-request-1w-";

/// Only a new request gets a marker. A caller-supplied UID (even with
/// sequence zero) could be an update and must keep its original meaning.
pub(in crate::engine) fn marker(draft: &Draft, automatic: bool) -> Option<&'static str> {
    let request = draft.invitation.as_ref()?;
    supported(draft, request).then_some(if automatic { AUTO } else { WRITTEN })
}

fn instant(time: &EventTime) -> bool {
    if time.all_day {
        time.seconds.rem_euclid(86_400) == 0
            && matches!(time.zone, EventZone::Floating | EventZone::Utc)
    } else {
        time.zone == EventZone::Utc
    }
}

fn supported(draft: &Draft, request: &NewInvitation) -> bool {
    let Some(end) = &request.end else {
        return false;
    };
    if request.method != InvitationMethod::Request
        || request.uid.is_some()
        || request.sequence != 0
        || request.recurrence.is_some()
        || request.summary.is_some()
        || draft.subject.trim().is_empty()
        || draft.reply_of.is_some()
        || draft.forward_of.is_some()
        || request.start.all_day != end.all_day
        || !instant(&request.start)
        || !instant(end)
        || end.seconds <= request.start.seconds
        || request.attendees.is_empty()
        || !draft.bcc.is_empty()
        || request.attendees.len() != draft.to.len() + draft.cc.len()
    {
        return false;
    }
    let recipients = draft
        .to
        .iter()
        .map(|to| (to, ParticipantRole::Required))
        .chain(draft.cc.iter().map(|cc| (cc, ParticipantRole::Optional)));
    let mut seen = HashSet::new();
    recipients
        .zip(&request.attendees)
        .all(|((person, role), attendee)| {
            role == attendee.role
                && attendee.status == ParticipationStatus::NeedsAction
                && attendee.rsvp
                && compose::same_address(&person.address, &attendee.address)
                && seen.insert(compose::wire_address(&person.address).to_ascii_lowercase())
        })
}

pub(super) fn restore(
    edited: &mut EditableDraft,
    identity: &Identity,
    message_id: Option<&str>,
    event: Invitation,
    calendar: &str,
) -> Result<(), Error> {
    let message_id = message_id.ok_or(REFUSED)?;
    let automatic = if event.uid.strip_prefix(AUTO) == Some(message_id) {
        true
    } else if event.uid.strip_prefix(WRITTEN) == Some(message_id) {
        false
    } else {
        return Err(REFUSED);
    };
    let organizer = event.organizer.ok_or(REFUSED)?;
    if !compose::same_address(&organizer.address, identity.address.as_str())
        || event.summary.as_deref().map(str::trim) != Some(edited.draft.subject.trim())
        || event.recurrence_id.is_some()
        || !event.exceptions.is_empty()
        || !event.exdates.is_empty()
    {
        return Err(REFUSED);
    }
    let request = NewInvitation {
        method: event.method,
        // Nothing was sent. A new edit is still a new invitation, never a
        // write against an event with the UID from the saved message.
        uid: None,
        sequence: event.sequence,
        summary: None,
        location: event.location,
        description: event.description,
        start: event.start.ok_or(REFUSED)?,
        end: event.end,
        recurrence: event.recurrence,
        attendees: event.attendees,
    };
    if !supported(&edited.draft, &request) {
        return Err(REFUSED);
    }
    // The general iCalendar reader tolerates features it does not model.
    // Require a lossless round trip, including unknown properties, extra
    // events and parameters. A MIME transport may normalize CRLF to LF.
    let expected = invites::prepare(
        &request,
        &organizer,
        event.summary.as_deref().ok_or(REFUSED)?,
        || event.uid,
        event.stamp.ok_or(REFUSED)?,
    )
    .map_err(|_| REFUSED)?;
    if !calendar
        .trim_end_matches(['\r', '\n'])
        .lines()
        .eq(expected.ics.trim_end_matches(['\r', '\n']).lines())
    {
        return Err(REFUSED);
    }
    // Suppress only the original generated fallback. Typed text can be
    // identical to it, and another client may have since edited the body.
    if automatic
        && edited
            .html
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        && edited.text == super::unix_lines(expected.text).trim_end()
    {
        edited.text.clear();
        edited.html = None;
    }
    edited.draft.invitation = Some(request);
    Ok(())
}
