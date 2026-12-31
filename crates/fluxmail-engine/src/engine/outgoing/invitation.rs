//! Calendar invitations in mail (iMIP, RFC 6047): reading a message's event
//! in the light of what the account remembers of it, answering an invitation,
//! and remembering the events the account invites to.

mod calendar;
pub(super) mod dispatch;
pub(super) mod organizer;

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, Invitation, InvitationMethod, InvitationResponse,
    MailboxRole, MessageBody, MessageId, OutboxKind, Participant, ParticipationStatus,
};

use super::super::calendar::{deleted_here, invitation_event, lone_instance, mirror_invitation};
use super::{
    Engine, announce_queued, choose_identity, configured, invalid, sender, store_copies,
    validate_address,
};
use crate::compose::{self, Calendar, Outgoing, Reply};
use crate::engine::keys;
use crate::invites::{self, Event, Mailed};
use crate::shared::{Ctx, Locked};
use crate::{Error, InvitationRecord, NewOutbox, OutboxEntry, OutboxPhase, parse};

/// Who mailed `message` of `account`, which holds `invitation` and asks for
/// answers at `reply_to`. `Sender` is known only of a message whose raw
/// bytes are kept.
fn mailed(
    storage: &Locked<'_>,
    account: AccountId,
    message: MessageId,
    invitation: &Invitation,
    reply_to: &[Correspondent],
) -> Result<Mailed, Error> {
    let mut mailed = Mailed::by(&from_address(storage, message)?.unwrap_or_default());
    if invitation.method == InvitationMethod::Reply {
        mailed.own = storage
            .identities(Some(account))?
            .iter()
            .map(|identity| identity.address.as_str().to_owned())
            .collect();
    }
    let in_person = invitation
        .organizer
        .as_ref()
        .is_some_and(|organizer| invites::same_address(&organizer.address, &mailed.from));
    if in_person {
        return Ok(mailed);
    }
    mailed.reply_to = reply_to
        .iter()
        .map(|person| person.address.clone())
        .collect();
    if invitation.method != InvitationMethod::Reply {
        mailed.sender = storage
            .message_body(message)?
            .and_then(|raw| parse::reply_to_and_sender(&raw).1);
    }
    Ok(mailed)
}

fn from_address(storage: &Locked<'_>, message: MessageId) -> Result<Option<String>, Error> {
    Ok(storage
        .summaries(&[message])?
        .pop()
        .and_then(|summary| summary.from)
        .map(|from| from.address))
}

/// Fills in who may change the event of `record` when it is from before that
/// was kept: what the event in the calendar and the message it came from say.
fn recover(
    storage: &Locked<'_>,
    account: AccountId,
    record: Option<&mut InvitationRecord>,
) -> Result<(), Error> {
    let Some(record) =
        record.filter(|record| record.organizer.is_none() || record.sender.is_none())
    else {
        return Ok(());
    };
    let Some(event) = invitation_event(storage, account, &record.uid)? else {
        return Ok(());
    };
    if record.organizer.is_none() {
        record.organizer = event.organizer.map(|organizer| organizer.address);
    }
    let Some(organizer) = record.organizer.as_deref() else {
        return Ok(());
    };
    if record.sender.is_some() {
        return Ok(());
    }
    let own = storage
        .identities(Some(account))?
        .iter()
        .any(|identity| invites::same_address(identity.address.as_str(), organizer));
    if own {
        record.sender = Some(String::new());
        return Ok(());
    }
    let Some(message) = event.message else {
        return Ok(());
    };
    let Some(from) = from_address(storage, message)? else {
        return Ok(());
    };
    if invites::same_address(&from, organizer) {
        record.sender = Some(String::new());
    } else if let Some(raw) = storage.message_body(message)? {
        let (reply_to, sender) = parse::reply_to_and_sender(&raw);
        let mailed = Mailed {
            from,
            reply_to,
            sender,
            own: Vec::new(),
        };
        record.sender = Some(invites::acting_sender(&mailed, organizer, &event.attendees));
    }
    Ok(())
}

/// The account's record of the event of `invitation`, and the one that says
/// who may change it along with that: for an instance that of the event
/// itself, without one that of an instance that came before.
fn known_records(
    storage: &Locked<'_>,
    account: AccountId,
    invitation: &Invitation,
) -> Result<(Option<InvitationRecord>, Option<InvitationRecord>), Error> {
    let uid = invitation.uid.as_str();
    let instance = invites::instance_key(invitation.recurrence_id.as_ref());
    let mut held = storage.invitation(account, uid, &instance)?;
    let mut series = if instance.is_empty() {
        lone_instance_record(storage, account, uid)?
    } else {
        match storage.invitation(account, uid, "")? {
            Some(series) => Some(series),
            None => lone_instance_record(storage, account, uid)?,
        }
    };
    recover(storage, account, held.as_mut())?;
    recover(storage, account, series.as_mut())?;
    Ok((held, series))
}

/// Updates the account's record of the event of `invitation`, mailed as
/// `mailed` says, and the event in its calendar, exceptions included (see
/// [`invites::track`]). An event the person deleted comes back only with a
/// later version. Returns the record; `None` when there is none.
fn remember(
    storage: &mut Locked<'_>,
    account: AccountId,
    message: Option<MessageId>,
    invitation: &mut Invitation,
    mailed: &Mailed,
    now: i64,
) -> Result<Option<InvitationRecord>, Error> {
    let uid = invitation.uid.as_str();
    let instance = invites::instance_key(invitation.recurrence_id.as_ref());
    let (held, series) = known_records(storage, account, invitation)?;
    // Where the record's own `DTSTAMP` is not known, that of the message
    // does not make it a later one.
    let later = held.as_ref().is_none_or(|held| {
        invitation.sequence > held.sequence
            || (held.stamp.is_some() && invites::newer(held, invitation))
    });
    let refused = invites::refuses(held.as_ref(), series.as_ref(), invitation, mailed);
    let answering = (invitation.method == InvitationMethod::Reply)
        .then(|| invites::answering(held.as_ref(), series.as_ref(), invitation, mailed))
        .flatten()
        .map(|person| person.address.clone());
    let tracked = invites::track(account, held.as_ref(), series.as_ref(), invitation, mailed);
    let changed = tracked.is_some();
    if let Some(record) = &tracked
        && !storage.put_invitation(record)?
    {
        return Ok(None);
    }
    let Some(record) = tracked.or(held) else {
        invitation.state.refused = refused;
        return Ok(None);
    };
    let mut exceptions = Vec::new();
    if instance.is_empty() && invites::brings_exceptions(&record, invitation, mailed, changed) {
        let organizer = Mailed::by(record.organizer.as_deref().unwrap_or(&mailed.from));
        for exception in &invitation.exceptions {
            if exception.recurrence_id.is_none() {
                continue;
            }
            let instance = invites::instance_key(exception.recurrence_id.as_ref());
            let held = storage.invitation(account, uid, &instance)?;
            if let Some(tracked) =
                invites::track(account, held.as_ref(), Some(&record), exception, &organizer)
            {
                storage.put_invitation(&tracked)?;
                let mut exception = exception.clone();
                invites::overlay(&tracked, &mut exception);
                exceptions.push((exception, tracked.cancelled));
            }
        }
    }
    invites::overlay(&record, invitation);
    invitation.state.refused = refused;
    if (changed || !exceptions.is_empty()) && (later || !deleted_here(storage, account, &record)?) {
        let answer = answering.map(|address| invites::own_answer(invitation, &address));
        mirror_invitation(
            storage,
            account,
            message,
            answer.as_ref().unwrap_or(invitation),
            &exceptions,
            &record,
            now,
        )?;
    }
    Ok(Some(record))
}

/// The record of an instance the account holds of the event `uid` whose
/// series it never got.
fn lone_instance_record(
    storage: &Locked<'_>,
    account: AccountId,
    uid: &str,
) -> Result<Option<InvitationRecord>, Error> {
    let Some(instance) = lone_instance(storage, account, uid)? else {
        return Ok(None);
    };
    let instance = invites::instance_key(Some(&instance));
    Ok(storage.invitation(account, uid, &instance)?)
}

impl Engine {
    /// Reads the invitation of `body` against the account's record of the
    /// event and updates the record: a later message, an answer or a
    /// cancellation changes what an earlier one means (see
    /// [`invites::track`]), when its sender may say so. The invitation gets
    /// its [`state`] and the answers of the attendees.
    ///
    /// [`state`]: fluxmail_proto::Invitation::state
    pub(in crate::engine) fn track_invitation(
        &self,
        account: AccountId,
        message: MessageId,
        body: &mut MessageBody,
    ) -> Result<(), Error> {
        let Some(invitation) = body.invitation.as_deref_mut() else {
            return Ok(());
        };
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        // Opening a draft is not delivery. Re-read its current location:
        // moving a message can put it in Drafts without changing its flags.
        let location = storage
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?;
        if location.account != account {
            return Err(Error::CrossAccount);
        }
        if location.flags.draft
            || storage
                .mailbox(location.mailbox)?
                .is_none_or(|mailbox| mailbox.mailbox.role == MailboxRole::Drafts)
        {
            body.invitation = None;
            return Ok(());
        }
        let mailed = mailed(&storage, account, message, invitation, &body.reply_to)?;
        let record = remember(
            &mut storage,
            account,
            Some(message),
            invitation,
            &mailed,
            now,
        )?;
        if record.is_none() {
            invitation.state.cancelled = invites::withdraws(invitation);
        }
        Ok(())
    }

    /// Queues the answer `response` to the invitation `message` holds: an
    /// iTIP `REPLY` (RFC 5546 section 3.2.3) to the organizer, from the
    /// identity the event invites, with the event's `UID`, `SEQUENCE` and
    /// `RECURRENCE-ID` and only that identity as attendee.
    pub(in crate::engine) fn respond_to_invitation(
        &self,
        account: AccountId,
        message: MessageId,
        response: InvitationResponse,
        comment: Option<String>,
    ) -> Result<(), Error> {
        self.answer_request(account, message, response, comment, None)
    }

    fn answer_request(
        &self,
        account: AccountId,
        message: MessageId,
        response: InvitationResponse,
        comment: Option<String>,
        target: Option<calendar::Target>,
    ) -> Result<(), Error> {
        let links = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(message)?
                .ok_or(Error::MessageNotFound(message))?;
            if location.account != account {
                return Err(Error::CrossAccount);
            }
            storage
                .message_links(message)?
                .ok_or(Error::MessageNotFound(message))?
        };
        let mut invitation = self
            .message_body(message)?
            .invitation
            .ok_or_else(|| invalid("the message holds no calendar invitation"))?;
        if let Some(target) = &target {
            target.select(&mut invitation)?;
        }
        if invitation.method != InvitationMethod::Request {
            return Err(invalid("the message does not ask for an answer"));
        }
        if invitation.state.cancelled {
            return Err(invalid("the organizer cancelled the event"));
        }
        if invitation.state.superseded {
            return Err(invalid(
                "a later version of the event is known: answer that one",
            ));
        }
        let organizer = invitation
            .organizer
            .as_ref()
            .ok_or_else(|| invalid("the invitation names no organizer"))?;
        validate_address(&organizer.address)?;
        let (identity, invited) = {
            let mut storage = self.shared.lock()?;
            let row = configured(&*storage, account)?;
            choose_identity(&mut storage, &row, None)?;
            let mut identities = storage.identities(Some(account))?;
            // The default identity answers when it is among the invited.
            identities.sort_by_key(|identity| !identity.is_default);
            identities
                .into_iter()
                .find_map(|identity| {
                    let invited = invitation.attendees.iter().find(|attendee| {
                        invites::same_address(&attendee.address, identity.address.as_str())
                    })?;
                    Some((identity, invited.clone()))
                })
                .ok_or_else(|| invalid("none of the account's addresses is invited to the event"))?
        };
        let from = sender(&identity);
        validate_address(&from.address)?;
        let now = self.shared.clock.now();
        let me = Participant {
            address: invited.address.trim().to_owned(),
            name: from.name.clone().or(invited.name.clone()),
            role: invited.role,
            status: ParticipationStatus::from(response),
            rsvp: false,
        };
        let comment = comment.filter(|comment| !comment.trim().is_empty());
        let event = Event {
            method: InvitationMethod::Reply,
            uid: &invitation.uid,
            sequence: invitation.sequence,
            stamp: now,
            recurrence_id: invitation.recurrence_id.as_ref(),
            summary: invitation.summary.as_deref(),
            location: None,
            description: None,
            start: invitation.start.as_ref(),
            end: invitation.end.as_ref(),
            recurrence: None,
            status: None,
            comment: comment.as_deref(),
            organizer,
            attendees: std::slice::from_ref(&me),
        };
        let ics = invites::write(&event);
        let (verb, subject) = match response {
            InvitationResponse::Accepted => ("accepted", "Accepted"),
            InvitationResponse::Tentative => ("tentatively accepted", "Tentative"),
            InvitationResponse::Declined => ("declined", "Declined"),
        };
        let title = invitation.summary.as_deref().unwrap_or("(no title)");
        let who = me.name.as_deref().unwrap_or(&me.address);
        let text = format!(
            "{who} has {verb} the invitation.\n\n{}",
            invites::describe(&Event {
                comment: None,
                ..event
            })
        );
        let outgoing = Outgoing {
            message_id: compose::new_message_id(&from.address),
            from,
            reply_to: None,
            to: vec![Correspondent {
                name: organizer.name.clone(),
                address: organizer.address.trim().to_owned(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: format!("{subject}: {title}"),
            text: Some(match &comment {
                Some(comment) => format!("{text}\n{comment}\n"),
                None => text,
            }),
            html: None,
            files: Vec::new(),
            reply: Some(Reply {
                message_id: links.message_id.unwrap_or_default(),
                in_reply_to: links.in_reply_to,
                references: links.references,
            }),
            date: now,
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: Vec::new(),
            calendar: Some(Calendar {
                method: InvitationMethod::Reply,
                ics,
            }),
        };
        let envelope = compose::envelope(&outgoing);
        let raw = compose::build(&outgoing);
        store_copies(
            &self.shared,
            NewOutbox {
                compose: ComposeId(0),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw,
                envelope,
                subject: outgoing.subject,
                to: outgoing.to,
                replaces: None,
                reply_of: Some(message),
                forward_of: None,
                receipt_for: None,
                queued_at: now,
                schedule: None,
            },
            Vec::new(),
            &[],
            None,
            None,
            |storage| {
                if let Some(target) = &target {
                    target.check(storage, account, message, &identity, &invitation)?;
                }
                let choice = fluxmail_proto::InvitationReply {
                    message,
                    uid: invitation.uid.clone(),
                    sequence: invitation.sequence,
                    recurrence_id: invitation.recurrence_id.clone(),
                    response,
                };
                crate::InvitationDispatch::prepare(
                    storage,
                    &identity,
                    invitation,
                    choice,
                    me,
                    target.is_some(),
                )
                .map(Some)
            },
        )?;
        announce_queued(&self.shared, account)
    }
}

fn record_answer(
    storage: &mut Locked<'_>,
    account: AccountId,
    message: Option<MessageId>,
    invitation: &mut Invitation,
    (me, response): (Participant, InvitationResponse),
    now: i64,
    attendance_only: bool,
) -> Result<(), Error> {
    let (held, series) = known_records(storage, account, invitation)?;
    let record = invites::answered(
        account,
        held,
        series.as_ref(),
        invitation,
        &me.address,
        response,
        now,
    );
    storage.put_invitation(&record)?;
    invites::overlay(&record, invitation);
    if attendance_only
        || invites::outdated(&record, invitation)
        || (response == InvitationResponse::Declined && deleted_here(storage, account, &record)?)
    {
        // A later copy of the same version is known: the answer counts
        // for it, and what this one says of the event does not. Nor does
        // declining bring back an event the person deleted.
        invitation.method = InvitationMethod::Reply;
        invitation.attendees = vec![me];
    }
    mirror_invitation(storage, account, message, invitation, &[], &record, now)?;
    Ok(())
}

/// Remembers the event of an invitation or cancellation a server has taken,
/// so that the answers that come back reach its attendees. Not before that:
/// one taken back inside its undo window told nobody anything.
pub(super) fn remember_sent_invitation(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    if entry.item.kind != OutboxKind::Send || entry.dispatch.is_some() {
        return Ok(()); // Applied under the durable acceptance checkpoint.
    }
    const CALENDAR: &[u8] = b"text/calendar";
    let Some(raw) = ctx.lock()?.outbox_raw(entry.item.id)? else {
        return Ok(());
    };
    let in_clear = raw
        .windows(CALENDAR.len())
        .any(|bytes| bytes.eq_ignore_ascii_case(CALENDAR));
    let protected = !in_clear && parse::security_headers(&raw).protected;
    if !in_clear && !protected {
        return Ok(());
    }
    let entity = if protected {
        match keys::open(ctx.shared, ctx.account, &raw, Some(&entry.envelope.from)) {
            Ok(Some(opened)) => match opened.entity {
                Some(entity) => entity,
                // No key at hand opens it.
                None => return Ok(()),
            },
            Ok(None) => raw,
            // The message is out already: that its own copy cannot be read
            // is no failure to send it.
            Err(error) => {
                log::warn!(
                    "account {}: cannot read a sent message for an invitation: {error}",
                    ctx.account
                );
                return Ok(());
            }
        }
    } else {
        raw
    };
    let Some(mut invitation) = parse::body(MessageId::new(0), &entity).invitation else {
        return Ok(());
    };
    // A forwarded event is not the account's. Replies from older versions
    // of the app were recorded when queued.
    let own = matches!(
        invitation.method,
        InvitationMethod::Request | InvitationMethod::Cancel
    ) && invitation
        .organizer
        .as_ref()
        .is_some_and(|organizer| invites::same_address(&organizer.address, &entry.envelope.from));
    if !own {
        return Ok(());
    }
    let now = ctx.shared.clock.now();
    let submitted = organizer::submitted(entry, &invitation, now);
    let mut storage = ctx.lock()?;
    if entry.meeting.is_some_and(|proof| proof.revision.is_some()) && submitted.is_none() {
        // Never portray a split, abandoned change as delivered to all.
        organizer::revision::abandon(&mut storage, entry)?;
        return Ok(());
    }
    let recovery = match &submitted {
        Some(proof) => organizer::revision::recovery(&storage, ctx.account, &invitation, proof)?,
        None => organizer::revision::Recovery::Record,
    };
    if matches!(recovery, organizer::revision::Recovery::Skip) {
        return Ok(());
    }
    let record = remember(
        &mut storage,
        ctx.account,
        None,
        &mut invitation,
        &Mailed::by(&entry.envelope.from),
        now,
    )?;
    if let (Some(record), Some(proof)) = (record, submitted) {
        if matches!(recovery, organizer::revision::Recovery::Repair) {
            mirror_invitation(
                &mut storage,
                ctx.account,
                None,
                &invitation,
                &[],
                &record,
                now,
            )?;
        }
        organizer::confirm(&mut storage, &record, proof)?;
    }
    Ok(())
}
