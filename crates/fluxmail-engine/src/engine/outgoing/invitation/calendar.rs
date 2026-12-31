//! A calendar occurrence may come from a series message, an exception in
//! that message, or a separate invitation to one meeting. The calendar is
//! authoritative for the displayed slot and the mail for the organizer.

use fluxmail_proto::{
    AccountId, CalendarEvent, CalendarKind, CalendarOccurrence, CalendarReplyScope, EventStatus,
    EventTime, EventZone, Identity, Invitation, InvitationMethod, InvitationResponse, MessageId,
    Participant,
};
use jiff::{Timestamp, tz::TimeZone};

use super::{Engine, Error, Locked, invites};
use crate::recurrence;

pub(super) struct Target {
    event: CalendarEvent,
    occurrence: CalendarOccurrence,
    zone: TimeZone,
    scope: CalendarReplyScope,
}

fn account_of(storage: &Locked<'_>, event: &CalendarEvent) -> Result<AccountId, Error> {
    storage
        .calendars()?
        .into_iter()
        .find(|calendar| {
            calendar.id == event.calendar
                && calendar.enabled
                && calendar.kind == CalendarKind::Invitations
        })
        .and_then(|calendar| calendar.account)
        .ok_or(Error::CalendarChanged)
}

impl Engine {
    pub(in crate::engine) fn respond_to_calendar_invitation(
        &self,
        expected: CalendarOccurrence,
        zone: Option<&str>,
        scope: CalendarReplyScope,
        response: InvitationResponse,
    ) -> Result<(), Error> {
        let zone = zone
            .map_or(Ok(TimeZone::UTC), crate::engine::calendar::viewer_zone)
            .map_err(|_| Error::CalendarChanged)?;
        let (event, account) = {
            let storage = self.shared.lock()?;
            let event = storage
                .calendar_event(expected.event)?
                .ok_or(Error::CalendarChanged)?;
            let account = account_of(&storage, &event)?;
            (event, account)
        };
        if event.uid != expected.uid
            || event.calendar != expected.calendar
            || event.status == EventStatus::Cancelled
        {
            return Err(Error::CalendarChanged);
        }
        let occurrence = recurrence::expand(
            &event,
            expected.start,
            expected.start.saturating_add(1),
            &zone,
        )
        .into_iter()
        .find(|current| *current == expected)
        .ok_or(Error::CalendarChanged)?;
        let message = match scope {
            CalendarReplyScope::Occurrence => occurrence.message,
            CalendarReplyScope::Series { message } => event
                .message
                .filter(|id| event.recurrence.is_some() && occurrence.recurring && *id == message),
        }
        .ok_or(Error::CalendarChanged)?;
        let target = Target {
            event,
            occurrence,
            zone,
            scope,
        };
        self.answer_request(account, message, response, None, Some(target))
    }
}

impl Target {
    /// Keep the organizer of the invitation itself. For a detached instance
    /// that message has its own sequence. An exception sent together with
    /// the series can also have a sequence of its own.
    pub(super) fn select(&self, invitation: &mut Invitation) -> Result<(), Error> {
        let item = &self.occurrence;
        let organizer = item.organizer.as_ref().ok_or(Error::CalendarChanged)?;
        let same_organizer =
            |from: &Participant| invites::same_address(&from.address, &organizer.address);
        if invitation.method != InvitationMethod::Request
            || invitation.uid != item.uid
            || invitation.state.cancelled
            || invitation.state.superseded
            || invitation.state.refused
            || !invitation.organizer.as_ref().is_some_and(same_organizer)
        {
            return Err(Error::CalendarChanged);
        }
        // An unrecognized rule can leave one visible date. Omitting the
        // instance identifier would silently answer the entire series.
        if self.scope == CalendarReplyScope::Occurrence
            && (invitation.state.unexpanded_recurrence
                || self
                    .event
                    .recurrence
                    .as_deref()
                    .is_some_and(|rule| !recurrence::valid_file_rule(rule))
                || (!item.recurring
                    && (self.event.recurrence.is_some()
                        || invitation.recurrence.is_some()
                        || !invitation.exceptions.is_empty())))
        {
            return Err(Error::CalendarReplyUnsupported);
        }
        if self.scope != CalendarReplyScope::Occurrence || !item.recurring {
            if invitation.recurrence_id.is_some() {
                return Err(Error::CalendarChanged);
            }
            return Ok(());
        }

        let names_instance = |id: &EventTime| recurrence::instant(id, &self.zone) == item.instance;
        let change = self
            .event
            .overrides
            .iter()
            .find(|entry| names_instance(&entry.recurrence_id));
        if let Some(id) = &invitation.recurrence_id {
            if !names_instance(id) {
                return Err(Error::CalendarChanged);
            }
            // A detached update may just name a new time. Only a missing
            // attendee list inherits the series. The displayed occurrence
            // merges both lists and could select an uninvited default alias.
            if invitation.attendees.is_empty() {
                invitation.attendees.clone_from(&self.event.attendees);
            }
        } else {
            if self.event.recurrence.is_none() {
                return Err(Error::CalendarChanged);
            }
            if let Some(exception) = invitation
                .exceptions
                .iter()
                .find(|exception| exception.recurrence_id.as_ref().is_some_and(names_instance))
            {
                if exception.uid != item.uid
                    || invites::withdraws(exception)
                    || exception
                        .organizer
                        .as_ref()
                        .is_some_and(|from| !same_organizer(from))
                {
                    return Err(Error::CalendarChanged);
                }
                invitation.sequence = exception.sequence;
                invitation.stamp = exception.stamp;
                if !exception.attendees.is_empty() {
                    invitation.attendees.clone_from(&exception.attendees);
                }
            }
            invitation.recurrence_id = Some(match change {
                Some(change) => change.recurrence_id.clone(),
                None => self.at(
                    item.instance,
                    self.event.start.all_day,
                    &self.event.start.zone,
                )?,
            });
        }
        // An unwritable date is otherwise omitted by the iCalendar writer.
        if invitation
            .recurrence_id
            .as_ref()
            .and_then(invites::time_value)
            .is_none()
        {
            return Err(Error::CalendarReplyUnsupported);
        }
        let start = change.and_then(|change| change.start.as_ref());
        let end = change.and_then(|change| change.end.as_ref());
        invitation.start = Some(self.at(
            item.start,
            item.all_day,
            &start.unwrap_or(&self.event.start).zone,
        )?);
        invitation.end = Some(self.at(
            item.end,
            item.all_day,
            &end.or(start).unwrap_or(&self.event.end).zone,
        )?);
        invitation.summary = Some(item.summary.clone());
        Ok(())
    }

    /// The calendar shows instants. Floating invitations instead name the
    /// reader's wall clock, and dates stay at UTC midnight in every zone.
    fn at(&self, seconds: i64, all_day: bool, zone: &EventZone) -> Result<EventTime, Error> {
        let time = if !all_day && *zone == EventZone::Floating {
            Timestamp::from_second(seconds)
                .and_then(|stamp| {
                    stamp
                        .to_zoned_datetime(self.zone.clone())
                        .datetime()
                        .to_zoned_datetime(TimeZone::UTC)
                })
                .map_err(|_| Error::CalendarChanged)?
                .timestamp()
                .as_second()
        } else {
            seconds
        };
        Ok(EventTime {
            seconds: time,
            all_day,
            zone: zone.clone(),
        })
    }

    /// The source message, meeting or sending address may change while
    /// loading the invitation or signing the answer. Check under the same
    /// lock that inserts the reply into the outbox.
    pub(super) fn check(
        &self,
        storage: &Locked<'_>,
        account: AccountId,
        message: MessageId,
        identity: &Identity,
        invitation: &Invitation,
    ) -> Result<(), Error> {
        let key = invites::instance_key(invitation.recurrence_id.as_ref());
        if account_of(storage, &self.event)? != account
            || storage.calendar_event(self.event.id)?.as_ref() != Some(&self.event)
            || storage
                .message_location(message)?
                .is_none_or(|mail| mail.account != account)
            || storage.identity(identity.id)?.as_ref() != Some(identity)
            || storage
                .invitation(account, &self.event.uid, &key)?
                .is_some_and(|record| record.cancelled || invites::outdated(&record, invitation))
        {
            return Err(Error::CalendarChanged);
        }
        Ok(())
    }
}
