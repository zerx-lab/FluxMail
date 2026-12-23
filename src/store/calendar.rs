//! Calendars and their events: queries, commands, and reminders.

use fluxmail_proto::{
    Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId, CalendarOccurrence,
    Command, EventTime, KeywordHue, Query, Response,
};
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;

use super::{Message, Store};

impl Store {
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

    /// Announces a calendar reminder in the app and, when permitted, as a
    /// system notification.
    pub(super) fn calendar_reminder(
        self,
        event: CalendarEventId,
        occurrence: i64,
        minutes_before: u32,
        summary: String,
        location: Option<String>,
    ) {
        let subject: SharedString = summary.into();
        let body_key = if minutes_before == 0 {
            "notifications.calendar.started"
        } else {
            "notifications.calendar.soon"
        };
        self.notifications.push(
            "notifications.calendar",
            Some(subject.clone()),
            Message::Label(body_key),
        );
        let mut body = nsh_core::t!(body_key);
        if let Some(location) = location.filter(|location| !location.trim().is_empty()) {
            body.push_str(" · ");
            body.push_str(&location);
        }
        let title = nsh_core::t!("notifications.calendar");
        let id = format!("calendar:{}:{}", event.get(), occurrence);
        spawn(async move {
            let permission = notification_permission().await;
            if permission == NotificationPermission::Granted {
                let _ = show_notification(Notification::new(id, title, body)).await;
            }
        });
    }
}
