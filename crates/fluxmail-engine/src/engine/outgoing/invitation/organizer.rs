//! Organizer-only assistance requires a local, fully accepted, newly
//! authored meeting. Neither a message's location nor its headers prove it.

pub(in crate::engine::outgoing) mod revision;

use fluxmail_proto::{
    AccountId, CalendarEvent, CalendarEventId, CalendarKind, EventStatus, EventTime, EventZone,
    IdentityId, Invitation, InvitationMethod, OutboxKind, Participant, ParticipantRole,
};
use sha2::{Digest, Sha256};

use super::{
    Engine, Error, InvitationRecord, Locked, OutboxEntry, OutboxPhase, invites, parse,
    validate_address,
};
use crate::InvitationProof;

/// The version which actually went to the server. Status and RSVP may
/// change as guests answer. A different schedule or roster does not match.
struct Meeting<'a> {
    account: AccountId,
    uid: &'a str,
    sequence: u32,
    stamp: i64,
    organizer: &'a str,
    summary: &'a str,
    start: &'a EventTime,
    end: &'a EventTime,
    location: Option<&'a str>,
    description: Option<&'a str>,
    guests: &'a [Participant],
}

fn address(input: &str) -> Option<String> {
    validate_address(input).ok()?;
    Some(invites::address_key(input))
}

fn same_recipients(guests: &[Participant], addresses: impl Iterator<Item = String>) -> bool {
    let mut actual: Vec<_> = addresses.collect();
    let mut listed: Vec<_> = guests
        .iter()
        .map(|guest| invites::address_key(&guest.address))
        .collect();
    actual.sort_unstable();
    listed.sort_unstable();
    actual == listed
}

impl<'a> Meeting<'a> {
    fn outgoing(account: AccountId, request: &'a Invitation, cancel: bool) -> Option<Self> {
        let method = if cancel {
            InvitationMethod::Cancel
        } else {
            InvitationMethod::Request
        };
        if request.method != method
            || request.recurrence.is_some()
            || request.recurrence_id.is_some()
            || !request.exceptions.is_empty()
            || !request.exdates.is_empty()
            || request.sent_by.is_some()
            || invites::withdraws(request) != cancel
            || (!cancel && request.attendees.iter().any(|guest| !guest.rsvp))
        {
            return None;
        }
        Some(Self {
            account,
            uid: &request.uid,
            sequence: request.sequence,
            stamp: request.stamp?,
            organizer: &request.organizer.as_ref()?.address,
            summary: request.summary.as_deref()?,
            start: request.start.as_ref()?,
            end: request.end.as_ref()?,
            location: request.location.as_deref(),
            description: request.description.as_deref(),
            guests: &request.attendees,
        })
    }

    fn held(record: &'a InvitationRecord, event: &'a CalendarEvent) -> Option<Self> {
        let organizer = &event.organizer.as_ref()?.address;
        if record.cancelled
            || record.uid != event.uid
            || !record.instance.is_empty()
            || !invites::same_address(record.organizer.as_deref()?, organizer)
            || event.status != EventStatus::Confirmed
            || event.recurrence.is_some()
            || !event.exdates.is_empty()
            || !event.overrides.is_empty()
            || !same_recipients(
                &event.attendees,
                record
                    .attendees
                    .iter()
                    .map(|guest| invites::address_key(&guest.participant.address)),
            )
        {
            return None;
        }
        Some(Self {
            account: record.account,
            uid: &record.uid,
            sequence: record.sequence,
            stamp: record.stamp?,
            organizer,
            summary: &event.summary,
            start: &event.start,
            end: &event.end,
            location: event.location.as_deref(),
            description: event.description.as_deref(),
            guests: &event.attendees,
        })
    }

    fn fingerprint(
        &self,
        identity: IdentityId,
        event: Option<CalendarEventId>,
    ) -> Option<InvitationProof> {
        let valid_time = |time: &EventTime| {
            if time.all_day {
                time.zone == EventZone::Floating && time.seconds.rem_euclid(86400) == 0
            } else {
                time.zone == EventZone::Utc
            }
        };
        if self.uid.trim().is_empty()
            || self.summary.trim().is_empty()
            || !valid_time(self.start)
            || !valid_time(self.end)
            || self.start.all_day != self.end.all_day
            || self.start.seconds >= self.end.seconds
            || self.guests.is_empty()
        {
            return None;
        }
        let organizer = address(self.organizer)?;
        let mut guests = Vec::with_capacity(self.guests.len());
        for guest in self.guests {
            let key = address(&guest.address)?;
            if key == organizer
                || !matches!(
                    guest.role,
                    ParticipantRole::Required | ParticipantRole::Optional
                )
            {
                return None;
            }
            guests.push((key, guest.role, &guest.name));
        }
        guests.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if guests
            .windows(2)
            .any(|pair| matches!(pair, [a, b] if a.0 == b.0))
        {
            return None;
        }
        // No plaintext copies of the invitation in outbox metadata. The
        // accepted fingerprint is also bound to this calendar event ID.
        let data = serde_json::to_vec(&(
            "organizer-v1",
            self.account,
            identity,
            event,
            self.uid,
            self.sequence,
            self.stamp,
            organizer,
            self.start,
            self.end,
            self.summary.trim(),
            self.location,
            self.description,
            guests,
        ))
        .ok()?;
        Some(InvitationProof {
            identity,
            digest: Sha256::digest(data).into(),
            origin: None,
            revision: None,
        })
    }
}

pub(in crate::engine::outgoing) fn queued(
    account: AccountId,
    identity: IdentityId,
    prepared: &invites::Prepared,
    origin: Option<[u8; 32]>,
    revision: Option<(&fluxmail_proto::CalendarMeetingReview, i64)>,
) -> Option<InvitationProof> {
    // Use the normalized spelling the calendar reader will see.
    let request = parse::ical::read(prepared.ics.as_bytes(), None)?;
    if request.uid != prepared.invitation.uid {
        return None;
    }
    let cancel = request.method == InvitationMethod::Cancel;
    let revision = match revision {
        Some((expected, stamp))
            if expected.sequence.checked_add(1)? == request.sequence && origin.is_some() =>
        {
            Some(crate::InvitationRevision {
                event: expected.event,
                instance: expected.instance,
                version: expected.version,
                prior_stamp: Some(stamp),
                start: request.start.as_ref()?.seconds,
                cancel,
            })
        }
        None if request.sequence == 0 && !cancel => None,
        _ => return None,
    };
    Some(InvitationProof {
        origin,
        revision,
        ..Meeting::outgoing(account, &request, cancel)?.fingerprint(identity, None)?
    })
}

pub(in crate::engine::outgoing) fn ready(entry: &OutboxEntry, now: i64) -> bool {
    entry.meeting.is_some()
        && entry.item.kind == OutboxKind::Send
        && !entry.reached
        && !entry.uncertain
        && entry.copies.is_empty()
        && (entry.phase.accepted()
            || matches!(entry.phase, OutboxPhase::ServerHeld { until } if until <= now))
}

/// Compare the queued intent, the actual MIME request and every envelope
/// recipient. A forwarded file or split delivery is insufficient.
pub(in crate::engine::outgoing) fn submitted(
    entry: &OutboxEntry,
    request: &Invitation,
    now: i64,
) -> Option<InvitationProof> {
    let queued = entry.meeting?;
    if !ready(entry, now) {
        return None;
    }
    let cancel = queued.revision.is_some_and(|change| change.cancel);
    let meeting = Meeting::outgoing(entry.item.account, request, cancel)?;
    (invites::same_address(meeting.organizer, &entry.envelope.from)
        && same_recipients(
            meeting.guests,
            entry
                .envelope
                .recipients
                .iter()
                .map(|to| invites::address_key(to)),
        )
        && meeting.fingerprint(queued.identity, None)?.digest == queued.digest)
        .then_some(queued)
}

fn matches_identity(
    storage: &Locked<'_>,
    meeting: &Meeting<'_>,
    id: IdentityId,
) -> Result<bool, Error> {
    Ok(storage.identity(id)?.is_some_and(|sender| {
        sender.account == meeting.account
            && invites::same_address(sender.address.as_str(), meeting.organizer)
    }))
}

pub(super) fn confirm(
    storage: &mut Locked<'_>,
    record: &InvitationRecord,
    submitted: InvitationProof,
) -> Result<(), Error> {
    let Some(event) = super::invitation_event(storage, record.account, &record.uid)? else {
        return Ok(());
    };
    let Some(meeting) = Meeting::held(record, &event) else {
        return Ok(());
    };
    if meeting
        .fingerprint(submitted.identity, None)
        .is_none_or(|proof| proof.digest != submitted.digest)
        || !matches_identity(storage, &meeting, submitted.identity)?
    {
        return Ok(());
    }
    if let Some(mut proof) = meeting.fingerprint(submitted.identity, Some(event.id)) {
        proof.origin = revision::accepted_origin(storage, record.account, &submitted)?;
        if storage.invitation_proof(record.account, &record.uid, "")? != Some(proof) {
            storage.confirm_invitation(record, proof)?;
        }
    }
    Ok(())
}

fn verified(
    storage: &Locked<'_>,
    account: AccountId,
    id: CalendarEventId,
    instance: i64,
    visible: bool,
) -> Result<Option<(CalendarEvent, InvitationRecord, InvitationProof)>, Error> {
    let Some(event) = storage.calendar_event(id)? else {
        return Ok(None);
    };
    if event.start.seconds != instance
        || !storage.calendars()?.iter().any(|calendar| {
            calendar.id == event.calendar
                && calendar.kind == CalendarKind::Invitations
                && calendar.account == Some(account)
                && (!visible || calendar.enabled)
        })
    {
        return Ok(None);
    }
    let Some(proof) = storage.invitation_proof(account, &event.uid, "")? else {
        return Ok(None);
    };
    let Some(record) = storage.invitation(account, &event.uid, "")? else {
        return Ok(None);
    };
    let Some(meeting) = Meeting::held(&record, &event) else {
        return Ok(None);
    };
    if proof.revision.is_some()
        || meeting
            .fingerprint(proof.identity, Some(id))
            .is_none_or(|p| p.digest != proof.digest)
        || !matches_identity(storage, &meeting, proof.identity)?
    {
        return Ok(None);
    }
    Ok(Some((event, record, proof)))
}

impl Engine {
    pub(in crate::engine) fn calendar_organizer(
        &self,
        account: AccountId,
        id: CalendarEventId,
        instance: i64,
    ) -> Result<Option<IdentityId>, Error> {
        let storage = self.shared.lock()?;
        let Some((_, _, proof)) = verified(&storage, account, id, instance, true)? else {
            return Ok(None);
        };
        if revision::pending(&storage, account, id, &proof, None)?.is_some() {
            return Ok(None);
        }
        Ok(Some(proof.identity))
    }
}
