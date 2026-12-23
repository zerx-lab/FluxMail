//! Calendar invitations in mail (iMIP, RFC 6047): reading a message's event
//! in the light of what the account remembers of it, answering an invitation,
//! and remembering the events the account invites to.

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, InvitationMethod, InvitationResponse, MessageBody,
    MessageId, OutboxKind, Participant, ParticipationStatus,
};

use super::{Engine, choose_identity, configured, enqueue, invalid, sender, validate_address};
use crate::compose::{self, Calendar, Outgoing, Reply};
use crate::engine::keys;
use crate::invites::{self, Event};
use crate::shared::Ctx;
use crate::{Error, NewOutbox, OutboxEntry, OutboxPhase, parse};

impl Engine {
    /// Reads the invitation of `body` against the account's record of the
    /// event and updates the record: a later message, an answer or a
    /// cancellation changes what an earlier one means (see
    /// [`invites::track`]). The invitation gets its [`state`] and the
    /// answers of the attendees.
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
        let instance = invites::instance_key(invitation.recurrence_id.as_ref());
        let mut storage = self.shared.lock()?;
        let held = storage.invitation(account, &invitation.uid, &instance)?;
        let (record, changed) = match invites::track(account, held.as_ref(), invitation) {
            Some(changed) => {
                if !storage.put_invitation(&changed)? {
                    return Ok(());
                }
                (changed, true)
            }
            None => match held {
                Some(held) => (held, false),
                None => return Ok(()),
            },
        };
        invites::overlay(&record, invitation);
        if changed {
            let now = self.shared.clock.now();
            super::super::calendar::mirror_invitation(
                &mut storage,
                account,
                Some(message),
                invitation,
                &record,
                now,
            )?;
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
                        attendee
                            .address
                            .trim()
                            .eq_ignore_ascii_case(identity.address.as_str())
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
        enqueue(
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
        )?;
        let mut storage = self.shared.lock()?;
        let instance = invites::instance_key(invitation.recurrence_id.as_ref());
        let held = storage.invitation(account, &invitation.uid, &instance)?;
        let record = invites::answered(account, held, &invitation, &me.address, response, now);
        storage.put_invitation(&record)?;
        invites::overlay(&record, &mut invitation);
        super::super::calendar::mirror_invitation(
            &mut storage,
            account,
            Some(message),
            &invitation,
            &record,
            now,
        )?;
        Ok(())
    }
}

/// Remembers the event of an invitation or cancellation a server has taken,
/// so that the answers that come back reach its attendees. Not before that:
/// one taken back inside its undo window told nobody anything.
pub(super) fn remember_sent_invitation(ctx: &Ctx<'_>, entry: &OutboxEntry) -> Result<(), Error> {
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
    let Some(invitation) = parse::body(MessageId::new(0), &entity).invitation else {
        return Ok(());
    };
    // An answer was recorded when it was given, and an event of someone else
    // that is only passed on is not the account's.
    let own = matches!(
        invitation.method,
        InvitationMethod::Request | InvitationMethod::Cancel
    ) && invitation.organizer.as_ref().is_some_and(|organizer| {
        organizer
            .address
            .trim()
            .eq_ignore_ascii_case(&entry.envelope.from)
    });
    if !own {
        return Ok(());
    }
    let mut storage = ctx.lock()?;
    let instance = invites::instance_key(invitation.recurrence_id.as_ref());
    let held = storage.invitation(ctx.account, &invitation.uid, &instance)?;
    if let Some(record) = invites::track(ctx.account, held.as_ref(), &invitation) {
        storage.put_invitation(&record)?;
        let now = ctx.shared.clock.now();
        super::super::calendar::mirror_invitation(
            &mut storage,
            ctx.account,
            None,
            &invitation,
            &record,
            now,
        )?;
    }
    Ok(())
}
