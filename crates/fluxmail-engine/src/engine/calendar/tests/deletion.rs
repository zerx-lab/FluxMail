use super::*;
use crate::{NewMessage, Storage};
use fluxmail_proto::{CalendarImport, MailboxRole};

fn imported(engine: &Engine, calendar: CalendarId, title: &str) -> CalendarEvent {
    let data = format!(
        "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:weekly@example.org\nSUMMARY:{title}\n\
         DTSTART:20260301T090000Z\nRRULE:FREQ=WEEKLY;COUNT=3\nSTATUS:TENTATIVE\n\
         ORGANIZER:mailto:planner@example.org\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:weekly@example.org\nRECURRENCE-ID:20260308T090000Z\n\
         SUMMARY:Moved\nDTSTART:20260308T110000Z\nEND:VEVENT\nEND:VCALENDAR\n"
    );
    let add = CalendarImport {
        add: 1,
        ..CalendarImport::default()
    };
    engine
        .calendar_import(calendar, data.as_bytes(), Some(add))
        .unwrap();
    find(engine, calendar)
}

fn find(engine: &Engine, calendar: CalendarId) -> CalendarEvent {
    engine
        .shared
        .lock()
        .unwrap()
        .calendar_event_by_uid(calendar, "weekly@example.org")
        .unwrap()
        .unwrap()
}

fn delete(engine: &Engine, event: &CalendarEvent) -> Command {
    engine
        .execute(Command::DeleteCalendarEvent {
            id: event.id,
            recurrence_id: None,
        })
        .unwrap();
    Command::UndoCalendarDeletion {
        calendar: event.calendar,
        id: event.id,
        uid: event.uid.clone(),
    }
}

#[test]
fn undo_restores_the_imported_series_once_with_its_uid_and_organizer() {
    let (fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let mut event = imported(&engine, calendar, "Weekly");
    assert!(event.organizer.is_some());
    assert_eq!(event.status, EventStatus::Tentative);
    let data = engine.calendar_export(calendar, None).unwrap();
    let undo = delete(&engine, &event);
    fx.clock.set(fx.clock.now() + 3);
    let events = engine.subscribe();
    engine.execute(undo.clone()).unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, Event::CalendarEventsChanged))
    );
    let restored = find(&engine, calendar);
    event.id = restored.id;
    assert_eq!(restored, event);
    let preview = engine.calendar_import(calendar, &data.0, None).unwrap();
    assert_eq!((preview.add, preview.duplicates), (0, 1));
    assert!(matches!(engine.execute(undo), Err(Error::CalendarChanged)));
}

#[test]
fn undo_keeps_announced_reminders_without_muting_another_meeting_or_later_alarms() {
    let (mut fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let now = fx.clock.now();
    let mut meeting = imported(&engine, calendar, "Weekly");
    meeting.start = at(now + 600);
    meeting.end = at(now + 2400);
    meeting.recurrence = None;
    meeting.overrides.clear();
    meeting.reminders = vec![
        EventReminder { minutes_before: 10 },
        EventReminder { minutes_before: 5 },
    ];
    fx.storage.update_calendar_event(&meeting).unwrap();
    let events = engine.subscribe();
    let reminders = || {
        let mut storage = engine.shared.lock().unwrap();
        check_reminders(&engine.shared, &mut storage).unwrap();
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|notice| match notice {
                Event::CalendarReminder {
                    event,
                    minutes_before,
                    ..
                } => Some((event, minutes_before)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reminders(), [(meeting.id, 10)]);
    let undo = delete(&engine, &meeting);
    assert!(engine.shared.calendar_reminders.lock().unwrap().is_empty());
    let other = fx
        .storage
        .insert_calendar_event(&CalendarEvent {
            uid: "other@example.org".to_owned(),
            reminders: vec![EventReminder { minutes_before: 10 }],
            ..meeting.clone()
        })
        .unwrap();
    assert_eq!(reminders(), [(other.id, 10)]);

    engine.execute(undo).unwrap();
    let restored = find(&engine, calendar);
    assert!(reminders().is_empty());
    // A restarted process relies entirely on the stored history.
    engine.shared.calendar_reminders.lock().unwrap().clear();
    assert!(reminders().is_empty());
    fx.clock.set(now + 300);
    assert_eq!(reminders(), [(restored.id, 5)]);
}

#[test]
fn undo_never_replaces_a_newer_copy_or_resurrects_a_removed_calendar() {
    let (mut fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let undo = delete(&engine, &imported(&engine, calendar, "Original"));
    let replacement = imported(&engine, calendar, "Newer");
    assert!(matches!(engine.execute(undo), Err(Error::CalendarChanged)));
    assert_eq!(find(&engine, calendar), replacement);

    let second = fx
        .storage
        .insert_calendar(
            "Temporary",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            true,
        )
        .unwrap();
    let undo = delete(&engine, &imported(&engine, second.id, "A separate copy"));
    engine.delete_calendar(second.id).unwrap();
    assert!(engine.shared.lock().unwrap().calendar_undo().is_none());
    assert!(matches!(engine.execute(undo), Err(Error::CalendarChanged)));
    assert_eq!(find(&engine, calendar), replacement);
}

#[test]
fn undo_expires_with_the_offer_even_when_the_timer_wakes_late() {
    let (fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let undo = delete(&engine, &imported(&engine, calendar, "Weekly"));
    let deadline = fx.clock.now() + i64::from(CALENDAR_UNDO_SECONDS);
    {
        let mut storage = engine.shared.lock().unwrap();
        assert_eq!(
            check_reminders(&engine.shared, &mut storage).unwrap(),
            Some(deadline)
        );
    }
    fx.clock.set(deadline);
    assert!(matches!(engine.execute(undo), Err(Error::CalendarChanged)));
    assert!(engine.shared.lock().unwrap().calendar_undo().is_none());

    let undo = delete(&engine, &imported(&engine, calendar, "Updated"));
    fx.clock.set(deadline + i64::from(CALENDAR_UNDO_SECONDS));
    {
        let mut storage = engine.shared.lock().unwrap();
        assert_eq!(check_reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(storage.calendar_undo().is_none());
    }
    assert!(matches!(engine.execute(undo), Err(Error::CalendarChanged)));
}

#[test]
fn removing_an_account_forgets_its_invitation_reminders_only() {
    let (mut fx, engine) = engine();
    let account = fx.account("ada@example.org");
    let calendar = local_calendar(&engine);
    let invitations = engine
        .calendars()
        .unwrap()
        .into_iter()
        .find(|c| c.account == Some(account.id))
        .unwrap();
    let now = fx.clock.now();
    let mut local = imported(&engine, calendar, "Personal");
    local.start = at(now + 600);
    local.end = at(now + 2400);
    local.recurrence = None;
    local.overrides.clear();
    local.reminders = vec![EventReminder { minutes_before: 10 }];
    fx.storage.update_calendar_event(&local).unwrap();
    let invited = fx
        .storage
        .insert_calendar_event(&CalendarEvent {
            calendar: invitations.id,
            ..local.clone()
        })
        .unwrap();
    let events = engine.subscribe();
    let check = || {
        let mut storage = engine.shared.lock().unwrap();
        check_reminders(&engine.shared, &mut storage).unwrap();
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, Event::CalendarReminder { .. }))
            .count()
    };
    assert_eq!(check(), 2);
    assert!(
        fx.storage
            .calendar_reminder_fired(invited.id, now + 600, 10)
            .unwrap()
    );
    engine
        .execute(Command::RemoveAccount { id: account.id })
        .unwrap();
    assert!(
        !fx.storage
            .calendar_reminder_fired(invited.id, now + 600, 10)
            .unwrap()
    );
    assert!(
        fx.storage
            .calendar_reminder_fired(local.id, now + 600, 10)
            .unwrap()
    );
    assert_eq!(check(), 0);
    assert!(
        !engine.shared.calendar_reminders.lock().unwrap().contains(&(
            invited.id.get(),
            now + 600,
            10
        ))
    );
}

#[test]
fn undo_keeps_live_mail_and_detaches_deleted_mail_and_removed_accounts() {
    let (mut fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let account = fx.account("ada@example.org");
    let folder = fx
        .storage
        .create_local_mailbox(account.id, vec!["Inbox".to_owned()], MailboxRole::Inbox)
        .unwrap();
    let mail = fx
        .storage
        .insert_messages(
            folder.mailbox.id,
            vec![
                NewMessage {
                    uid: 1,
                    ..NewMessage::default()
                },
                NewMessage {
                    uid: 2,
                    ..NewMessage::default()
                },
            ],
        )
        .unwrap();
    let first = mail.added.first().unwrap().id;
    let second = mail.added.last().unwrap().id;
    let mut event = imported(&engine, calendar, "Weekly");
    event.message = Some(first);
    event.overrides.first_mut().unwrap().message = Some(second);
    fx.storage.update_calendar_event(&event).unwrap();
    let undo = delete(&engine, &event);
    fx.storage.delete_messages(&[second]).unwrap();
    engine.execute(undo).unwrap();
    let restored = find(&engine, calendar);
    assert_eq!(restored.message, Some(first));
    assert_eq!(restored.overrides.first().unwrap().message, None);

    let undo = delete(&engine, &restored);
    fx.storage.delete_account(account.id).unwrap();
    engine.execute(undo).unwrap();
    assert_eq!(find(&engine, calendar).message, None);
}
