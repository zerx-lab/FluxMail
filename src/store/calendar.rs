//! Calendars and their events: queries, commands, and reminders.

use std::{
    collections::{HashMap, VecDeque},
    rc::Rc,
};

use fluxmail_proto::{
    AccountId, Bytes, Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId,
    CalendarImport, CalendarOccurrence, CalendarReplyScope, Command, ComposeId, EventTime,
    FailureKind, InvitationReply, InvitationResponse, KeywordHue, MessageId, OutboxId, OutboxItem,
    OutboxKind, OutboxState, Query, Response,
};
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;

use super::{Message, Store};
use crate::recipient::mailbox_key;

/// An invitation can be read before its account is known. Compare only the
/// eventual owner's generation, including on a switch away and back.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct CalendarScope(Rc<HashMap<AccountId, u64>>);

impl CalendarScope {
    pub(crate) fn unchanged(&self, next: &Self, account: Option<AccountId>) -> bool {
        account.is_none_or(|id| self.0.get(&id) == next.0.get(&id))
    }

    pub(crate) fn current(&self, store: Store, account: Option<AccountId>) -> bool {
        account.is_none_or(|id| {
            self.0.get(&id).copied().unwrap_or_default() == store.sender_epoch(id)
                && store
                    .accounts
                    .with(|accounts| accounts.iter().any(|a| a.id == id))
        })
    }
}

pub(super) struct Alert {
    pub(super) calendar: CalendarId,
    pub(super) token: Option<String>,
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) all_day: bool,
    pub(super) summary: String,
    pub(super) location: Option<String>,
}

/// A recent draft is a reason to review existing work, not evidence of a
/// delivery. Keep just enough to find the same writer during this session.
#[derive(PartialEq)]
struct CheckInTarget {
    account: AccountId,
    uid: String,
    instance: i64,
    organizer: String,
    guest: String,
}

impl CheckInTarget {
    fn new(account: AccountId, event: &CalendarOccurrence, guest: &str) -> Option<Self> {
        Some(Self {
            account,
            uid: event.uid.clone(),
            instance: event.instance,
            organizer: mailbox_key(&event.organizer.as_ref()?.address)?,
            guest: mailbox_key(guest)?,
        })
    }
}

#[derive(Default)]
pub(super) struct CheckInDrafts(VecDeque<(CheckInTarget, i64, ComposeId)>);

impl CheckInDrafts {
    const LIMIT: usize = 64;
    const LIFETIME: i64 = 15 * 60;

    pub(super) fn remove_account(&mut self, account: AccountId) {
        self.0.retain(|(target, _, _)| target.account != account);
    }

    fn expire(&mut self, now: i64) {
        self.0
            .retain(|(_, at, _)| (0..Self::LIFETIME).contains(&now.saturating_sub(*at)));
    }

    fn latest(&mut self, key: &CheckInTarget, now: i64) -> Option<ComposeId> {
        self.expire(now);
        self.0
            .iter()
            .find(|(target, _, _)| target == key)
            .map(|(_, _, id)| *id)
    }

    fn record(&mut self, key: CheckInTarget, now: i64, compose: ComposeId) {
        self.expire(now);
        self.0.retain(|(target, _, _)| *target != key);
        self.0.push_front((key, now, compose));
        self.0.truncate(Self::LIMIT);
    }
}

/// As in the engine, prefer an invitation to the default identity. Other
/// aliases and the account itself may answer for the same person.
pub(crate) fn calendar_addresses(
    accounts: Vec<fluxmail_proto::Account>,
    mut identities: Vec<fluxmail_proto::Identity>,
) -> Vec<(AccountId, String)> {
    identities.sort_by_key(|identity| !identity.is_default);
    identities
        .into_iter()
        .map(|identity| (identity.account, identity.address))
        .chain(
            accounts
                .into_iter()
                .map(|account| (account.id, account.address)),
        )
        .filter_map(|(id, address)| Some((id, mailbox_key(address.as_str())?)))
        .collect()
}

/// Personal responses only count for the account that owns this calendar.
pub(crate) fn calendar_answer(
    event: &CalendarOccurrence,
    calendars: &[Calendar],
    addresses: &[(AccountId, String)],
) -> Option<fluxmail_proto::ParticipationStatus> {
    if event.attendees.is_empty() || event.organizer.is_none() {
        return None;
    }
    let owner = calendars
        .iter()
        .find(|calendar| calendar.id == event.calendar)?
        .account?;
    addresses
        .iter()
        .filter(|(id, _)| *id == owner)
        .find_map(|(_, address)| {
            event
                .attendees
                .iter()
                .find(|guest| {
                    let raw = guest.address.trim();
                    raw.eq_ignore_ascii_case(address)
                        || (!raw.is_ascii()
                            && mailbox_key(raw).as_deref() == Some(address.as_str()))
                })
                .map(|guest| guest.status)
        })
}

/// What is still in the outbox, independently of any answer already sent.
#[derive(Clone, PartialEq)]
pub(crate) struct PendingReply {
    pub id: OutboxId,
    pub reply: InvitationReply,
    pub subject: String,
    pub state: OutboxState,
    pub cancelable: bool,
}

impl PendingReply {
    /// The current attempt is running or could already have reached the
    /// organizer. Don't offer a replacement that could arrive twice.
    pub(crate) fn can_replace(&self) -> bool {
        match &self.state {
            OutboxState::Queued => true,
            OutboxState::Failed(error) => error.kind != FailureKind::Unconfirmed,
            OutboxState::Working | OutboxState::Returned => false,
        }
    }
}

/// Rebuild once per outbox change rather than scanning every queued message
/// for each drawing of each occurrence in the calendar.
#[derive(Clone, PartialEq)]
pub(super) struct ReplyIndex(HashMap<(AccountId, MessageId), Vec<PendingReply>>);

impl ReplyIndex {
    pub(super) fn of(items: &[OutboxItem]) -> Self {
        let mut index = Self(HashMap::new());
        for item in items {
            let Some(reply) = &item.invitation_reply else {
                continue;
            };
            if item.kind != OutboxKind::Send || item.accepted || item.state == OutboxState::Returned
            {
                continue;
            }
            index
                .0
                .entry((item.account, reply.message))
                .or_default()
                .push(PendingReply {
                    id: item.id,
                    reply: reply.clone(),
                    subject: item.subject.clone(),
                    state: item.state.clone(),
                    cancelable: Store::can_cancel_outgoing(item),
                });
        }
        index
    }
}

/// The text of a reminder that comes `since_start` seconds after its event
/// starts, negative before that.
fn reminder_text(since_start: i64, all_day: bool) -> &'static str {
    match since_start {
        ..0 => "notifications.calendar.soon",
        0..86_400 if all_day => "notifications.calendar.today",
        0..60 => "notifications.calendar.started",
        _ => "notifications.calendar.under_way",
    }
}

impl Message {
    /// A conflict here means the invitation or its outgoing answer changed,
    /// not that an email address was added twice.
    pub(crate) fn for_invitation_reply(self) -> Self {
        match self {
            Self::Conflict => Self::Label("calendar.delivery.changed"),
            Self::NotFound => Self::Label("calendar.reply.changed"),
            other => other,
        }
    }
}

impl Store {
    pub(crate) fn calendar_scope(self) -> CalendarScope {
        CalendarScope(Rc::new(self.sender_epochs.get()))
    }

    pub(super) fn retire_invitation_calendar(self, account: AccountId) {
        self.check_in_drafts
            .with(|drafts| drafts.remove_account(account));
        self.notifications.clear_calendar_account(account);
        self.calendar_revision
            .update(|rev| *rev = rev.wrapping_add(1));
    }

    pub(crate) fn recent_check_in(
        self,
        account: AccountId,
        event: &CalendarOccurrence,
        guest: &str,
        now: i64,
    ) -> Option<ComposeId> {
        let key = CheckInTarget::new(account, event, guest)?;
        self.check_in_drafts.with(|drafts| drafts.latest(&key, now))
    }

    pub(crate) fn remember_check_in(
        self,
        account: AccountId,
        event: &CalendarOccurrence,
        guest: &str,
        now: i64,
        compose: ComposeId,
    ) {
        if let Some(key) = CheckInTarget::new(account, event, guest) {
            self.check_in_drafts
                .with(|drafts| drafts.record(key, now, compose));
        }
    }

    pub(crate) fn with_invitation_replies<T>(
        self,
        account: AccountId,
        message: MessageId,
        read: impl FnOnce(&[PendingReply]) -> T,
    ) -> T {
        self.invitation_replies
            .with(|index| read(index.0.get(&(account, message)).map_or(&[], Vec::as_slice)))
    }

    /// None when queued. If the calendar cannot safely identify a single
    /// meeting, offer the original invitation instead of broadening scope.
    pub(crate) async fn respond_to_calendar_invitation(
        self,
        occurrence: CalendarOccurrence,
        zone: Option<String>,
        scope: CalendarReplyScope,
        response: InvitationResponse,
    ) -> Result<Option<MessageId>, Message> {
        let original = occurrence.message;
        match self
            .send_raw(Command::RespondToCalendarInvitation {
                occurrence: Box::new(occurrence),
                zone,
                scope,
                response,
            })
            .await
        {
            Ok(()) => Ok(None),
            Err(error) => match error.kind {
                FailureKind::Unsupported if scope == CalendarReplyScope::Occurrence => original
                    .map(Some)
                    .ok_or(Message::Label("calendar.reply.changed")),
                _ => Err(super::describe(&error).for_invitation_reply()),
            },
        }
    }

    pub(crate) async fn calendar_reminder_target(
        self,
        token: String,
    ) -> Result<Option<CalendarOccurrence>, Message> {
        match self.request(Query::CalendarReminder { token }).await? {
            Response::CalendarReminder(item) => Ok(item.map(|item| *item)),
            _ => Err(Message::Internal("expected a calendar reminder".to_owned())),
        }
    }

    pub(crate) fn defer_calendar_reminder(self, token: String, minutes: u32) {
        self.notifications.dismiss_calendar(&token);
        self.run_operation(async move {
            match self
                .send(Command::SnoozeCalendarReminder { token, minutes })
                .await
            {
                Ok(()) => self
                    .notifications
                    .done(nsh_core::t!("calendar.alert.scheduled", count = minutes)),
                Err(error) => self.report(
                    "calendar.alert.failed",
                    match error {
                        Message::Conflict | Message::NotFound => {
                            Message::Label("calendar.alert.expired")
                        }
                        Message::Invalid(_) => Message::Label("calendar.alert.too_late"),
                        other => other,
                    },
                ),
            }
        });
    }

    /// Incremented whenever a calendar or its events change (tracked).
    pub(crate) fn calendar_revision(self) -> u64 {
        self.calendar_revision.get()
    }

    pub(crate) async fn calendars(self) -> Result<Vec<Calendar>, Message> {
        match self.request(Query::Calendars).await? {
            Response::Calendars(calendars) => Ok(calendars),
            _ => Err(Message::Internal("expected calendars".to_owned())),
        }
    }

    pub(crate) async fn calendar_repeat_preview(
        self,
        pattern: fluxmail_proto::CalendarPattern,
        from: i64,
        zone: String,
    ) -> Result<Vec<fluxmail_proto::CalendarPreviewTime>, Message> {
        match self
            .request(Query::CalendarRepeatPreview {
                pattern: Box::new(pattern),
                from,
                zone,
            })
            .await?
        {
            Response::CalendarRepeatPreview(times) => Ok(times),
            _ => Err(Message::Internal(
                "expected calendar repeat preview".to_owned(),
            )),
        }
    }

    pub(crate) async fn calendar_holds(self) -> Result<Vec<fluxmail_proto::CalendarHold>, Message> {
        match self.request(Query::CalendarHolds).await? {
            Response::CalendarHolds(holds) => Ok(holds),
            _ => Err(Message::Internal(
                "expected calendar reservations".to_owned(),
            )),
        }
    }

    pub(crate) async fn hold_calendar_times(
        self,
        hold: fluxmail_proto::CalendarHold,
        zone: String,
    ) -> Result<(), Message> {
        self.send(Command::HoldCalendarTimes {
            hold: Box::new(hold),
            zone,
        })
        .await
    }

    pub(crate) async fn decide_calendar_hold(
        self,
        expected: fluxmail_proto::CalendarHold,
        choice: Option<(i64, String)>,
    ) -> Result<(), Message> {
        let expected = Box::new(expected);
        let command = match choice {
            Some((start, zone)) => Command::ChooseCalendarTime {
                expected,
                start,
                zone,
            },
            None => Command::ReleaseCalendarTimes { expected },
        };
        self.send(command).await
    }

    pub(crate) async fn calendar_events(
        self,
        from: i64,
        to: i64,
        zone: Option<String>,
    ) -> Result<Vec<CalendarOccurrence>, Message> {
        match self
            .request(Query::CalendarEvents { from, to, zone })
            .await?
        {
            Response::CalendarEvents(events) => Ok(events),
            _ => Err(Message::Internal("expected calendar events".to_owned())),
        }
    }

    pub(crate) async fn calendar_event(
        self,
        id: CalendarEventId,
    ) -> Result<Option<CalendarEvent>, Message> {
        match self.request(Query::CalendarEvent { id }).await? {
            Response::CalendarEvent(event) => Ok(event.map(|event| *event)),
            _ => Err(Message::Internal("expected a calendar event".to_owned())),
        }
    }

    pub(crate) async fn calendar_meeting_review(
        self,
        account: AccountId,
        event: CalendarEventId,
        instance: i64,
    ) -> Result<Option<fluxmail_proto::CalendarMeetingReview>, Message> {
        match self
            .request(Query::CalendarMeetingReview {
                account,
                event,
                instance,
            })
            .await?
        {
            Response::CalendarMeetingReview(review) => Ok(review),
            _ => Err(Message::Internal(
                "expected an organizer meeting review".to_owned(),
            )),
        }
    }

    pub(crate) async fn revise_calendar_meeting(
        self,
        expected: fluxmail_proto::CalendarMeetingReview,
        change: fluxmail_proto::CalendarMeetingChange,
    ) -> Result<(), Message> {
        self.send(Command::ReviseCalendarMeeting {
            expected: Box::new(expected),
            change,
        })
        .await
    }

    /// Ordinary email remains available when a backend has no proof.
    /// An unsupported query or failed lookup never grants organizer actions.
    pub(crate) async fn calendar_organizer(
        self,
        account: AccountId,
        event: &CalendarOccurrence,
    ) -> Option<fluxmail_proto::IdentityId> {
        match self
            .request(Query::CalendarOrganizer {
                account,
                event: event.event,
                instance: event.instance,
            })
            .await
        {
            Ok(Response::CalendarOrganizer(identity)) => identity,
            _ => None,
        }
    }

    pub(crate) async fn save_calendar_event(
        self,
        draft: CalendarEventDraft,
    ) -> Result<(), Message> {
        self.send(Command::SaveCalendarEvent { draft }).await
    }

    pub(crate) async fn delete_calendar_event(
        self,
        id: CalendarEventId,
        recurrence_id: Option<EventTime>,
    ) -> Result<(), Message> {
        self.send(Command::DeleteCalendarEvent { id, recurrence_id })
            .await
    }

    pub(crate) async fn undo_calendar_deletion(
        self,
        calendar: CalendarId,
        id: CalendarEventId,
        uid: String,
    ) -> Result<(), Message> {
        self.send(Command::UndoCalendarDeletion { calendar, id, uid })
            .await
    }

    pub(crate) async fn save_calendar(
        self,
        id: Option<CalendarId>,
        name: String,
        color: KeywordHue,
        enabled: bool,
    ) -> Result<(), Message> {
        self.send(Command::SaveCalendar {
            id,
            name,
            color,
            enabled,
        })
        .await
    }

    pub(crate) async fn delete_calendar(self, id: CalendarId) -> Result<(), Message> {
        self.send(Command::DeleteCalendar { id }).await
    }

    pub(crate) async fn calendar_schedule_names(
        self,
        calendar: CalendarId,
    ) -> Result<Vec<String>, Message> {
        match self
            .request(Query::CalendarScheduleNames { calendar })
            .await?
        {
            Response::CalendarScheduleNames(names) => Ok(names),
            _ => Err(Message::Internal("expected schedule names".to_owned())),
        }
    }

    pub(crate) async fn calendar_schedule(
        self,
        calendar: CalendarId,
        source: fluxmail_proto::ScheduleSource,
        data: Bytes,
    ) -> Result<fluxmail_proto::CalendarSchedule, Message> {
        match self
            .request(Query::CalendarSchedule {
                calendar,
                source,
                data,
            })
            .await?
        {
            Response::CalendarSchedule(plan) => Ok(plan),
            _ => Err(Message::Internal("expected schedule preview".to_owned())),
        }
    }

    pub(crate) async fn apply_calendar_schedule(
        self,
        calendar: CalendarId,
        source: fluxmail_proto::ScheduleSource,
        data: Bytes,
        revision: String,
        selected: Vec<String>,
    ) -> Result<(), Message> {
        self.send(Command::ApplyCalendarSchedule {
            calendar,
            source,
            data,
            revision,
            selected,
        })
        .await
    }

    pub(crate) async fn calendar_import_preview(
        self,
        calendar: CalendarId,
        data: Bytes,
    ) -> Result<CalendarImport, Message> {
        match self
            .request(Query::CalendarImportPreview { calendar, data })
            .await?
        {
            Response::CalendarImportPreview(report) => Ok(report),
            _ => Err(Message::Internal(
                "expected calendar import preview".to_owned(),
            )),
        }
    }

    pub(crate) async fn import_calendar(
        self,
        calendar: CalendarId,
        data: Bytes,
        expected: CalendarImport,
    ) -> Result<(), Message> {
        self.send(Command::ImportCalendar {
            calendar,
            data,
            expected,
        })
        .await
    }

    pub(crate) async fn calendar_export(
        self,
        calendar: CalendarId,
        event: Option<CalendarEventId>,
    ) -> Result<Bytes, Message> {
        match self
            .request(Query::CalendarExport { calendar, event })
            .await?
        {
            Response::CalendarExport(data) => Ok(data),
            _ => Err(Message::Internal("expected iCalendar data".to_owned())),
        }
    }

    /// An independent copy of exactly one reviewed meeting. Do not attach
    /// a full export, which also contains private notes and the roster.
    pub(crate) async fn calendar_share(
        self,
        occurrence: CalendarOccurrence,
        zone: Option<String>,
        include_location: bool,
    ) -> Result<Bytes, Message> {
        match self
            .request(Query::CalendarShare {
                occurrence: Box::new(occurrence),
                zone,
                include_location,
            })
            .await
        {
            Ok(Response::CalendarShare(data)) => Ok(data),
            Ok(_) => Err(Message::Internal(
                "expected a shared iCalendar event".to_owned(),
            )),
            Err(Message::Conflict | Message::NotFound) => {
                Err(Message::Label("calendar.team.changed"))
            }
            Err(Message::Invalid(_)) => Err(Message::Label("calendar.team.share.invalid")),
            Err(issue) => Err(issue),
        }
    }

    /// Announces a calendar reminder in the app and, when permitted, as a
    /// system notification. `start` is when the occurrence starts here; a
    /// reminder missed while the app was closed comes after it.
    /// A reminder names a calendar, not its mailbox. Resolve a burst together
    /// even when the calendar page has never been opened.
    pub(super) fn calendar_reminder(self, alert: Alert) {
        let scope = untracked(|| self.calendar_scope());
        let first = self.pending_calendar_alerts.with(|pending| {
            pending.push((scope, alert));
            pending.len() == 1
        });
        if !first {
            return;
        }
        self.run_operation(async move {
            let alerts = self.pending_calendar_alerts.replace(Vec::new());
            let calendars = match self.calendars().await {
                Ok(rows) => rows,
                Err(error) => return self.report("calendar.load_failed", error),
            };
            for (scope, alert) in alerts {
                if let Some(calendar) = calendars
                    .iter()
                    .find(|c| c.id == alert.calendar && c.enabled)
                    && scope.current(self, calendar.account)
                {
                    self.show_calendar_alert(alert, scope, calendar.account);
                }
            }
        });
    }

    fn show_calendar_alert(self, alert: Alert, scope: CalendarScope, account: Option<AccountId>) {
        let Alert {
            token,
            start,
            end,
            all_day,
            summary,
            location,
            ..
        } = alert;
        let subject: SharedString = summary.into();
        let since_start = crate::ui::now_seconds().map_or(0, |now| now.saturating_sub(start));
        let body_key = reminder_text(since_start, all_day);
        let id = format!("calendar:{}", token.as_deref().unwrap_or_default());
        let tracked = token.as_ref().is_some_and(|token| !token.is_empty());
        let notice = self
            .notifications
            .calendar(account, token, end, subject, body_key);
        let mut body = nsh_core::t!(body_key);
        if let Some(location) = location.filter(|location| !location.trim().is_empty()) {
            body.push_str(" · ");
            body.push_str(&location);
        }
        let title = nsh_core::t!("notifications.calendar");
        spawn(async move {
            let permission = notification_permission().await;
            let current =
                || scope.current(self, account) && self.notifications.calendar_waiting(notice);
            if permission != NotificationPermission::Granted || !current() {
                return;
            }
            let shown = show_notification(Notification::new(id.clone(), title, body)).await;
            if shown && tracked && !current() {
                // Some platforms finish showing it after our first withdrawal.
                close_notification(id);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::Failure;

    use super::*;

    #[test]
    fn recent_check_ins_expire_and_do_not_follow_other_guests_dates_or_accounts() {
        let target = |account, instance, address: &str| CheckInTarget {
            account: AccountId::new(account),
            uid: "weekly".to_owned(),
            instance,
            organizer: "ada@example.org".to_owned(),
            guest: mailbox_key(address).unwrap(),
        };
        let first = || target(1, 90, "Lee@bücher.de");
        let mut history = CheckInDrafts::default();
        history.record(first(), 60, ComposeId(1));
        assert_eq!(
            history.latest(&target(1, 90, "lee@xn--bcher-kva.de"), 61),
            Some(ComposeId(1))
        );
        assert_eq!(history.latest(&target(2, 90, "Lee@bücher.de"), 61), None);
        assert_eq!(history.latest(&target(1, 99, "Lee@bücher.de"), 61), None);
        assert_eq!(history.latest(&target(1, 90, "Guest@bücher.de"), 61), None);
        history.record(first(), 90, ComposeId(2));
        assert_eq!(history.latest(&first(), 989), Some(ComposeId(2)));
        assert_eq!(history.latest(&first(), 990), None);
        history.record(first(), 1000, ComposeId(3));
        history.remove_account(AccountId::new(1));
        assert_eq!(history.latest(&first(), 1001), None);
    }

    #[test]
    fn queued_replies_stay_with_their_account_and_stop_at_acceptance() {
        let first = AccountId::new(1);
        let other = AccountId::new(2);
        let message = MessageId::new(7);
        let entry = |id, account, state, accepted| OutboxItem {
            id: OutboxId::new(id),
            compose: ComposeId(0),
            account,
            kind: OutboxKind::Send,
            subject: String::new(),
            to: Vec::new(),
            queued_at: 0,
            state,
            undo: None,
            scheduled: None,
            accepted,
            partial: false,
            undelivered: Vec::new(),
            meeting_notice: None,
            invitation_reply: Some(InvitationReply {
                message,
                uid: "same@example.org".to_owned(),
                recurrence_id: None,
                sequence: 1,
                response: InvitationResponse::Accepted,
            }),
        };
        let failed = || OutboxState::Failed(Failure::new(FailureKind::Unavailable, "offline"));
        let items = [
            entry(1, first, failed(), false),
            entry(2, other, OutboxState::Working, false),
            entry(3, first, failed(), true),
            entry(4, other, OutboxState::Returned, false),
        ];
        let index = ReplyIndex::of(&items);
        let waiting = index.0.get(&(first, message)).map(Vec::as_slice);
        assert!(matches!(waiting, Some([item]) if item.cancelable));
        let working = index.0.get(&(other, message)).map(Vec::as_slice);
        assert!(matches!(working, Some([item]) if !item.cancelable));
        assert!(!Store::can_cancel_outgoing(&entry(
            5,
            other,
            failed(),
            true
        )));
    }

    #[test]
    fn a_reminder_says_whether_its_event_is_ahead_or_under_way() {
        for (since_start, all_day, text) in [
            (-600, false, "notifications.calendar.soon"),
            (-600, true, "notifications.calendar.soon"),
            (0, false, "notifications.calendar.started"),
            (1_200, false, "notifications.calendar.under_way"),
            (0, true, "notifications.calendar.today"),
            (9 * 3_600, true, "notifications.calendar.today"),
            (30 * 3_600, true, "notifications.calendar.under_way"),
        ] {
            assert_eq!(reminder_text(since_start, all_day), text, "{since_start}");
        }
    }
}
