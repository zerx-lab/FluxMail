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
const ALPHA_ROW: &str = "role:button[/, Private budget meeting, /]";
const BETA_ROW: &str = "role:button[/, Shared roadmap, /]";
const LOCAL_ROW: &str = "role:button[/, Local errand, /]";
const EMAIL: &str = "role:button[Email participants]";
const REFRESHED: &str = "Revised budget meeting";

thread_local! {
    static OWNER: Cell<Option<Store>> = const { Cell::new(None) };
    static CHANGE: Cell<bool> = const { Cell::new(false) };
    static HELD_RANGE: Cell<bool> = const { Cell::new(false) };
    static RESTORED: Cell<bool> = const { Cell::new(false) };
    static START: Cell<i64> = const { Cell::new(0) };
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

pub(in crate::store::list_view_tests) fn response(
    query: &Query,
) -> Option<BoxFuture<Result<Response, Failure>>> {
    let store = OWNER.get()?;
    let answer = match query {
        Query::Calendars => {
            if CHANGE.replace(false) {
                switch_back(store);
            }
            Response::Calendars(calendars())
        }
        Query::CalendarEvents { .. } if HELD_RANGE.get() => {
            return Some(Box::pin(std::future::pending()));
        }
        Query::CalendarEvents { from, to, .. } => {
            let start = START.get();
            let first = if RESTORED.get() { REFRESHED } else { ALPHA };
            Response::CalendarEvents(
                [
                    meeting(1, first, start),
                    meeting(2, BETA, start + 120),
                    meeting(3, LOCAL, start + 240),
                ]
                .into_iter()
                .filter(|event| event.start < *to && event.end > *from)
                .collect(),
            )
        }
        Query::CalendarReminder { token } if token == "alert-1" => {
            Response::CalendarReminder(Some(Box::new(meeting(1, ALPHA, START.get()))))
        }
        _ => return None,
    };
    Some(Box::pin(async move { Ok(answer) }))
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
        START.set(crate::ui::now_seconds().unwrap() + 300);
        store.apply(Event::AccountAdded(Account {
            id: OTHER,
            display_name: "Offline".into(),
            address: EmailAddress::parse("offline@example.org").unwrap(),
            settings: None,
            sync_interval_secs: None,
        }));
    });
    on_host_event("hold-calendar-after-switch", move |_| {
        HELD_RANGE.set(true);
        RESTORED.set(true);
        switch_back(store);
        store.apply(Event::CalendarsChanged);
    });
    on_host_event("release-calendar", move |_| {
        HELD_RANGE.set(false);
        store.apply(Event::CalendarEventsChanged);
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
    setup_for(data, Idiom::Desktop)
}

fn setup_for(data: &Path, idiom: Idiom) -> Headless {
    let mut note = newsletter("example.org", SUBJECT);
    note.raw = Some(b"Subject: Dome schedule\r\n\r\nHello".to_vec());
    let mut app = start_for(data, Some(note), idiom);
    app.wait_for("text:Dome schedule").unwrap();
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

fn agenda(data: &Path, idiom: Idiom) -> Headless {
    let mut app = setup_for(data, idiom);
    app.press("role:tab[Calendar]").unwrap();
    if idiom == Idiom::Desktop {
        app.wait_for("role:tab[Agenda]").unwrap();
        app.press("role:tab[Agenda]").unwrap();
    }
    app.wait_for(ALPHA_ROW).unwrap();
    app
}

fn hold_after_return(app: &mut Headless) {
    app.send_host_event("hold-calendar-after-switch", json!(null))
        .unwrap();
}

#[test]
fn a_calendar_switch_retires_the_old_card_and_cached_rows_without_blanketing_other_calendars() {
    let dir = tempdir().unwrap();
    let mut app = agenda(dir.path(), Idiom::Desktop);
    app.press(ALPHA_ROW).unwrap();
    app.wait_for(EMAIL).unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.screen().matches(EMAIL).unwrap());
    hold_after_return(&mut app);
    app.wait_for_gone(EMAIL, GONE).unwrap();
    app.wait_for_gone(ALPHA_ROW, GONE).unwrap();
    app.wait_for(BETA_ROW).unwrap();
    app.wait_for(LOCAL_ROW).unwrap();
    // The calendars have returned under the same ids. Their events have not.
    app.wait(SETTLED).unwrap();
    assert!(!app.shows(ALPHA));
    app.send_host_event("release-calendar", json!(null))
        .unwrap();
    app.wait_for(REFRESHED).unwrap();
    assert!(!app.shows(ALPHA));
}

#[test]
fn a_phone_mailbox_switch_closes_the_old_meeting_mail_dialog() {
    let dir = tempdir().unwrap();
    let mut app = agenda(dir.path(), Idiom::Phone);
    app.press(ALPHA_ROW).unwrap();
    app.wait_for(EMAIL).unwrap();
    app.press(EMAIL).unwrap();
    let write = "role:button[Open draft]";
    app.wait_for(write).unwrap();
    hold_after_return(&mut app);
    app.wait_for_gone(write, GONE).unwrap();
    app.wait_for(BETA_ROW).unwrap();
    assert!(!app.screen().matches(ALPHA_ROW).unwrap());
    assert!(!app.screen().matches("label:Subject").unwrap());
}

#[test]
fn the_active_local_editor_keeps_unsaved_fields_through_a_delegation_change() {
    let dir = tempdir().unwrap();
    let mut app = agenda(dir.path(), Idiom::Desktop);
    app.press("role:button[New event]").unwrap();
    let title = "label:Title";
    app.wait_for(title).unwrap();
    app.type_text(title, "My local draft").unwrap();
    hold_after_return(&mut app);
    app.wait(SETTLED).unwrap();
    assert_eq!(
        app.screen().input_text(title).unwrap(),
        Some("My local draft")
    );
}

#[test]
fn an_open_invitation_reminder_closes_on_a_switch_even_if_the_same_calendar_returns() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("calendar-burst", json!(false)).unwrap();
    app.wait_for(ALPHA).unwrap();
    app.press("role:button[Open event]").unwrap();
    let detail = "Notes for Private budget meeting";
    app.wait_for(detail).unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.shows(detail));
    hold_after_return(&mut app);
    app.wait_for_gone(detail, GONE).unwrap();
    app.wait_for(BETA).unwrap();
    assert!(!app.shows(ALPHA));
}
