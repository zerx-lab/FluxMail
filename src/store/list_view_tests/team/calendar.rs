//! Keep calendar and event ids stable even while a stale result is in
//! flight. No server or account configuration is needed for a local alarm.
use super::*;
use fluxmail_proto::{
    Calendar, CalendarEventId, CalendarId, CalendarKind, CalendarOccurrence, ComposeId,
    EventStatus, KeywordHue, OrganizerView, Participant, ParticipantRole, ParticipationStatus,
    TaskFilter,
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
    static SERIES: Cell<bool> = const { Cell::new(false) };
    static REFRESH_ON_OPEN: Cell<bool> = const { Cell::new(false) };
    static WAITING_FOR_REFRESH: Cell<Option<Sender<()>>> = const { Cell::new(None) };
}

static REPLIES: AtomicU32 = AtomicU32::new(0);

pub(in crate::store::list_view_tests) fn reply(command: &Command) -> bool {
    if SERIES.get() && matches!(command, Command::RespondToCalendarInvitation { .. }) {
        REPLIES.fetch_add(1, Ordering::SeqCst);
        return true;
    }
    false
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
    let mut event = CalendarOccurrence {
        transparent: false,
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
    };
    if id == 1 && SERIES.get() {
        event.recurring = true;
        event.message = Some(MESSAGE);
        event.attendees.push(Participant {
            address: "ada@example.org".into(),
            name: None,
            role: ParticipantRole::Required,
            status: ParticipationStatus::NeedsAction,
            rsvp: true,
        });
    }
    event
}

fn series() -> fluxmail_proto::CalendarEvent {
    use fluxmail_proto::{CalendarEvent, EventTime, EventZone};
    let time = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let first = if RESTORED.get() { REFRESHED } else { ALPHA };
    let row = meeting(1, first, START.get());
    CalendarEvent {
        schedule: None,
        transparent: false,
        id: row.event,
        calendar: row.calendar,
        uid: row.uid,
        summary: row.summary,
        description: row.description,
        location: None,
        start: time(row.start),
        end: time(row.end),
        recurrence: Some("FREQ=WEEKLY".to_owned()),
        exdates: Vec::new(),
        overrides: Vec::new(),
        status: row.status,
        organizer: row.organizer,
        attendees: row.attendees,
        reminders: Vec::new(),
        message: row.message,
        created: row.start,
        updated: row.start,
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
        // Make the same page refresh between pressing the row and reading
        // the selected message. The fresh page itself remains in flight.
        Query::MessageSummary { id } if *id == MESSAGE && REFRESH_ON_OPEN.replace(false) => {
            let (wake, wait) = async_channel::bounded(1);
            WAITING_FOR_REFRESH.set(Some(wake));
            store.renew_mail();
            return Some(Box::pin(async move {
                while wait.recv().await.is_ok() {}
                store.query_raw(Query::MessageSummary { id: MESSAGE }).await
            }));
        }
        Query::Organizer(request)
            if matches!(request.view, OrganizerView::Tasks(TaskFilter::DueBy(_)))
                && WAITING_FOR_REFRESH.take().is_some() =>
        {
            return Some(Box::pin(std::future::pending()));
        }
        Query::CalendarEvent { id } if SERIES.get() && *id == CalendarEventId::new(1) => {
            Response::CalendarEvent(Some(Box::new(series())))
        }
        Query::Calendars => {
            if CHANGE.replace(false) {
                switch_back(store);
            }
            Response::Calendars(calendars())
        }
        Query::CalendarHolds => Response::CalendarHolds(Vec::new()),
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
    on_host_event("refresh-during-day-task-open", |_| {
        REFRESH_ON_OPEN.set(true)
    });
    on_host_event("recurring-invitation", move |_| {
        SERIES.set(true);
        store.apply(Event::CalendarEventsChanged);
    });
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

#[test]
fn a_mailbox_switch_withdraws_only_its_own_system_reminder() {
    use nsh_core::{
        Command::Notification,
        EventKind, EventPayload, PayloadValue, ROOT_ID,
        notifications::{NotificationCommand, NotificationEvent},
    };

    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.set_environment("Notification support", |env| env.notifications = true)
        .unwrap();
    app.clear_commands();
    app.send_host_event("calendar-burst", json!(false)).unwrap();
    app.wait_for(ALPHA).unwrap();
    let permissions = |screen: &nsh_testing::Screen| {
        screen
            .commands()
            .iter()
            .filter_map(|(_, command)| match command {
                Notification(NotificationCommand::Permission { id, .. }) => Some(*id),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    app.wait_until("three permission checks", GONE, |s| {
        permissions(s).len() == 3
    })
    .unwrap();
    let ids = permissions(app.screen());
    for id in ids {
        app.engine().control().dispatch_event(
            ROOT_ID,
            EventKind::Notification,
            EventPayload::Map(vec![
                (NotificationEvent::ID, PayloadValue::Number(id.into())),
                (
                    NotificationEvent::PERMISSION,
                    PayloadValue::Str("granted".into()),
                ),
            ]),
        );
    }
    app.wait_until("all three notices were sent to the platform", GONE, |s| {
        ["calendar:alert-1", "calendar:alert-2", "calendar:alert-3"].iter().all(|id| {
            s.commands().iter().any(|(_, command)| matches!(command,
                Notification(NotificationCommand::Show { notification, .. }) if notification.id == *id))
        })
    }).unwrap();
    let close = |id: &str| Notification(NotificationCommand::Close(id.into()));
    update(&mut app, "first", "Ada renamed");
    assert!(!app.screen().sent(&close("calendar:alert-1")));
    update(&mut app, "second", "Ada");
    app.wait_until("the former mailbox alert was withdrawn", GONE, |s| {
        s.sent(&close("calendar:alert-1"))
    })
    .unwrap();
    assert!(!app.screen().sent(&close("calendar:alert-2")));
    assert!(!app.screen().sent(&close("calendar:alert-3")));
    assert!(
        !app.screen()
            .sent(&Notification(NotificationCommand::CloseAll))
    );
}

#[test]
fn a_series_confirmation_from_the_previous_mailbox_cannot_send_a_reply() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    REPLIES.store(0, Ordering::SeqCst);
    app.send_host_event("recurring-invitation", json!(null))
        .unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:tab[Agenda]").unwrap();
    app.press("role:tab[Agenda]").unwrap();
    app.answer_dialogs_myself();
    let choose = |app: &mut Headless, row: &str| {
        app.wait_for(row).unwrap();
        app.press(row).unwrap();
        let button = "role:button[Decline]";
        app.wait_for(button).unwrap();
        let before = app.screen().dialogs().len();
        app.press(button).unwrap();
        app.wait_until("choose reply scope", GONE, |s| s.dialogs().len() > before)
            .unwrap();
    };
    choose(&mut app, ALPHA_ROW);
    hold_after_return(&mut app);
    app.answer_dialog(DialogAnswer::Press("Entire series".into()))
        .unwrap();
    app.wait_for_gone(ALPHA_ROW, GONE).unwrap();
    app.wait(SETTLED).unwrap();
    assert_eq!(REPLIES.load(Ordering::SeqCst), 0);
    app.send_host_event("release-calendar", json!(null))
        .unwrap();
    choose(&mut app, "role:button[/, Revised budget meeting, /]");
    app.answer_dialog(DialogAnswer::Press("This meeting only".into()))
        .unwrap();
    app.wait_until("a fresh choice submits exactly one reply", GONE, |_| {
        REPLIES.load(Ordering::SeqCst) == 1
    })
    .unwrap();
}

const TASK: &str = "role:button[/^Edit follow-up for Dome schedule /]";
const SAVE_TASK: &str = "role:button[Save record]";

fn day_task(data: &Path) -> Headless {
    let mut app = setup(data);
    SqliteStorage::open(&data.join("fluxmail.sqlite"))
        .unwrap()
        .set_message_record(
            MESSAGE,
            &MessageRecord {
                task: Some(MailTask {
                    due: Some(1),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:button[Day plan]").unwrap();
    app.press("role:button[Day plan]").unwrap();
    app.wait_for(TASK).unwrap();
    app
}

#[test]
fn a_background_refresh_of_the_same_day_page_never_cancels_a_task_press() {
    let dir = tempdir().unwrap();
    let mut app = day_task(dir.path());
    app.send_host_event("refresh-during-day-task-open", json!(null))
        .unwrap();
    app.press(TASK).unwrap();
    app.wait_for(SAVE_TASK).unwrap();
    assert!(app.shows(SUBJECT));
}

#[test]
fn a_removed_follow_up_cannot_be_reopened_from_a_cached_day_page() {
    let dir = tempdir().unwrap();
    let mut app = day_task(dir.path());
    // Simulate an edit before its event reaches this window.
    SqliteStorage::open(&dir.path().join("fluxmail.sqlite"))
        .unwrap()
        .set_message_record(MESSAGE, &MessageRecord::default())
        .unwrap();
    app.press(TASK).unwrap();
    app.wait_for("The mailbox or message changed. Check the selected account and try again.")
        .unwrap();
    app.wait_for("No overdue mail tasks.").unwrap();
    assert!(!app.screen().matches(SAVE_TASK).unwrap());
}
