//! Keep the choice in the outbox until the server accepts the reply.
//! A failed or cancelled delivery never changes the last confirmed answer.
//! The message and calendar share one queue per account, UID and instance.

use super::{
    Error, Invitation, InvitationRecord, Locked, OutboxEntry, Participant, compose, deleted_here,
    invites, record_answer,
};
use crate::{InvitationAttendee, InvitationDispatch};
use fluxmail_proto::{AccountId, Identity, InvitationReply, OutboxId};

type Version = (u32, Option<i64>);

fn version(record: &InvitationRecord) -> Version {
    (record.sequence, record.stamp)
}

fn person<'a>(record: &'a InvitationRecord, address: &str) -> Option<&'a InvitationAttendee> {
    record
        .attendees
        .iter()
        .find(|a| invites::same_address(&a.participant.address, address))
}

impl InvitationDispatch {
    pub(super) fn prepare(
        storage: &Locked<'_>,
        identity: &Identity,
        mut request: Box<Invitation>,
        choice: InvitationReply,
        attendee: Participant,
        from_calendar: bool,
    ) -> Result<Self, Error> {
        let account = identity.account;
        if storage.identity(identity.id)?.as_ref() != Some(identity)
            || storage
                .message_location(choice.message)?
                .is_none_or(|m| m.account != account)
        {
            return Err(Error::CalendarChanged);
        }
        let instance = invites::instance_key(choice.recurrence_id.as_ref());
        let held = storage.invitation(account, &choice.uid, &instance)?;
        let series = if instance.is_empty() {
            None
        } else {
            storage.invitation(account, &choice.uid, "")?
        };
        // An earlier copy of the version held still asks the same thing: only
        // a higher `SEQUENCE` leaves nothing of it to answer.
        if held.as_ref().is_some_and(|r| {
            r.sequence > choice.sequence || (r.cancelled && r.sequence == choice.sequence)
        }) || series
            .as_ref()
            .is_some_and(|r| r.cancelled && r.sequence >= choice.sequence)
        {
            return Err(Error::CalendarChanged);
        }

        // Recreate an event only when explicitly answering a previously
        // deleted invitation or choosing to accept an unverified update.
        // A routine RSVP alters just the answer, even if a local deletion
        // takes place while delivery is pending.
        let attendance_only = from_calendar
            || held
                .as_ref()
                .is_some_and(|r| invites::outdated(r, &request))
            || (!request.state.refused
                && match &held {
                    Some(record) => !deleted_here(storage, account, record)?,
                    None => false,
                });
        request.exceptions.clear();
        request.comment = None;
        if attendance_only {
            request.summary = None;
            request.description = None;
            request.location = None;
            request.recurrence = None;
            request.start = None;
            request.end = None;
            request.exdates.clear();
            request.attendees.clear();
        }
        let participant = held
            .as_ref()
            .and_then(|r| person(r, &attendee.address))
            .cloned();
        Ok(Self {
            choice,
            identity: identity.id,
            request,
            attendance_only,
            attendee,
            version: held.as_ref().map(version),
            series: series.as_ref().map(version),
            previous: held.as_ref().and_then(|r| r.response),
            participant,
        })
    }

    /// Other attendees may have answered in the meantime. An organizer
    /// update, cancellation or change to our own participation is different.
    fn current(&self, storage: &Locked<'_>, account: AccountId) -> Result<bool, Error> {
        let instance = invites::instance_key(self.choice.recurrence_id.as_ref());
        let held = storage.invitation(account, &self.choice.uid, &instance)?;
        if held.as_ref().map(version) != self.version
            || held
                .as_ref()
                .is_some_and(|r| r.cancelled && r.sequence >= self.choice.sequence)
            || held.as_ref().and_then(|r| r.response) != self.previous
            || held
                .as_ref()
                .and_then(|r| person(r, &self.attendee.address))
                != self.participant.as_ref()
        {
            return Ok(false);
        }
        self.series_current(storage, account)
    }

    fn series_current(&self, storage: &Locked<'_>, account: AccountId) -> Result<bool, Error> {
        if self.choice.recurrence_id.is_some() {
            let series = storage.invitation(account, &self.choice.uid, "")?;
            if series.as_ref().map(version) != self.series
                || series
                    .as_ref()
                    .is_some_and(|r| r.cancelled && r.sequence >= self.choice.sequence)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The local invitation record and the calendar mirror are separate
    /// writes. A crash can leave just the former. Only repair this exact
    /// reply, never an older choice, newer schedule or local deletion.
    fn recorded(&self, storage: &Locked<'_>, account: AccountId, at: i64) -> Result<bool, Error> {
        let key = invites::instance_key(self.choice.recurrence_id.as_ref());
        let Some(held) = storage.invitation(account, &self.choice.uid, &key)? else {
            return Ok(false);
        };
        // Answering an earlier copy leaves the later stamp held before.
        let stamp = self
            .version
            .filter(|(sequence, _)| *sequence == self.choice.sequence)
            .map_or(self.request.stamp, |(_, stamp)| {
                stamp.max(self.request.stamp)
            });
        Ok(!held.cancelled
            && version(&held) == (self.choice.sequence, stamp)
            && held.response == Some(self.choice.response)
            && person(&held, &self.attendee.address).is_some_and(|answer| {
                answer.stamp == at && answer.participant.status == self.attendee.status
            })
            && self.series_current(storage, account)?
            && !deleted_here(storage, account, &held)?)
    }

    pub(in crate::engine::outgoing) fn replacement(
        &self,
        storage: &Locked<'_>,
        account: AccountId,
    ) -> Result<Option<OutboxId>, Error> {
        for old in storage.outbox(Some(account))? {
            if old.item.accepted || !old.dispatch.as_ref().is_some_and(|p| self.same_meeting(p)) {
                continue;
            }
            if self.may_replace(account, &old) {
                return Ok(Some(old.item.id));
            }
            return Err(Error::OutboxBusy(old.item.id));
        }
        Ok(None)
    }
}

/// Run again at the submission checkpoint. A worker may have been waiting
/// for a connection since it claimed the job.
pub(in crate::engine::outgoing) fn verify(
    storage: &Locked<'_>,
    entry: &OutboxEntry,
) -> Result<(), Error> {
    let Some(reply) = entry.dispatch.as_ref().filter(|_| !entry.item.accepted) else {
        return Ok(());
    };
    let account = entry.item.account;
    let same_sender = storage.identity(reply.identity)?.is_some_and(|identity| {
        identity.account == account
            && invites::same_address(identity.address.as_str(), &reply.attendee.address)
            && compose::wire_address(identity.address.as_str()) == entry.envelope.from
    });
    let same_organizer = reply.request.organizer.as_ref().is_some_and(|organizer| {
        matches!(entry.envelope.recipients.as_slice(), [to] if compose::wire_address(&organizer.address) == *to)
    });
    // The invitation's row may be gone by now, expunged or synced anew under
    // another id; the answer stands without it.
    if !same_sender
        || !same_organizer
        || storage
            .message_location(reply.choice.message)?
            .is_some_and(|m| m.account != account)
        || !reply.current(storage, account)?
    {
        return Err(Error::CalendarChanged);
    }
    Ok(())
}

/// The acceptance checkpoint is durable before this runs. Repeating this
/// step on startup must not undo a more recent answer.
pub(in crate::engine::outgoing) fn confirmed(
    storage: &mut Locked<'_>,
    entry: &OutboxEntry,
) -> Result<(), Error> {
    let Some(reply) = entry.dispatch.as_ref().filter(|_| entry.item.accepted) else {
        return Ok(());
    };
    let account = entry.item.account;
    let replay = !reply.current(storage, account)?;
    if replay && !reply.recorded(storage, account, entry.item.queued_at)? {
        return Ok(());
    }
    let message = storage
        .message_location(reply.choice.message)?
        .map(|_| reply.choice.message);
    let mut request = reply.request.clone();
    record_answer(
        storage,
        account,
        message,
        &mut request,
        (reply.attendee.clone(), reply.choice.response),
        entry.item.queued_at,
        replay || reply.attendance_only,
    )
}
