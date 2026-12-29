//! Calendars and their events: queries, commands, and reminders.

use fluxmail_proto::{
    Bytes, Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId,
    CalendarImport, CalendarOccurrence, Command, EventTime, KeywordHue, Query, Response,
};
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;

use super::{Message, Store};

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

    /// Announces a calendar reminder in the app and, when permitted, as a
    /// system notification. `start` is when the occurrence starts here; a
    /// reminder missed while the app was closed comes after it.
    pub(super) fn calendar_reminder(
        self,
        event: CalendarEventId,
        occurrence: i64,
        start: i64,
        all_day: bool,
        summary: String,
        location: Option<String>,
    ) {
        let subject: SharedString = summary.into();
        let since_start = crate::ui::now_seconds().map_or(0, |now| now.saturating_sub(start));
        let body_key = reminder_text(since_start, all_day);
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

#[cfg(test)]
mod tests {
    use super::reminder_text;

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
