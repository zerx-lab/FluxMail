use super::*;
use crate::Storage;

fn meeting(engine: &Engine, now: i64, alarms: &[u32]) -> CalendarEvent {
    engine
        .execute(Command::SaveCalendarEvent {
            draft: CalendarEventDraft {
                transparent: None,
                id: None,
                recurrence_id: None,
                calendar: local_calendar(engine),
                summary: "Standup".to_owned(),
                description: None,
                location: Some("Room 1".to_owned()),
                start: at(now + 600),
                end: Some(at(now + 2400)),
                recurrence: Some("FREQ=DAILY;COUNT=2".to_owned()),
                exdates: Vec::new(),
                overrides: Vec::new(),
                reminders: alarms
                    .iter()
                    .map(|&minutes_before| EventReminder { minutes_before })
                    .collect(),
                attendees: Vec::new(),
                message: None,
            },
        })
        .unwrap();
    let item = occurrences(engine, now, now + 3600).pop().unwrap();
    engine.calendar_event(item.event).unwrap().unwrap()
}

fn tick(engine: &Engine, events: &async_channel::Receiver<Event>) -> (Option<i64>, Vec<String>) {
    let mut storage = engine.shared.lock().unwrap();
    let next = check_reminders(&engine.shared, &mut storage).unwrap();
    let tokens = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::CalendarReminder { token, .. } => token,
            _ => None,
        })
        .collect();
    (next, tokens)
}

fn delay(token: &str, minutes: u32) -> Command {
    Command::SnoozeCalendarReminder {
        token: token.to_owned(),
        minutes,
    }
}

#[test]
fn deferring_one_delivery_survives_restart_without_changing_the_series() {
    let (fx, engine) = engine();
    let now = fx.clock.now();
    let events = engine.subscribe();
    let event = meeting(&engine, now, &[10]);
    let token = tick(&engine, &events).1.pop().unwrap();
    let query = Query::CalendarReminder {
        token: token.clone(),
    };
    assert!(
        matches!(engine.query(query.clone()).unwrap(), Response::CalendarReminder(Some(item))
        if item.event == event.id && item.start == now + 600 && item.end == now + 2400)
    );
    assert!(matches!(
        engine.execute(delay(&token, 9)),
        Err(Error::InvalidCalendar(_))
    ));
    engine.execute(delay(&token, 10)).unwrap();
    assert!(matches!(
        engine.execute(delay(&token, 5)),
        Err(Error::CalendarChanged)
    ));
    assert!(matches!(
        engine.query(query.clone()).unwrap(),
        Response::CalendarReminder(None)
    ));
    assert_eq!(tick(&engine, &events), (Some(now + 600), vec![]));

    {
        // A pending rescan in the old process must not consume the alarm
        // after its last receiver went away, even without another publish.
        let mut storage = engine.shared.lock().unwrap();
        drop(events);
        fx.clock.set(now + 650);
        check_reminders(&engine.shared, &mut storage).unwrap();
        assert_eq!(storage.snoozed_calendar_reminders().unwrap().len(), 1);
    }
    drop(engine);
    let engine = Engine::new(fx.services(), manual_sync(50));
    // The timer may run before the app subscribes, even after the deadline.
    {
        let mut storage = engine.shared.lock().unwrap();
        check_reminders(&engine.shared, &mut storage).unwrap();
        assert_eq!(storage.snoozed_calendar_reminders().unwrap().len(), 1);
    }
    let events = engine.subscribe();
    let (next, tokens) = tick(&engine, &events);
    assert_eq!(next, Some(now + 86_400));
    assert_eq!(tokens.len(), 1);
    let again = tokens.first().unwrap();
    assert_ne!(again, &token);
    assert!(matches!(
        engine.query(query).unwrap(),
        Response::CalendarReminder(None)
    ));
    assert_eq!(
        engine.calendar_reminder(again).unwrap().unwrap().event,
        event.id
    );
    assert_eq!(engine.calendar_event(event.id).unwrap(), Some(event));
    assert!(tick(&engine, &events).1.is_empty());
    assert!(matches!(
        engine.execute(delay(again, 30)),
        Err(Error::InvalidCalendar(_))
    ));
    fx.clock.set(now + 2400);
    assert!(engine.calendar_reminder(again).unwrap().is_none());
    assert!(matches!(
        engine.execute(delay(again, 5)),
        Err(Error::CalendarChanged)
    ));
}

#[test]
fn a_deferred_alarm_coinciding_with_another_alarm_only_notifies_once_even_after_undo() {
    let (fx, engine) = engine();
    let events = engine.subscribe();
    let now = fx.clock.now();
    let event = meeting(&engine, now, &[10, 5, 0]);
    // Keep a later id occupied so undo really does restore the alarm
    // under a different id, even when the storage reuses a deleted last id.
    meeting(&engine, now + 7200, &[]);
    let token = tick(&engine, &events).1.pop().unwrap();
    engine.execute(delay(&token, 5)).unwrap();
    engine
        .execute(Command::DeleteCalendarEvent {
            id: event.id,
            recurrence_id: None,
        })
        .unwrap();
    assert!(fx.storage.snoozed_calendar_reminders().unwrap().is_empty());
    engine
        .execute(Command::UndoCalendarDeletion {
            id: event.id,
            uid: event.uid.clone(),
            calendar: event.calendar,
        })
        .unwrap();
    fx.clock.set(now + 300);
    let (next, tokens) = tick(&engine, &events);
    assert_eq!(next, Some(now + 600));
    assert_eq!(tokens.len(), 1);
    let restored = engine
        .calendar_reminder(tokens.first().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(restored.uid, event.uid);
    assert_ne!(restored.event, event.id);
    engine.shared.calendar_reminders.lock().unwrap().clear();
    assert!(tick(&engine, &events).1.is_empty());
    fx.clock.set(now + 600);
    assert_eq!(tick(&engine, &events).1.len(), 1);
}

#[test]
fn changing_a_single_occurrence_or_hiding_its_calendar_retires_the_pending_alarm() {
    let (mut fx, engine) = engine();
    let events = engine.subscribe();
    let now = fx.clock.now();
    let mut event = meeting(&engine, now, &[10]);
    let token = tick(&engine, &events).1.pop().unwrap();
    engine.execute(delay(&token, 30)).unwrap();
    event.overrides.push(EventOverride {
        start: Some(at(now + 3600)),
        end: Some(at(now + 5400)),
        summary: Some("Rescheduled".to_owned()),
        ..unchanged(event.start.clone())
    });
    fx.storage.update_calendar_event(&event).unwrap();
    fx.clock.set(now + 1800);
    assert_eq!(tick(&engine, &events), (Some(now + 3000), vec![]));
    assert!(fx.storage.snoozed_calendar_reminders().unwrap().is_empty());
    fx.clock.set(now + 3000);
    let token = tick(&engine, &events).1.pop().unwrap();
    let moved = engine.calendar_reminder(&token).unwrap().unwrap();
    assert_eq!(moved.start, now + 3600);
    assert_eq!(moved.instance, event.start.seconds);
    assert_eq!(moved.summary, "Rescheduled");
    engine.execute(delay(&token, 5)).unwrap();
    engine
        .save_calendar(
            Some(event.calendar),
            "Personal".to_owned(),
            KeywordHue::Blue,
            false,
        )
        .unwrap();
    assert_eq!(tick(&engine, &events), (None, vec![]));
    assert!(fx.storage.snoozed_calendar_reminders().unwrap().is_empty());
    engine
        .save_calendar(
            Some(event.calendar),
            "Personal".to_owned(),
            KeywordHue::Blue,
            true,
        )
        .unwrap();
    fx.clock.set(now + 3300);
    assert!(tick(&engine, &events).1.is_empty());
    assert!(engine.calendar_reminder(&token).unwrap().is_none());
}

#[test]
fn preparation_and_join_reminders_fire_once_each_and_round_trip_as_local_alarms() {
    let (fx, app) = engine();
    let now = fx.clock.now();
    let events = app.subscribe();
    let event = meeting(&app, now, &[0, 5, 10, 5]);
    let expected = vec![
        EventReminder { minutes_before: 0 },
        EventReminder { minutes_before: 5 },
        EventReminder { minutes_before: 10 },
    ];
    assert_eq!(event.reminders, expected);
    let mut distinct = std::collections::HashSet::new();
    for elapsed in [0, 300, 600] {
        fx.clock.set(now + elapsed);
        let (_, tokens) = tick(&app, &events);
        assert_eq!(tokens.len(), 1);
        let token = tokens.first().unwrap();
        assert!(distinct.insert(token.clone()));
        let target = app.calendar_reminder(token).unwrap().unwrap();
        assert_eq!(target.start, now + 600);
        assert_eq!(target.reminders, expected);
        app.shared.calendar_reminders.lock().unwrap().clear();
        assert!(tick(&app, &events).1.is_empty());
    }

    let data = app.calendar_export(event.calendar, Some(event.id)).unwrap();
    let (_other, reopened) = engine();
    reopened
        .calendar_import(
            local_calendar(&reopened),
            &data.0,
            Some(fluxmail_proto::CalendarImport {
                add: 1,
                ..Default::default()
            }),
        )
        .unwrap();
    let restored = occurrences(&reopened, now, now + 3600).pop().unwrap();
    assert_eq!(restored.reminders, expected);
}
