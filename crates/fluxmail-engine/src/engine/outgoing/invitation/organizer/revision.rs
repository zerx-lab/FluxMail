//! Formal changes to one verified meeting. Neither the recipients, UID,
//! sequence nor sending identity come from the client's proposed change.

use super::{
    AccountId, CalendarEvent, CalendarEventId, Digest, Engine, Error, InvitationMethod,
    InvitationProof, Locked, OutboxEntry, ParticipantRole, Sha256, verified,
};
use crate::engine::outgoing::{self, DraftCheck};
use fluxmail_proto::{
    Account, CalendarMeetingChange as Change, CalendarMeetingReview as Review,
    CalendarMeetingState as State, ComposeId, Correspondent, Draft, Identity, IdentityId,
    NewInvitation, OutboxId, OutboxKind, ServerSettings,
};

/// Bind the route without copying account details or bearer tokens into
/// the outbox. Incoming account and submission host must both agree.
pub(in crate::engine::outgoing) fn route(
    account: &Account,
    identity: &Identity,
) -> Option<[u8; 32]> {
    let settings = account.settings.as_ref()?;
    let smtp = settings
        .smtp()
        .map(|server| server.host.to_ascii_lowercase());
    let data = serde_json::to_vec(&(
        "meeting-route-v1",
        account.id,
        account.mailbox_fingerprint(),
        smtp,
        identity.id,
        &identity.address,
        &identity.remote_id,
        &identity.reply_to,
    ))
    .ok()?;
    Some(Sha256::digest(data).into())
}

fn origin(
    storage: &Locked<'_>,
    account: AccountId,
    id: IdentityId,
    submitted: Option<&InvitationProof>,
) -> Result<Option<[u8; 32]>, Error> {
    let (Some(mailbox), Some(sender)) = (storage.account(account)?, storage.identity(id)?) else {
        return Ok(None);
    };
    let Some(route) = route(&mailbox, &sender) else {
        return Ok(None);
    };
    if sender.account != account || submitted.is_some_and(|request| request.origin != Some(route)) {
        return Ok(None);
    }
    let mut bound = Sha256::new();
    bound.update(route);
    if matches!(mailbox.settings, Some(ServerSettings::Jmap(_))) {
        let Some(opened) = storage.opened_mailbox(account)?.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        bound.update(opened.as_bytes());
    }
    Ok(Some(bound.finalize().into()))
}

pub(super) fn accepted_origin(
    storage: &Locked<'_>,
    account: AccountId,
    submitted: &InvitationProof,
) -> Result<Option<[u8; 32]>, Error> {
    origin(storage, account, submitted.identity, Some(submitted))
}

fn version(bound: [u8; 32], proof: &InvitationProof) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"meeting-review-v1");
    digest.update(bound);
    digest.update(proof.digest);
    digest.finalize().into()
}

pub(super) fn pending(
    storage: &Locked<'_>,
    account: AccountId,
    event: CalendarEventId,
    proof: &InvitationProof,
    except: Option<OutboxId>,
) -> Result<Option<State>, Error> {
    for queued in storage.outbox(Some(account))? {
        if Some(queued.item.id) == except {
            continue;
        }
        if queued.meeting.and_then(|p| p.revision).is_some_and(|r| {
            r.event == event
                && proof
                    .origin
                    .is_some_and(|bound| r.version == version(bound, proof))
        }) {
            let uncertain = queued.reached || queued.item.partial || outgoing::unconfirmed(&queued);
            return Ok(Some(if uncertain {
                State::Unconfirmed
            } else {
                State::Pending
            }));
        }
    }
    Ok(None)
}

/// All-day events have floating civil dates. Here only reject a date when
/// it has ended everywhere. The editor also checks the user's local day.
fn upcoming(all_day: bool, start: i64, now: i64) -> bool {
    if all_day {
        start.saturating_add(36 * 3600) > now
    } else {
        start > now
    }
}

fn review(
    storage: &Locked<'_>,
    account: AccountId,
    id: CalendarEventId,
    instance: i64,
    now: i64,
    sending: Option<OutboxId>,
) -> Result<Option<(Review, CalendarEvent)>, Error> {
    let Some((event, record, proof)) = verified(storage, account, id, instance, sending.is_none())?
    else {
        return Ok(None);
    };
    let Some(bound) = proof.origin else {
        return Ok(None);
    };
    if record.sequence == u32::MAX
        || !upcoming(event.start.all_day, instance, now)
        || origin(storage, account, proof.identity, None)? != Some(bound)
    {
        return Ok(None);
    }
    let review = Review {
        account,
        event: id,
        instance,
        identity: proof.identity,
        sequence: record.sequence,
        version: version(bound, &proof),
        state: pending(storage, account, id, &proof, sending)?.unwrap_or(State::Ready),
    };
    Ok(Some((review, event)))
}

pub(in crate::engine::outgoing) fn check_queue(
    storage: &Locked<'_>,
    expected: &Review,
    now: i64,
) -> Result<CalendarEvent, Error> {
    let (current, event) = review(
        storage,
        expected.account,
        expected.event,
        expected.instance,
        now,
        None,
    )?
    .ok_or(Error::CalendarChanged)?;
    if current != *expected || current.state != State::Ready {
        return Err(Error::CalendarChanged);
    }
    Ok(event)
}

/// Repeat the identity, origin, version and roster checks after offline
/// delays. Already accepted mail can always finish filing its sent copy.
pub(in crate::engine::outgoing) fn verify_submission(
    storage: &Locked<'_>,
    entry: &OutboxEntry,
    now: i64,
) -> Result<(), Error> {
    let Some(change) = entry.meeting.and_then(|proof| proof.revision) else {
        return Ok(());
    };
    if entry.item.accepted {
        return Ok(());
    }
    if outgoing::unconfirmed(entry) {
        return Err(Error::OutboxUnconfirmed(entry.item.id));
    }
    let (expected, event) = review(
        storage,
        entry.item.account,
        change.event,
        change.instance,
        now,
        Some(entry.item.id),
    )?
    .ok_or(Error::CalendarChanged)?;
    let Some(proof) = entry.meeting else {
        return Err(Error::CalendarChanged);
    };
    let Some(sender) = storage.identity(expected.identity)? else {
        return Err(Error::CalendarChanged);
    };
    let account = outgoing::configured(&**storage, entry.item.account)?;
    let recipients = entry
        .envelope
        .recipients
        .iter()
        .map(|to| crate::invites::address_key(to));
    if !upcoming(event.start.all_day, change.start, now)
        || expected.version != change.version
        || expected.state != State::Ready
        || expected.identity != proof.identity
        || route(&account, &sender) != proof.origin
        || crate::compose::wire_address(sender.address.as_str()) != entry.envelope.from
        || entry.envelope.identity != sender.remote_id
        || !super::same_recipients(&event.attendees, recipients)
    {
        return Err(Error::CalendarChanged);
    }
    Ok(())
}

pub(in crate::engine::outgoing::invitation) enum Recovery {
    Record,
    Repair,
    Skip,
}

/// The durable outbox acceptance, invitation record and local calendar are
/// three separate writes. Recover only the precise predecessor. A local
/// deletion, another mailbox or a later invitation must never be undone.
pub(in crate::engine::outgoing::invitation) fn recovery(
    storage: &Locked<'_>,
    account: AccountId,
    sent: &fluxmail_proto::Invitation,
    submitted: &InvitationProof,
) -> Result<Recovery, Error> {
    let Some(change) = submitted.revision else {
        return Ok(Recovery::Record);
    };
    let Some(event) = super::super::invitation_event(storage, account, &sent.uid)? else {
        return Ok(Recovery::Skip);
    };
    if event.id != change.event || event.status != fluxmail_proto::EventStatus::Confirmed {
        return Ok(Recovery::Skip);
    }
    let Some(mut record) = storage.invitation(account, &sent.uid, "")? else {
        return Ok(Recovery::Skip);
    };
    if record.sequence.checked_add(1) == Some(sent.sequence) && !record.cancelled {
        // Neither write happened. A newer stamp or a replaced mailbox
        // must not be overwritten by an older outbox checkpoint.
        let valid = storage
            .invitation_proof(account, &sent.uid, "")?
            .is_some_and(|proof| {
                proof.identity == submitted.identity
                    && proof
                        .origin
                        .is_some_and(|bound| version(bound, &proof) == change.version)
                    && super::Meeting::held(&record, &event)
                        .and_then(|meeting| meeting.fingerprint(proof.identity, Some(change.event)))
                        .is_some_and(|before| before.digest == proof.digest)
            });
        return Ok(if valid {
            Recovery::Record
        } else {
            Recovery::Skip
        });
    }
    if record.sequence != sent.sequence
        || record.stamp != sent.stamp
        || record.cancelled != change.cancel
    {
        return Ok(Recovery::Skip);
    }
    if super::Meeting::held(&record, &event)
        .and_then(|meeting| meeting.fingerprint(submitted.identity, None))
        .is_some_and(|held| held.digest == submitted.digest)
    {
        // The mirror is current. Only its proof may still be missing.
        return Ok(Recovery::Record);
    }
    if event.start.seconds != change.instance || sent.sequence == 0 || change.prior_stamp.is_none()
    {
        return Ok(Recovery::Skip);
    }
    record.cancelled = false;
    record.sequence -= 1;
    record.stamp = change.prior_stamp;
    let Some(prior) = super::Meeting::held(&record, &event)
        .and_then(|meeting| meeting.fingerprint(submitted.identity, Some(change.event)))
    else {
        return Ok(Recovery::Skip);
    };
    let Some(bound) = accepted_origin(storage, account, submitted)? else {
        return Ok(Recovery::Skip);
    };
    Ok(if version(bound, &prior) == change.version {
        Recovery::Repair
    } else {
        Recovery::Skip
    })
}

/// Clearing an unresolved outbox entry must not enable a fresh submission
/// of the same sequence. Invalidate only its own version, never a newer one.
pub(in crate::engine::outgoing) fn abandon(
    storage: &mut Locked<'_>,
    entry: &OutboxEntry,
) -> Result<(), Error> {
    let Some(change) = entry.meeting.and_then(|proof| proof.revision) else {
        return Ok(());
    };
    if !(entry.item.accepted || entry.item.partial || entry.reached || outgoing::unconfirmed(entry))
    {
        return Ok(());
    }
    let account = entry.item.account;
    if let Some(event) = storage.calendar_event(change.event)?
        && let Some(proof) = storage.invitation_proof(account, &event.uid, "")?
        && let Some(bound) = proof.origin
        && version(bound, &proof) == change.version
    {
        storage.forget_invitation_proof(account, &event.uid)?;
    }
    Ok(())
}

impl Engine {
    pub(in crate::engine) fn calendar_meeting_review(
        &self,
        account: AccountId,
        event: CalendarEventId,
        instance: i64,
    ) -> Result<Option<Review>, Error> {
        let storage = self.shared.lock()?;
        Ok(review(
            &storage,
            account,
            event,
            instance,
            self.shared.clock.now(),
            None,
        )?
        .map(|(snapshot, _)| snapshot))
    }

    pub(in crate::engine) fn revise_calendar_meeting(
        &self,
        expected: &Review,
        change: Change,
    ) -> Result<(), Error> {
        let (draft, stamp) = {
            let storage = self.shared.lock()?;
            let now = self.shared.clock.now();
            let event = check_queue(&storage, expected, now)?;
            let account = outgoing::configured(&*storage, expected.account)?;
            let sender = storage
                .identity(expected.identity)?
                .ok_or(Error::CalendarChanged)?;
            let stamp = storage
                .invitation(expected.account, &event.uid, "")?
                .and_then(|record| record.stamp)
                .ok_or(Error::CalendarChanged)?;
            (
                replacement(expected, event, change, &account, &sender, now)?,
                stamp,
            )
        };
        self.store_draft(
            draft,
            None,
            OutboxKind::Send,
            None,
            None,
            Some(DraftCheck::Revision(expected, stamp)),
        )?;
        outgoing::announce_queued(&self.shared, expected.account)
    }
}

fn replacement(
    expected: &Review,
    event: CalendarEvent,
    change: Change,
    account: &Account,
    sender: &Identity,
    now: i64,
) -> Result<Draft, Error> {
    let mut start = event.start;
    let mut end = event.end;
    let (method, location) = match change {
        Change::Cancel => (InvitationMethod::Cancel, event.location),
        Change::Update {
            start: next,
            end: until,
            location,
        } => {
            let location = location
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            if next >= until
                || !upcoming(start.all_day, next, now)
                || start.all_day && (next.rem_euclid(86400) != 0 || until.rem_euclid(86400) != 0)
                || location
                    .as_deref()
                    .is_some_and(|value| value.chars().any(char::is_control))
                || next == start.seconds && until == end.seconds && location == event.location
            {
                return Err(Error::CalendarChanged);
            }
            start.seconds = next;
            end.seconds = until;
            (InvitationMethod::Request, location)
        }
    };
    let mut to = Vec::new();
    let mut cc = Vec::new();
    let mut attendees = event.attendees;
    for guest in &mut attendees {
        guest.rsvp = method == InvitationMethod::Request;
        let recipient = Correspondent {
            name: guest.name.clone(),
            address: guest.address.clone(),
        };
        match guest.role {
            ParticipantRole::Required => to.push(recipient),
            ParticipantRole::Optional => cc.push(recipient),
            _ => return Err(Error::CalendarChanged),
        }
    }
    Ok(Draft {
        compose: ComposeId(0),
        account: account.id,
        identity: Some(sender.id),
        expected_sender: Some(sender.address.as_str().to_owned()),
        expected_mailbox: Some(account.mailbox_fingerprint()),
        to,
        cc,
        bcc: Vec::new(),
        subject: event.summary,
        text: None,
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        deliver_by: None,
        invitation: Some(NewInvitation {
            method,
            uid: Some(event.uid),
            sequence: expected
                .sequence
                .checked_add(1)
                .ok_or(Error::CalendarChanged)?,
            summary: None,
            location,
            description: event.description,
            start,
            end: Some(end),
            recurrence: None,
            attendees,
        }),
    })
}
