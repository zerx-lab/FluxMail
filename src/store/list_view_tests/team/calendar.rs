//! Keep calendar and event ids stable even while a stale result is in
//! flight. No server or account configuration is needed for a local alarm.
use super::*;
use fluxmail_proto::{
    Calendar, CalendarEventId, CalendarId, CalendarKind, CalendarOccurrence, ComposeId,
    EventStatus, KeywordHue, Participant, ParticipantRole, ParticipationStatus,
};

const ALPHA: &str = "Private budget meeting";
const BETA: &str = "Shared roadmap";
const LOCAL: &str = "Local errand";
const DISMISS: &str = "role:button[Dismiss notification]";

thread_local! {
    static OWNER: Cell<Option<Store>> = const { Cell::new(None) };
    static CHANGE: Cell<bool> = const { Cell::new(false) };
}

fn calendars() -> Vec<Calendar> {
    [(1, Some(ACCOUNT)), (2, Some(OTHER)), (3, None)]
        .into_iter()
        .map(|(id, account)| Calendar {
            id: CalendarId::new(id),
            name: format!("Calendar {id}"),
            kind: if account.is_some() {
                CalendarKind::Invitations
            } else {
                CalendarKind::Local
            },
            read_only: account.is_some(),
            color: KeywordHue::Blue,
            account,
            enabled: true,
        })
        .collect()
}

fn meeting(id: i64, summary: &str, start: i64) -> CalendarOccurrence {
    CalendarOccurrence {
        event: CalendarEventId::new(id),
        calendar: CalendarId::new(id),
        uid: "weekly".into(),
        summary: summary.to_owned(),
        description: Some(format!("Notes for {summary}")),
        location: None,
        start,
        end: start + 3600,
        all_day: false,
        recurring: false,
        instance: start,
        status: EventStatus::Confirmed,
        organizer: Some(Participant {
            address: "chair@example.org".into(),
            name: None,
            role: ParticipantRole::Required,
            status: ParticipationStatus::Accepted,
            rsvp: true,
        }),
        attendees: Vec::new(),
        message: None,
        reminders: Vec::new(),
    }
}

fn switch_back(store: Store) {
    for delegation in ["second", "first"] {
        store.apply(Event::AccountUpdated(mailbox(delegation, "Ada")));
    }
}

pub(in crate::store::list_view_tests) fn response(query: &Query) -> Option<Response> {
    let store = OWNER.get()?;
    match query {
        Query::Calendars => {
            if CHANGE.replace(false) {
                switch_back(store);
            }
            Some(Response::Calendars(calendars()))
        }
        _ => None,
    }
}

fn check_history(store: Store) {
    let event = meeting(1, ALPHA, 100);
    let guest = "guest@example.org";
    for id in [ACCOUNT, OTHER] {
        store.remember_check_in(id, &event, guest, 100, ComposeId(1));
    }
    let recent = |id| store.recent_check_in(id, &event, guest, 101);
    store.apply(Event::AccountUpdated(mailbox("first", "New name")));
    assert_eq!(recent(ACCOUNT), Some(ComposeId(1)));
    switch_back(store);
    assert_eq!(recent(ACCOUNT), None);
    assert_eq!(recent(OTHER), Some(ComposeId(1)));
    store.notifications().done("History verified");
}

pub(super) fn fixture(store: Store) {
    on_host_event("mock-calendars", move |_| {
        OWNER.set(Some(store));
        store.apply(Event::AccountAdded(Account {
            id: OTHER,
            display_name: "Offline".into(),
            address: EmailAddress::parse("offline@example.org").unwrap(),
            settings: None,
            sync_interval_secs: None,
        }));
    });
    on_host_event("history-after-switch", move |_| check_history(store));
    on_host_event("calendar-burst", move |change| {
        CHANGE.set(change.as_bool().unwrap());
        let now = crate::ui::now_seconds().unwrap();
        for (id, summary) in [(1, ALPHA), (2, BETA), (3, LOCAL)] {
            store.apply(Event::CalendarReminder {
                calendar: CalendarId::new(id),
                event: CalendarEventId::new(id),
                token: Some(format!("alert-{id}")),
                occurrence: now,
                start: now,
                end: now + 3600,
                all_day: false,
                minutes_before: 0,
                summary: summary.to_owned(),
                location: None,
            });
        }
    });
}

fn setup(data: &Path) -> Headless {
    let mut note = newsletter("example.org", SUBJECT);
    note.raw = Some(b"Subject: Dome schedule\r\n\r\nHello".to_vec());
    let mut app = start_with(data, Some(note));
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    update(&mut app, "first", "Ada");
    app.send_host_event("mock-calendars", json!(null)).unwrap();
    app
}

#[test]
fn check_in_drafts_follow_the_mailbox_and_survive_only_cosmetic_edits() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("history-after-switch", json!(null))
        .unwrap();
    app.wait_for("History verified").unwrap();
}

#[test]
fn changing_a_mailbox_retires_only_its_reminders_even_before_opening_the_calendar() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("calendar-burst", json!(false)).unwrap();
    app.wait_for(ALPHA).unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.shows(ALPHA));
    update(&mut app, "second", "Ada");
    app.wait_for(BETA).unwrap();
    update(&mut app, "first", "Ada");
    assert!(!app.shows(ALPHA));
    app.press(DISMISS).unwrap();
    app.wait_for(LOCAL).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, GONE).unwrap();
}

#[test]
fn a_late_reminder_lookup_cannot_revive_alerts_on_a_switch_back() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("calendar-burst", json!(true)).unwrap();
    app.wait_for(BETA).unwrap();
    assert!(!app.shows(ALPHA));
    app.press(DISMISS).unwrap();
    app.wait_for(LOCAL).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, GONE).unwrap();
}
