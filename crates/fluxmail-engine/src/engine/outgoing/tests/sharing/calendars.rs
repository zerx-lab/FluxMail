//! Switching the mailbox of a JMAP login must switch its invitations too.

use std::sync::mpsc;

use super::*;
use crate::engine::calendar::check_reminders;
use fluxmail_proto::{
    Calendar, CalendarEvent, CalendarEventId, CalendarKind, EventReminder, EventStatus, EventTime,
    EventZone,
};

fn pause_new_worker(server: &Server) -> mpsc::Sender<()> {
    let (release, gate) = mpsc::channel();
    let mut state = server.state();
    state.verify_before_gate = true;
    state.gate = Some(gate);
    release
}

fn invitations(harness: &Harness) -> Calendar {
    let Response::Calendars(all) = harness.engine.query(Query::Calendars).unwrap() else {
        panic!("expected calendars");
    };
    let mut own = all.into_iter().filter(|calendar| {
        calendar.kind == CalendarKind::Invitations && calendar.account == Some(harness.account)
    });
    let calendar = own.next().unwrap();
    assert!(own.next().is_none());
    calendar
}

fn meeting(harness: &Harness, title: &str, alarm: bool) -> CalendarEvent {
    let now = harness.fixture.clock.now();
    let at = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    harness
        .fixture
        .storage
        .clone()
        .insert_calendar_event(&CalendarEvent {
            schedule: None,
            transparent: false,
            id: CalendarEventId::new(0),
            calendar: invitations(harness).id,
            uid: "same-uid@example.org".to_owned(),
            summary: title.to_owned(),
            description: None,
            location: None,
            start: at(now + 600),
            end: at(now + 2400),
            recurrence: None,
            exdates: Vec::new(),
            overrides: Vec::new(),
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            reminders: if alarm {
                vec![EventReminder { minutes_before: 10 }]
            } else {
                Vec::new()
            },
            message: None,
            created: now,
            updated: now,
        })
        .unwrap()
}

fn visible(harness: &Harness, event: &CalendarEvent) -> bool {
    let result = harness
        .engine
        .query(Query::CalendarEvent { id: event.id })
        .unwrap();
    let Response::CalendarEvent(held) = result else {
        panic!("expected a calendar event response");
    };
    if let Some(held) = held {
        assert_eq!(&*held, event);
        true
    } else {
        false
    }
}

/// The worker may already have announced the alarm. Check while holding
/// its lock, then read what both checks published to a separate subscriber.
fn alarms(harness: &Harness, events: &async_channel::Receiver<Event>) -> Vec<(String, String)> {
    let mut db = harness.engine.shared.lock().unwrap();
    check_reminders(&harness.engine.shared, &mut db).unwrap();
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::CalendarReminder {
                token: Some(token),
                summary,
                ..
            } => Some((token, summary)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_shared_mailbox_never_gets_the_other_mailboxes_snoozed_meeting() {
    let (server, harness) = two_mailboxes("A1");
    let notices = harness.engine.subscribe();
    let private = meeting(&harness, "Private", true);
    let first = alarms(&harness, &notices);
    let [(token, title)] = first.as_slice() else {
        panic!("expected one private reminder");
    };
    assert_eq!(title, "Private");
    harness
        .engine
        .execute(Command::SnoozeCalendarReminder {
            token: token.clone(),
            minutes: 5,
        })
        .unwrap();
    open(&harness, "A2").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    assert!(!visible(&harness, &private));
    let db = &harness.fixture.storage;
    assert!(db.calendar_reminder_by_token(token).unwrap().is_none());
    assert!(db.snoozed_calendar_reminders().unwrap().is_empty());
    let shared = meeting(&harness, "Team", false);
    assert_ne!(private.id, shared.id);
    assert_ne!(private.calendar, shared.calendar);
    harness.fixture.clock.set(private.created + 300);
    assert!(alarms(&harness, &notices).is_empty());

    // The explicit mailbox is known even before the network returns.
    let release = pause_new_worker(&server);
    open(&harness, "A1").unwrap();
    assert!(visible(&harness, &private));
    assert!(!visible(&harness, &shared));
    let again = alarms(&harness, &notices);
    let [(next, title)] = again.as_slice() else {
        panic!("expected exactly the deferred alarm on return");
    };
    assert_ne!(next, token);
    assert_eq!(title, "Private");
    release.send(()).unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    for target in ["A2", "A1"] {
        open(&harness, target).unwrap();
        synced(&harness, |state| *state == SyncState::Idle);
        assert_eq!(visible(&harness, &private), target == "A1");
        assert_eq!(visible(&harness, &shared), target == "A2");
        assert_eq!(
            db.calendar_reminder_by_token(next).unwrap().is_some(),
            target == "A1"
        );
        assert!(alarms(&harness, &notices).is_empty());
    }
}

#[test]
fn a_plain_invitation_reconnects_to_its_mail_on_sync_and_refreshes_the_calendar() {
    let (server, harness) = two_mailboxes("A2");
    server.state().mail.insert(
        "A1".to_owned(),
        vec![crate::RemoteItem {
            from: Some(fluxmail_proto::Correspondent {
                name: None,
                address: "host@example.org".to_owned(),
            }),
            ..item("Review")
        }],
    );
    open(&harness, "A1").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    let original = only_message(&harness).id;
    let mut expected = meeting(&harness, "Review", false);
    expected.message = Some(original);
    assert!(
        harness
            .fixture
            .storage
            .clone()
            .update_calendar_event(&expected)
            .unwrap()
    );
    open(&harness, "A2").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    let changes = harness.engine.subscribe();
    open(&harness, "A1").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    let returned = only_message(&harness).id;
    assert_ne!(original, returned);
    expected.message = Some(returned);
    assert!(visible(&harness, &expected));
    assert!(
        std::iter::from_fn(|| changes.try_recv().ok())
            .any(|event| matches!(event, Event::CalendarEventsChanged))
    );
}

#[test]
fn a_default_mailbox_waits_for_the_server_before_restoring_its_invitation_calendar() {
    let (server, harness) = two_mailboxes("A1");
    let private = meeting(&harness, "Private", false);
    open(&harness, "A2").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    let shared = meeting(&harness, "Team", false);
    let release = pause_new_worker(&server);
    server.state().preferred = Some("A1".to_owned());
    let updates = harness.engine.subscribe();
    let changed = || {
        std::iter::from_fn(|| updates.try_recv().ok())
            .any(|event| matches!(event, Event::CalendarsChanged))
    };
    harness
        .engine
        .execute(Command::ConfigureAccount {
            id: harness.account,
            settings: jmap(),
            secret: Some("app password".to_owned()),
        })
        .unwrap();
    assert!(changed());
    let empty = invitations(&harness);
    assert_ne!(empty.id, private.calendar);
    assert_ne!(empty.id, shared.calendar);
    assert!(!visible(&harness, &private));
    assert!(!visible(&harness, &shared));
    release.send(()).unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    assert!(changed());
    assert_eq!(invitations(&harness).id, private.calendar);
    assert!(visible(&harness, &private));
    assert!(!visible(&harness, &shared));
}
