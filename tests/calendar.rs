#![cfg(test)]

//! The calendar's tab in the real workbench over a temporary local database.
//! The clock starts on Tuesday, January 1, 2030, 00:00 UTC.

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use fluxmail_engine::{CalendarReminderFire, Clock as _, Storage, SystemClock};
use fluxmail_proto::{
    AccountId, CalendarEvent, CalendarEventId, CalendarId, CalendarKind, EmailAddress,
    EventOverride, EventReminder, EventStatus, EventTime, EventZone, IdentityFields, KeywordHue,
    NewAccount, Participant, ParticipantRole, ParticipationStatus,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Command, EventKind, EventPayload, PayloadValue, ROOT_ID, Size,
    notifications::NotificationEvent,
    platform::{Idiom, Languages, Locale, Os, TimeZone},
    prelude::{Bounds, Point, Points, point, px},
    time::Clock,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, DragOptions, Headless};
use tempfile::tempdir;

const TIMEOUT: Duration = Duration::from_secs(5);
/// 2030-01-01T00:00:00Z.
const NEW_YEAR: i64 = 1_893_456_000;
const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

const NEW: &str = "role:button[New event]";
const SAVE: &str = "role:button[Save event]";
const EDIT: &str = "role:button[Edit event]";
const UNDO: &str = "role:button[Undo]";
const REVIEW: &str = "role:button[/^9:00 AM – 10:00 AM, Review, Personal, /]";

fn open(dir: &Path) -> Headless {
    open_sized(dir, 1200.0, 800.0)
}

fn open_sized(dir: &Path, width: f32, height: f32) -> Headless {
    open_at(dir, width, height, "January 2030")
}

fn open_titled(dir: &Path, title: &str) -> Headless {
    open_at(dir, 1200.0, 800.0, title)
}

fn open_at(dir: &Path, width: f32, height: f32, title: &str) -> Headless {
    let mut app = start(dir, width, height);
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(title).unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app
}

fn start(dir: &Path, width: f32, height: f32) -> Headless {
    start_in(dir, width, height, "UTC")
}

fn start_in(dir: &Path, width: f32, height: f32, zone: &str) -> Headless {
    Headless::start(config(dir, width, height, zone)).unwrap()
}

fn config(dir: &Path, width: f32, height: f32, zone: &str) -> EngineConfig {
    let mut cfg = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(NEW_YEAR.unsigned_abs())),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    cfg.data_dir = Some(dir.to_owned());
    cfg.environment.os = Os::MacOs;
    cfg.environment.idiom = Idiom::Desktop;
    cfg.environment.locale_settings.time_zone = TimeZone::parse(zone).unwrap();
    cfg
}

fn person(address: &str, status: ParticipationStatus) -> Participant {
    Participant {
        address: address.to_owned(),
        name: None,
        role: ParticipantRole::Required,
        status,
        rsvp: true,
    }
}

/// `hour` hours after New Year.
fn at(hour: i64) -> EventTime {
    EventTime {
        seconds: NEW_YEAR + hour * HOUR,
        zone: EventZone::Utc,
        all_day: false,
    }
}

/// An event of `calendar` that takes an hour, `hour` hours after New Year.
fn hour_long(calendar: CalendarId, summary: &str, hour: i64) -> CalendarEvent {
    CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar,
        uid: format!("{summary}@example.org"),
        summary: summary.to_owned(),
        description: None,
        location: None,
        start: at(hour),
        end: at(hour + 1),
        recurrence: None,
        exdates: Vec::new(),
        overrides: Vec::new(),
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: Vec::new(),
        reminders: Vec::new(),
        message: None,
        created: NEW_YEAR,
        updated: NEW_YEAR,
    }
}

fn database(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

/// The calendar of the person's own that the first start makes.
fn personal(db: &mut SqliteStorage) -> CalendarId {
    db.insert_calendar(
        "Personal",
        KeywordHue::Blue,
        CalendarKind::Local,
        None,
        true,
    )
    .unwrap()
    .id
}

/// The calendar of the invitations in the mail of `account`.
fn invitations(db: &mut SqliteStorage, name: &str, account: Option<AccountId>) -> CalendarId {
    db.insert_calendar(
        name,
        KeywordHue::Teal,
        CalendarKind::Invitations,
        account,
        true,
    )
    .unwrap()
    .id
}

fn create(app: &mut Headless, title: &str) {
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", title).unwrap();
    save(app);
}

fn save(app: &mut Headless) {
    app.press(SAVE).unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
}

/// Opens the card of the event `selector`, then its form.
fn edit(app: &mut Headless, selector: &str) {
    app.wait_for(selector).unwrap();
    app.press(selector).unwrap();
    app.wait_for(EDIT).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for("text:Edit event").unwrap();
    app.wait_for_gone(EDIT, TIMEOUT).unwrap();
}

/// Whether a view that `selector` names is on the screen.
fn has(app: &Headless, selector: &str) -> bool {
    app.screen().matches(selector).unwrap()
}

/// Whether a text on the screen starts with `start`.
fn says(app: &Headless, start: &str) -> bool {
    app.screen()
        .texts()
        .iter()
        .any(|text| text.starts_with(start))
}

/// The frame of the one view `selector` names, on the screen.
fn bounds(app: &Headless, selector: &str) -> Bounds<Points> {
    app.screen().layout(selector).unwrap().unwrap().bounds
}

fn center(app: &Headless, selector: &str) -> Point<Points> {
    bounds(app, selector).center()
}

/// Drags what `from` names by `by`, then lets it go.
fn drag(app: &mut Headless, from: &str, by: Point<Points>) {
    app.drag(from, by, DragOptions::default()).unwrap();
}

/// How far `to` is from `from`, between their centers.
fn between(app: &Headless, from: &str, to: &str) -> Point<Points> {
    let (from, to) = (center(app, from), center(app, to));
    point(to.x - from.x, to.y - from.y)
}

fn stored(dir: &Path) -> Vec<CalendarEvent> {
    SqliteStorage::open(&dir.join("fluxmail.sqlite"))
        .unwrap()
        .calendar_events(NEW_YEAR - 400 * DAY, NEW_YEAR + 400 * DAY)
        .unwrap()
}

#[test]
fn an_event_is_created_shown_edited_hidden_and_deleted() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());

    app.press(NEW).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("Enter a title.").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();

    app.press("role:button[Next]").unwrap();
    app.wait_for("February 2030").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    app.press("role:button[Previous]").unwrap();
    app.wait_for("January 2030").unwrap();
    app.wait_for(REVIEW).unwrap();

    app.press("role:tab[Agenda]").unwrap();
    app.wait_for("Tuesday, Jan 1, 2030").unwrap();
    edit(&mut app, REVIEW);
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Retrospective").unwrap();
    app.type_text("label:Location", "Room 4").unwrap();
    save(&mut app);
    let edited = "role:button[/^9:00 AM – 10:00 AM, Retrospective, Room 4, Personal, /]";
    app.wait_for(edited).unwrap();

    let personal = "role:switch[Personal]";
    for _ in 0..3 {
        app.press(personal).unwrap();
        app.wait_for("Nothing planned").unwrap();
        assert_eq!(
            app.screen().accessibility_state(personal).unwrap().checked,
            Some(nsh_core::Checked::False)
        );
        app.press(personal).unwrap();
        app.wait_for(edited).unwrap();
        assert_eq!(
            app.screen().accessibility_state(personal).unwrap().checked,
            Some(nsh_core::Checked::True)
        );
    }

    // Deleting is done at once, from the form as from the card, and undone.
    app.press("role:tab[Week]").unwrap();
    app.wait_for(edited).unwrap();
    edit(&mut app, edited);
    app.press("role:button[Delete]").unwrap();
    app.wait_for_gone(edited, TIMEOUT).unwrap();
    app.wait_for("Deleted “Retrospective”").unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(edited).unwrap();
    app.wait_for_gone("role:button[Delete]", TIMEOUT).unwrap();
    app.press(edited).unwrap();
    app.wait_for("role:button[Delete]").unwrap();
    app.press("role:button[Delete]").unwrap();
    app.wait_for_gone(edited, TIMEOUT).unwrap();
    drop(app);
    assert!(stored(dir.path()).is_empty());
}

#[test]
fn a_day_opens_a_prefilled_event_that_warns_of_a_conflict() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let day = "role:button[New event on Wednesday, Jan 9, 2030]";
    app.press(day).unwrap();
    app.type_text("label:Title", "Review").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();

    app.press("role:button[New event on Thursday, Jan 10, 2030]")
        .unwrap();
    app.wait_for("label:Title").unwrap();
    app.run_for(Duration::from_millis(300)).unwrap();
    assert!(!says(&app, "Overlaps"));
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press(day).unwrap();
    app.wait_for("Overlaps “Review” (9:00 AM – 10:00 AM).")
        .unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    app.wait_for("Overlaps “Review” (9:00 AM – 10:00 AM).")
        .unwrap();
    save(&mut app);
    app.wait_for("role:button[/^All day, Holiday, Personal, /]")
        .unwrap();

    // An event does not conflict with itself.
    edit(&mut app, "role:button[/^All day, Holiday, Personal, /]");
    app.wait_for("role:switch[All day]").unwrap();
    app.press("role:switch[All day]").unwrap();
    app.wait_for("Overlaps “Review” (9:00 AM – 10:00 AM).")
        .unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    drop(app);

    let events = stored(dir.path());
    let review = events.iter().find(|e| e.summary == "Review").unwrap();
    assert_eq!(review.start.seconds, NEW_YEAR + 8 * DAY + 9 * HOUR);
    assert_eq!(review.end.seconds, NEW_YEAR + 8 * DAY + 10 * HOUR);
    let holiday = events.iter().find(|e| e.summary == "Holiday").unwrap();
    assert!(holiday.start.all_day);
    assert_eq!(holiday.start.seconds, NEW_YEAR + 8 * DAY);
    assert_eq!(holiday.end.seconds, NEW_YEAR + 9 * DAY);
}

#[test]
fn find_a_time_uses_real_gaps_between_overnight_events_and_invitations() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    let account = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Bo".to_owned(),
            address: EmailAddress::parse("bo@example.org").unwrap(),
        })
        .unwrap()
        .0
        .id;
    let invited = invitations(&mut db, "Invites", Some(account));
    db.insert_calendar_event(&CalendarEvent {
        end: at(10),
        ..hour_long(local, "Night shift", -1)
    })
    .unwrap();
    for (name, hour, answer) in [
        ("Review", 10, ParticipationStatus::Tentative),
        ("Declined", 11, ParticipationStatus::Declined),
    ] {
        db.insert_calendar_event(&CalendarEvent {
            organizer: Some(person("ada@example.org", ParticipationStatus::Accepted)),
            attendees: vec![person("bo@example.org", answer)],
            ..hour_long(invited, name, hour)
        })
        .unwrap();
    }
    db.insert_calendar_event(&CalendarEvent {
        start: EventTime {
            seconds: at(11).seconds + 1800,
            ..at(11)
        },
        ..hour_long(local, "Lunch", 11)
    })
    .unwrap();
    db.insert_calendar_event(&CalendarEvent {
        status: EventStatus::Cancelled,
        ..hour_long(local, "Cancelled", 11)
    })
    .unwrap();
    drop(db);
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Debrief").unwrap();
    app.type_text("label:Location", "Room B").unwrap();
    app.press("role:button[Find a time]").unwrap();
    app.wait_for("role:button[Use Tuesday, Jan 1, 2030, 12:00 PM – 1:00 PM]")
        .unwrap();
    app.press("role:button[Duration: 60 min]").unwrap();
    app.press("role:menuitemradio[30 min]").unwrap();
    let slot = "role:button[Use Tuesday, Jan 1, 2030, 11:00 AM – 11:30 AM]";
    app.wait_for(slot).unwrap();
    app.press(slot).unwrap();
    app.wait_for_gone(slot, TIMEOUT).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let new = events.iter().find(|e| e.summary == "Debrief").unwrap();
    assert_eq!(new.calendar, local);
    assert_eq!(new.location.as_deref(), Some("Room B"));
    assert_eq!(new.start.seconds, at(11).seconds);
    assert_eq!(new.end.seconds, at(11).seconds + 1800);
}

#[test]
fn an_event_marked_free_stays_on_the_calendar_but_leaves_its_hour_open() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    app.press("role:switch[Show as free]").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("Free").unwrap();
    app.press("role:button[Edit event]").unwrap();
    let toggle = "role:switch[Show as free]";
    app.wait_for(toggle).unwrap();
    assert_eq!(
        app.screen().accessibility_state(toggle).unwrap().checked,
        Some(nsh_core::Checked::True)
    );
    save(&mut app);
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Planning").unwrap();
    app.press("role:button[Find a time]").unwrap();
    let time = "role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 10:00 AM]";
    app.wait_for(time).unwrap();
    app.press(time).unwrap();
    save(&mut app);
    drop(app);
    let rows = stored(dir.path());
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|event| event.start.seconds == at(9).seconds)
    );
    assert!(
        rows.iter()
            .any(|e| e.summary == "Review" && e.transparent && !e.reminders.is_empty())
    );
    assert!(
        rows.iter()
            .any(|e| e.summary == "Planning" && !e.transparent)
    );
}

#[test]
fn find_a_time_on_a_phone_handles_all_day_blocks_and_rapid_week_changes() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    db.insert_calendar_event(&CalendarEvent {
        start: EventTime {
            all_day: true,
            ..at(0)
        },
        end: EventTime {
            all_day: true,
            ..at(7 * 24)
        },
        ..hour_long(local, "Leave", 0)
    })
    .unwrap();
    drop(db);
    // Local midnight is the previous UTC day. The entire first week is busy.
    let mut cfg = config(dir.path(), 360.0, 640.0, "Pacific/Kiritimati");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(NEW).unwrap();
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Back to work").unwrap();
    app.press("role:button[Find a time]").unwrap();
    app.wait_for(
        "No openings in these hours. Try a shorter duration, other hours or another week.",
    )
    .unwrap();
    for direction in ["next", "previous", "next"] {
        app.press(&format!("role:button[Check {direction} week]"))
            .unwrap();
    }
    let slot = "role:button[Use Tuesday, Jan 8, 2030, 9:00 AM – 10:00 AM]";
    app.wait_for(slot).unwrap();
    let by = bounds(&app, slot).origin.y - px(200.0);
    if by > px(0.0) {
        app.scroll(slot, by).unwrap();
    }
    let layout = app.screen().layout(slot).unwrap().unwrap();
    assert!(!layout.clipped && !layout.hidden, "{layout:?}");
    assert!(layout.bounds.right() <= px(360.0), "{layout:?}");
    assert!(layout.bounds.size.height >= px(48.0), "{layout:?}");
    app.press(slot).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let new = events.iter().find(|e| e.summary == "Back to work").unwrap();
    assert_eq!(new.start.seconds, at(7 * 24 + 9 - 14).seconds);
}

#[test]
fn find_a_time_ignores_only_the_edited_instance_and_honours_moved_and_skipped_dates() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    db.insert_calendar_event(&CalendarEvent {
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(24 + 9),
            start: Some(at(24 + 10)),
            end: Some(at(24 + 12)),
            summary: Some("Moved".to_owned()),
            description: None,
            location: None,
            reminders: None,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
            cancelled: false,
        }],
        exdates: vec![at(48 + 9)],
        ..series(local, "Daily", 9, "FREQ=DAILY;COUNT=7")
    })
    .unwrap();
    db.insert_calendar_event(&hour_long(local, "Intake", 24 + 9))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let first = "role:button[9:00 AM – 10:00 AM, Daily, Personal, Tuesday, Jan 1, 2030]";
    app.wait_for(first).unwrap();
    edit(&mut app, first);
    app.press("role:button[Find a time]").unwrap();
    app.wait_for("role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 10:00 AM]")
        .unwrap();
    app.wait_for("role:button[Use Wednesday, Jan 2, 2030, 12:00 PM – 1:00 PM]")
        .unwrap();
    app.wait_for("role:button[Use Thursday, Jan 3, 2030, 9:00 AM – 10:00 AM]")
        .unwrap();
    let saturday = "role:button[Use Saturday, Jan 5, 2030, 10:00 AM – 11:00 AM]";
    assert!(!has(&app, saturday));
    app.press("role:switch[Include weekends]").unwrap();
    app.wait_for(saturday).unwrap();
    app.press(saturday).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events.iter().find(|e| e.summary == "Daily").unwrap();
    assert_eq!(event.overrides.len(), 2);
    let changed = event
        .overrides
        .iter()
        .find(|o| o.recurrence_id.seconds == at(9).seconds)
        .unwrap();
    assert_eq!(
        changed.start.as_ref().unwrap().seconds,
        at(4 * 24 + 10).seconds
    );
    assert_eq!(event.exdates, vec![at(48 + 9)]);
}

#[test]
fn find_a_time_does_not_treat_hidden_calendars_as_an_empty_week() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    db.insert_calendar(
        "Personal",
        KeywordHue::Blue,
        CalendarKind::Local,
        None,
        false,
    )
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.press("role:button[Find a time]").unwrap();
    app.wait_for("All calendars are hidden. Show a calendar to check for openings.")
        .unwrap();
    assert!(!has(&app, "role:button[/^Use Tuesday/]"));
}

#[test]
fn deleting_one_occurrence_keeps_the_series_through_an_edit() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Standup").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Every week").unwrap();
    app.press("role:button[Reminder: 10 minutes before]")
        .unwrap();
    app.press("30 minutes before").unwrap();
    app.wait_for("role:button[Reminder: 30 minutes before]")
        .unwrap();
    save(&mut app);
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, Personal, /]";
    // The five Tuesdays of January.
    app.wait_until("five occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 5)
    })
    .unwrap();

    app.press(&format!("{standup} >> nth=1")).unwrap();
    app.wait_for("role:button[Delete]").unwrap();
    app.press("role:button[Delete]").unwrap();
    app.press("role:menuitem[Delete this event]").unwrap();
    app.wait_until("four occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 4)
    })
    .unwrap();

    edit(&mut app, &format!("{standup} >> nth=0"));
    app.wait_for("role:button[Edit: This event]").unwrap();
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("role:button[Repeat: Every week]").unwrap();
    app.type_text("label:Description", "Short.").unwrap();
    save(&mut app);
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=TU"));
    assert_eq!(event.description.as_deref(), Some("Short."));
    assert_eq!(event.reminders[0].minutes_before, 30);
    assert_eq!(event.overrides.len(), 1);
    assert_eq!(
        event.overrides[0].recurrence_id.seconds,
        NEW_YEAR + 7 * DAY + 9 * HOUR
    );
}

#[test]
fn editing_one_occurrence_keeps_the_other_weeks() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Standup").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Every week").unwrap();
    save(&mut app);
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, Personal, /]";
    app.wait_until("five occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 5)
    })
    .unwrap();

    edit(&mut app, &format!("{standup} >> nth=1"));
    app.wait_for("role:button[Edit: This event]").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Moved").unwrap();
    save(&mut app);
    app.wait_until("one moved week", TIMEOUT, |screen| {
        screen
            .count("role:button[/^9:00 AM – 10:00 AM, Moved, Personal, /]")
            .is_ok_and(|count| count == 1)
            && screen.count(standup).is_ok_and(|count| count == 4)
    })
    .unwrap();
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.summary, "Standup");
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=TU"));
    assert_eq!(event.overrides.len(), 1);
    let change = &event.overrides[0];
    assert_eq!(change.recurrence_id.seconds, NEW_YEAR + 7 * DAY + 9 * HOUR);
    assert_eq!(change.summary.as_deref(), Some("Moved"));
}

#[test]
fn keys_move_and_switch_views_but_never_while_typing() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press_key("right").unwrap();
    app.wait_for("February 2030").unwrap();
    app.press_key("left").unwrap();
    app.press_key("left").unwrap();
    app.wait_for("December 2029").unwrap();
    app.press_key("t").unwrap();
    app.wait_for("January 2030").unwrap();
    app.press_key("w").unwrap();
    app.wait_for("Dec 30, 2029 – Jan 5, 2030").unwrap();
    app.press_key("d").unwrap();
    app.wait_for("Tuesday, Jan 1, 2030").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("Wednesday, Jan 2, 2030").unwrap();
    app.press_key("y").unwrap();
    app.wait_for("text:2030").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("text:2031").unwrap();
    app.press_key("t").unwrap();
    app.wait_for("text:2030").unwrap();
    app.press_key("a").unwrap();
    app.wait_for("Nothing planned").unwrap();
    app.press_key("m").unwrap();
    app.wait_for("January 2030").unwrap();

    app.press_key("n").unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "want").unwrap();
    app.press_key("w").unwrap();
    app.press_key("d").unwrap();
    app.press_key("y").unwrap();
    app.press_key("right").unwrap();
    assert!(app.shows("January 2030"));
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press_key("n").unwrap();
    app.wait_for(SAVE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
}

#[test]
fn the_hour_grid_places_what_is_pressed_into_it() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:tab[Week]").unwrap();
    let wednesday = "id:calendar-day-2030-01-02";
    app.wait_for(wednesday).unwrap();
    assert_eq!(app.screen().count("id:calendar-now"), Ok(1));

    // The lower half of the 14th hour starts at its half.
    let add = |app: &mut Headless, y: f32, title: &str| {
        app.press_at(wednesday, point(px(10.0), px(y))).unwrap();
        app.wait_for("label:Title").unwrap();
        app.type_text("label:Title", title).unwrap();
        save(app);
    };
    add(&mut app, 14.0 * 48.0 + 30.0, "Review");
    let review = "role:button[/^2:30 PM – 3:30 PM, Review, Personal, /]";
    app.wait_for(review).unwrap();
    let alone = bounds(&app, review);
    let column = bounds(&app, wednesday);
    assert!((alone.origin.y - column.origin.y - px(14.5 * 48.0)).0.abs() < 2.0);
    assert!(alone.size.width.0 > column.size.width.0 * 0.9);

    add(&mut app, 15.0 * 48.0 + 40.0, "Late");
    add(&mut app, 15.0 * 48.0 + 5.0, "Call");
    let call = "role:button[/^3:00 PM – 4:00 PM, Call, Personal, /]";
    app.wait_for(call).unwrap();
    let (left, right) = (bounds(&app, review), bounds(&app, call));
    assert!(left.origin.x + left.size.width <= right.origin.x);
    assert!(right.size.width.0 < column.size.width.0 * 0.55);

    // An event over midnight goes on at the top of the next day.
    add(&mut app, 23.0 * 48.0 + 40.0, "Release");
    let release = "role:button[/^11:30 PM – 12:30 AM, Release, Personal, /]";
    app.wait_until("both days", TIMEOUT, |screen| {
        screen.count(release).is_ok_and(|count| count == 2)
    })
    .unwrap();

    app.press("role:button[Thursday, Jan 3, 2030]").unwrap();
    app.wait_for("text:Thursday, Jan 3, 2030").unwrap();
    app.wait_for_gone(review, TIMEOUT).unwrap();
    let (rest, thursday) = (
        bounds(&app, release),
        bounds(&app, "id:calendar-day-2030-01-03"),
    );
    assert!((rest.origin.y - thursday.origin.y).0.abs() < 2.0);
    assert_eq!(app.screen().count("id:calendar-now"), Ok(0));

    app.press("role:button[Previous]").unwrap();
    app.wait_for(review).unwrap();
    edit(&mut app, review);
}

#[test]
fn the_smallest_window_fits_the_toolbar_and_opens_on_the_working_day() {
    let dir = tempdir().unwrap();
    let mut app = open_sized(dir.path(), 900.0, 560.0);
    let new = bounds(&app, NEW);
    assert!(new.origin.x + new.size.width <= px(900.0), "{new:?}");
    let title = bounds(&app, "role:header[January 2030]");
    let back = bounds(&app, "role:button[Previous]");
    assert!(title.origin.x + title.size.width <= back.origin.x);

    // The periods fold into a menu.
    assert!(!has(&app, "role:tab[Day]"));
    app.press("role:button[Next]").unwrap();
    app.wait_for("role:header[February 2030]").unwrap();
    app.press("role:button[View: Month]").unwrap();
    app.press("role:menuitemradio[Day]").unwrap();
    app.wait_for("id:calendar-day-2030-02-01").unwrap();
    // 07:30 is the first half hour in sight.
    app.wait_until("the working day", TIMEOUT, |screen| {
        let top = |selector| {
            screen
                .layout(selector)
                .ok()
                .flatten()
                .map(|l| l.bounds.origin.y)
        };
        top("id:calendar-hours")
            .zip(top("id:calendar-day-2030-02-01"))
            .is_some_and(|(hours, day)| ((hours - day).0 - 7.5 * 48.0).abs() < 1.0)
    })
    .unwrap();
}

#[test]
fn the_smallest_window_has_room_for_the_widest_hour() {
    let dir = tempdir().unwrap();
    let mut app = open_sized(dir.path(), 900.0, 560.0);
    app.press("role:button[View: Month]").unwrap();
    app.press("role:menuitemradio[Week]").unwrap();
    app.wait_for("id:calendar-day-2030-01-05").unwrap();
    app.settle();
    // CoreText sets a semibold “上午11:00” 60.8 points wide; the tests' own
    // text is narrower. It ends 10 points before the days.
    let hours = bounds(&app, "id:calendar-hours");
    let first = bounds(&app, "id:calendar-day-2029-12-30");
    let room = first.origin.x - hours.origin.x - px(10.0);
    assert!(room >= px(60.8), "{room:?}");
    let last = bounds(&app, "id:calendar-day-2030-01-05");
    assert!(last.origin.x + last.size.width <= px(900.0), "{last:?}");
    assert!(last.size.width >= px(56.0), "{last:?}");
}

#[test]
fn a_whole_day_event_sits_over_the_hours() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:tab[Day]").unwrap();
    app.wait_for("text:Tuesday, Jan 1, 2030").unwrap();
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    save(&mut app);
    let holiday = "role:button[/^All day, Holiday, Personal, /]";
    app.wait_for(holiday).unwrap();
    let event = bounds(&app, holiday);
    let hours = bounds(&app, "id:calendar-hours");
    assert!(event.origin.y + event.size.height <= hours.origin.y);
    // Let go over the hours it takes one of them.
    let ten = hours.origin.y + px(10.25 * 48.0);
    drag(&mut app, holiday, point(px(0.0), ten - event.center().y));
    app.wait_for("role:button[/^10:00 AM – 11:00 AM, Holiday, /]")
        .unwrap();
}

#[test]
fn the_year_marks_days_and_opens_months_and_days() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();

    app.press("role:tab[Year]").unwrap();
    app.wait_for("text:2030").unwrap();
    for month in [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ] {
        let title = format!("role:button[{month} 2030]");
        assert_eq!(app.screen().count(&title), Ok(1), "{month}");
    }
    let marked = "role:button[Tuesday, Jan 1, 2030, events: 1]";
    app.wait_for(marked).unwrap();
    assert_eq!(
        app.screen().count("id:calendar-year >> id:calendar-dot"),
        Ok(1)
    );
    // Months stand side by side.
    let (jan, feb) = (
        bounds(&app, "role:button[January 2030]"),
        bounds(&app, "role:button[February 2030]"),
    );
    assert_eq!(jan.origin.y, feb.origin.y);

    app.press("role:button[March 2030]").unwrap();
    app.wait_for("role:button[New event on Friday, Mar 15, 2030]")
        .unwrap();
    app.press("role:tab[Year]").unwrap();
    app.press("role:button[Friday, Mar 15, 2030]").unwrap();
    app.wait_for("id:calendar-day-2030-03-15").unwrap();
    assert!(app.shows("Friday, Mar 15, 2030"));

    app.press("role:tab[Year]").unwrap();
    app.press(marked).unwrap();
    app.wait_for(REVIEW).unwrap();
}

/// The engine keeps the machine's time, whatever the clock of the window.
#[test]
fn a_reminder_missed_while_the_app_was_closed_says_the_event_has_started() {
    let dir = tempdir().unwrap();
    let now = SystemClock.now();
    let time = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    db.insert_calendar_event(&CalendarEvent {
        start: time(now - 20 * 60),
        end: time(now + 40 * 60),
        reminders: vec![EventReminder { minutes_before: 10 }],
        ..hour_long(calendar, "Standup", 0)
    })
    .unwrap();
    drop(db);

    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("Already started").unwrap();
    assert!(!has(&app, "text:Starting soon"));
}

fn active_meeting(db: &mut SqliteStorage, calendar: CalendarId, now: i64) -> CalendarEvent {
    let time = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    db.insert_calendar_event(&CalendarEvent {
        start: time(now + 5 * 60),
        end: time(now + 20 * 60),
        reminders: vec![EventReminder { minutes_before: 10 }],
        description: Some("Check the final agenda".to_owned()),
        location: Some("https://example.org/meeting".to_owned()),
        ..hour_long(calendar, "Planning call", 0)
    })
    .unwrap()
}

fn alarm_window(dir: &Path, now: i64, phone: bool) -> Headless {
    let (width, height) = if phone {
        (360.0, 640.0)
    } else {
        (1200.0, 800.0)
    };
    let mut cfg = config(dir, width, height, "UTC");
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(now.unsigned_abs()));
    cfg.environment.notifications = true;
    if phone {
        cfg.environment.os = Os::Android;
        cfg.environment.idiom = Idiom::Phone;
    }
    Headless::start(cfg).unwrap()
}

fn press_calendar_notification(app: &mut Headless, token: &str) {
    app.engine().control().dispatch_event(
        ROOT_ID,
        EventKind::Notification,
        EventPayload::Map(vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(format!("calendar:{token}")),
        )]),
    );
    app.run_for(Duration::from_millis(30)).unwrap();
}

#[test]
fn a_calendar_notice_only_offers_delays_before_the_end_and_keeps_the_original_event() {
    let dir = tempdir().unwrap();
    let now = SystemClock.now();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let meeting = active_meeting(&mut db, calendar, now);
    drop(db);
    let mut app = alarm_window(dir.path(), now, false);
    app.wait_for("role:button[Remind later]").unwrap();
    app.press("role:button[Remind later]").unwrap();
    app.wait_for("role:menuitem[In 5 minutes]").unwrap();
    assert!(has(&app, "role:menuitem[In 10 minutes]"));
    assert!(!has(&app, "role:menuitem[In 30 minutes]"));
    app.press("role:menuitem[In 10 minutes]").unwrap();
    app.wait_for("Reminder set for 10 minutes from now")
        .unwrap();
    app.wait_for_gone("role:button[Open event]", TIMEOUT)
        .unwrap();
    drop(app);
    let db = database(dir.path());
    assert_eq!(
        db.calendar_event(meeting.id).unwrap(),
        Some(meeting.clone())
    );
    let pending = db.snoozed_calendar_reminders().unwrap();
    assert_eq!(pending.len(), 1);
    let (event, fire) = pending.first().unwrap();
    assert_eq!(*event, meeting.id);
    assert_eq!(fire.occurrence, meeting.start.seconds);
    assert!(fire.snoozed_until.unwrap() >= now + 600);
}

#[test]
fn opening_a_calendar_notice_on_a_phone_shows_the_invitation_and_its_join_link() {
    let dir = tempdir().unwrap();
    let now = SystemClock.now();
    let mut db = database(dir.path());
    personal(&mut db);
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    let calendar = invitations(&mut db, "Team", None);
    active_meeting(&mut db, calendar, now);
    drop(db);
    let mut app = alarm_window(dir.path(), now, true);
    app.wait_for("role:button[Open event]").unwrap();
    app.press("role:button[Open event]").unwrap();
    app.wait_for("Check the final agenda").unwrap();
    app.wait_for("role:button[Open link]").unwrap();
    app.wait_for("role:button[Use as template]").unwrap();
    assert!(!has(&app, EDIT));
    app.press("role:button[Remind later]").unwrap();
    app.wait_for("role:menuitem[In 5 minutes]").unwrap();
    app.press("role:menuitem[In 5 minutes]").unwrap();
    app.wait_for("Reminder set for 5 minutes from now").unwrap();
    app.wait_for_gone("Check the final agenda", TIMEOUT)
        .unwrap();
}

#[test]
fn a_system_calendar_notification_waits_for_startup_and_never_replaces_a_draft() {
    let dir = tempdir().unwrap();
    let now = SystemClock.now();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let meeting = active_meeting(&mut db, calendar, now);
    let token = "0123456789abcdef0123456789abcdef";
    assert!(
        db.save_calendar_reminder(
            meeting.id,
            CalendarReminderFire {
                occurrence: meeting.start.seconds,
                instance_start: Some(meeting.start.seconds),
                minutes_before: 10,
                fired_at: now,
                notice_token: Some(token.to_owned()),
                snoozed_until: None,
            },
            None
        )
        .unwrap()
    );
    drop(db);
    let mut app = alarm_window(dir.path(), now, false);
    press_calendar_notification(&mut app, token);
    app.wait_for("Check the final agenda").unwrap();
    app.press(EDIT).unwrap();
    app.wait_for("label:Title").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Revised call").unwrap();
    press_calendar_notification(&mut app, token);
    assert!(has(&app, SAVE));
    save(&mut app);
    app.wait_for("Check the final agenda").unwrap();
    app.wait_for("Revised call").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Check the final agenda", TIMEOUT)
        .unwrap();
    // Legacy notification ids could refer to an entirely different meeting.
    press_calendar_notification(
        &mut app,
        &format!("{}:{}", meeting.id.get(), meeting.start.seconds),
    );
    app.wait_for("Could not open the event").unwrap();
    assert!(!has(&app, EDIT));
}

#[test]
fn an_event_from_mail_is_never_edited_but_can_be_deleted() {
    let dir = tempdir().unwrap();
    let named = |name: &str, address, status| Participant {
        name: Some(name.to_owned()),
        ..person(address, status)
    };
    let mut db = database(dir.path());
    let calendar = invitations(&mut db, "Work mail", None);
    db.insert_calendar_event(&CalendarEvent {
        location: Some("Hall".to_owned()),
        organizer: Some(named(
            "Ada",
            "ada@example.org",
            ParticipationStatus::Accepted,
        )),
        attendees: vec![named("Bo", "bo@example.org", ParticipationStatus::Declined)],
        ..hour_long(calendar, "Kickoff", 9)
    })
    .unwrap();
    drop(db);

    let mut app = open(dir.path());
    let kickoff = "role:button[/^9:00 AM – 10:00 AM, Kickoff, Hall, Work mail, /]";
    app.wait_for(kickoff).unwrap();
    app.press(kickoff).unwrap();
    app.wait_for("Ada <ada@example.org>").unwrap();
    app.wait_for("Bo <bo@example.org>: Declined").unwrap();
    app.wait_for("This event follows your mail and cannot be edited.")
        .unwrap();
    assert!(!has(&app, SAVE));
    assert!(!has(&app, EDIT));
    // The question comes once the engine has said what would go.
    app.answer_dialogs_myself();
    app.press("role:button[Delete]").unwrap();
    app.wait_until("the question", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Delete".to_owned()))
        .unwrap();
    app.wait_for_gone("role:button[/, Kickoff, /]", TIMEOUT)
        .unwrap();
    assert!(!has(&app, UNDO));
}

#[test]
fn reuse_event_copies_the_overnight_exception_and_its_reminders_without_the_series() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    let team = db
        .insert_calendar("Team", KeywordHue::Teal, CalendarKind::Local, None, true)
        .unwrap()
        .id;
    let alarms = vec![
        EventReminder { minutes_before: 5 },
        EventReminder { minutes_before: 20 },
    ];
    let original = db
        .insert_calendar_event(&CalendarEvent {
            description: Some("Base description".to_owned()),
            location: Some("Office".to_owned()),
            overrides: vec![EventOverride {
                transparent: None,
                recurrence_id: at(9),
                start: Some(at(23)),
                end: Some(at(25)),
                summary: Some("Late support".to_owned()),
                location: Some("Remote".to_owned()),
                description: Some(String::new()),
                reminders: Some(alarms.clone()),
                attendees: Vec::new(),
                replace_attendees: false,
                inherit_answers: false,
                invited_addresses: Vec::new(),
                message: None,
                cancelled: false,
            }],
            ..series(team, "Weekly", 9, "FREQ=WEEKLY;COUNT=3")
        })
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let shifted = "role:button[/, Late support, Remote, Team, /] >> nth=0";
    app.wait_for(shifted).unwrap();
    app.press(shifted).unwrap();
    app.wait_for("role:button[Use as template]").unwrap();
    app.press("role:button[Use as template]").unwrap();
    app.wait_for_gone("role:button[Use as template]", TIMEOUT)
        .unwrap();
    app.wait_for("role:button[Calendar: Team]").unwrap();
    app.wait_for("role:button[Repeat: Does not repeat]")
        .unwrap();
    app.wait_for("role:button[Reminder: Custom]").unwrap();
    assert!(!has(&app, "role:button[Delete]"));
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events.len(), 2);
    assert!(events.contains(&original));
    let copy = events.iter().find(|e| e.id != original.id).unwrap();
    assert_ne!(copy.uid, original.uid);
    assert_eq!(copy.calendar, team);
    assert_eq!(copy.summary, "Late support");
    assert_eq!(copy.location.as_deref(), Some("Remote"));
    assert!(copy.description.is_none());
    assert_eq!(copy.reminders, alarms);
    assert_eq!(copy.start.seconds, at(47).seconds);
    assert_eq!(copy.end.seconds, at(49).seconds);
    assert!(copy.recurrence.is_none() && copy.exdates.is_empty() && copy.overrides.is_empty());
}

#[test]
fn reuse_event_from_an_invitation_can_be_rescheduled_without_copying_people_or_mail() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    let mail = invitations(&mut db, "Work", None);
    let invitation = db
        .insert_calendar_event(&CalendarEvent {
            description: Some("Prepare a demo".to_owned()),
            organizer: Some(person("ada@example.org", ParticipationStatus::Accepted)),
            attendees: vec![person("bo@example.org", ParticipationStatus::NeedsAction)],
            message: Some(fluxmail_proto::MessageId::new(42)),
            ..hour_long(mail, "Kickoff", 9)
        })
        .unwrap();
    db.insert_calendar_event(&hour_long(local, "Morning review", 24 + 9))
        .unwrap();
    drop(db);

    let mut app = open(dir.path());
    let original = "role:button[/, Kickoff, Work, /]";
    app.wait_for(original).unwrap();
    let reuse = |app: &mut Headless| {
        app.right_click(original).unwrap();
        app.press("role:menuitem[Use as template]").unwrap();
        app.wait_for("role:button[Calendar: Personal]").unwrap();
    };
    reuse(&mut app);
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    reuse(&mut app);
    app.press("role:button[Find a time]").unwrap();
    let slot = "role:button[Use Wednesday, Jan 2, 2030, 10:00 AM – 11:00 AM]";
    app.wait_for(slot).unwrap();
    app.press(slot).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events.len(), 3);
    assert!(events.contains(&invitation));
    let copy = events
        .iter()
        .find(|e| e.calendar == local && e.summary == "Kickoff")
        .unwrap();
    assert_ne!(copy.uid, invitation.uid);
    assert_eq!(copy.description.as_deref(), Some("Prepare a demo"));
    assert!(copy.message.is_none() && copy.organizer.is_none() && copy.attendees.is_empty());
    assert_eq!(copy.start.seconds, at(34).seconds);
    assert_eq!(copy.end.seconds, at(35).seconds);
    assert!(copy.reminders.is_empty());
}

#[test]
fn reuse_event_on_a_phone_preserves_the_local_dates_of_a_multi_day_event() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    let original = db
        .insert_calendar_event(&CalendarEvent {
            start: EventTime {
                all_day: true,
                ..at(0)
            },
            end: EventTime {
                all_day: true,
                ..at(48)
            },
            ..hour_long(local, "Show", 0)
        })
        .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "Pacific/Kiritimati");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let show = "role:button[/, Show, Personal, /] >> nth=0";
    app.wait_for(show).unwrap();
    app.press(show).unwrap();
    let reuse = "role:button[Use as template]";
    app.wait_for(reuse).unwrap();
    let button = bounds(&app, reuse);
    assert!(
        button.right() <= px(360.0) && button.size.height >= px(48.0),
        "{button:?}"
    );
    app.press(reuse).unwrap();
    app.wait_for(SAVE).unwrap();
    assert!(!has(&app, "role:button[Find a time]"));
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events.len(), 2);
    let copy = events.iter().find(|e| e.id != original.id).unwrap();
    assert!(copy.start.all_day && copy.end.all_day);
    assert_eq!(copy.start.seconds, at(48).seconds);
    assert_eq!(copy.end.seconds, at(96).seconds);
}

#[test]
fn the_link_of_an_event_opens_and_a_doubtful_one_asks_first() {
    const CALL: &str = "https://meet.example.com/design";
    const PLAIN: &str = "http://meet.example.com/retro";
    const OPEN_LINK: &str = "role:button[Open link]";
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    for (summary, link, hour) in [("Design", CALL, 9), ("Retro", PLAIN, 13)] {
        db.insert_calendar_event(&CalendarEvent {
            location: Some(format!("Video: {link}, room 4")),
            ..hour_long(calendar, summary, hour)
        })
        .unwrap();
    }
    drop(db);

    let mut app = open(dir.path());
    app.answer_dialogs_myself();
    app.press("role:button[/^9:00 AM – 10:00 AM, Design, /]")
        .unwrap();
    app.wait_for(OPEN_LINK).unwrap();
    app.press(OPEN_LINK).unwrap();
    app.wait_until("the call", TIMEOUT, |screen| screen.opened_urls() == [CALL])
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
    app.press_key("escape").unwrap();
    app.wait_for_gone(OPEN_LINK, TIMEOUT).unwrap();

    // One that is not encrypted opens only after a yes.
    app.press("role:button[/^1:00 PM – 2:00 PM, Retro, /]")
        .unwrap();
    app.wait_for(OPEN_LINK).unwrap();
    for (answer, opened) in [("Cancel", &[CALL][..]), ("Open link", &[CALL, PLAIN])] {
        let asked = app.screen().dialogs().len();
        app.press(OPEN_LINK).unwrap();
        app.wait_until("a question", TIMEOUT, |screen| {
            screen.dialogs().len() > asked
        })
        .unwrap();
        assert_eq!(app.screen().opened_urls(), [CALL]);
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
        app.run_for(Duration::from_millis(100)).unwrap();
        assert_eq!(app.screen().opened_urls(), opened);
    }
}

#[test]
fn a_calendar_of_ones_own_takes_events_and_goes_with_them() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:button[New calendar]").unwrap();
    app.type_text("label:Calendar name", "Team").unwrap();
    app.press("role:button[Save calendar]").unwrap();
    app.wait_for("role:switch[Team]").unwrap();

    app.press(NEW).unwrap();
    app.type_text("label:Title", "Planning").unwrap();
    app.press("role:button[Calendar: Personal]").unwrap();
    app.press("role:menuitemradio[Team]").unwrap();
    app.wait_for("role:button[Calendar: Team]").unwrap();
    save(&mut app);
    let planning = "role:button[/^9:00 AM – 10:00 AM, Planning, Team, /]";
    app.wait_for(planning).unwrap();
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();

    app.press("role:button[Actions for Team]").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete calendar".to_owned()));
    app.press("Delete calendar…").unwrap();
    app.wait_for_gone("role:switch[Team]", TIMEOUT).unwrap();
    app.wait_for_gone(planning, TIMEOUT).unwrap();
    app.wait_for(REVIEW).unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let local = db
        .calendars()
        .unwrap()
        .into_iter()
        .filter(|calendar| calendar.kind == CalendarKind::Local)
        .count();
    assert_eq!(local, 1);
}

/// The cell of a day of January 2030 in the month.
fn cell(day: u8) -> String {
    let weekday = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ][usize::from(day % 7)];
    format!("role:button[New event on {weekday}, Jan {day}, 2030]")
}

/// Waits until the event `selector` is drawn on `day` of January 2030.
#[track_caller]
fn wait_on(app: &mut Headless, selector: &str, day: u8) {
    let day = cell(day);
    app.wait_until("the event on its day", TIMEOUT, |screen| {
        let layout = |selector: &str| screen.layout(selector).ok().flatten().map(|l| l.bounds);
        layout(selector)
            .zip(layout(&day))
            .is_some_and(|(event, day)| day.contains(&event.center()))
    })
    .unwrap();
}

#[test]
fn a_press_opens_an_events_card_and_the_next_one_closes_it() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();

    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    app.wait_for("Tuesday, Jan 1, 2030").unwrap();
    app.wait_for("10 minutes before").unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for_gone(EDIT, TIMEOUT).unwrap();

    // A press on free room only closes the card; the next makes an event.
    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    app.press(&cell(9)).unwrap();
    app.wait_for_gone(EDIT, TIMEOUT).unwrap();
    assert!(!has(&app, SAVE));
    // Nor does one that slides a little; a drag over days does.
    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    drag(&mut app, &cell(9), point(px(12.0), px(0.0)));
    app.wait_for_gone(EDIT, TIMEOUT).unwrap();
    assert!(!has(&app, SAVE));
    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    let by = between(&app, &cell(9), &cell(11));
    drag(&mut app, &cell(9), by);
    app.wait_for("Jan 9 – 11, 2030").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press(&cell(9)).unwrap();
    app.wait_for(SAVE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();

    // The card's keys act on its event.
    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    app.press_key("backspace").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(EDIT).unwrap();
    app.press_key("e").unwrap();
    app.wait_for("text:Edit event").unwrap();
}

#[test]
fn a_small_form_keeps_a_titled_event_when_clicked_away_from() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    // No title: nothing is made.
    app.press(&cell(9)).unwrap();
    app.wait_for(SAVE).unwrap();
    app.press(&cell(16)).unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();

    app.press(&cell(9)).unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Title", "Lunch").unwrap();
    app.press(&cell(16)).unwrap();
    app.wait_for("role:button[/^9:00 AM – 10:00 AM, Lunch, Personal, /]")
        .unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();

    // More options carries what is typed into the whole form.
    app.press(&cell(10)).unwrap();
    app.type_text("label:Title", "Dinner").unwrap();
    app.press("role:button[More options]").unwrap();
    app.wait_for("text:New event").unwrap();
    app.wait_for("label:Location").unwrap();
    // What was typed before it opened is not dropped unasked either.
    app.answer_dialogs_myself();
    app.press_key("escape").unwrap();
    app.wait_until("a question", TIMEOUT, |screen| !screen.dialogs().is_empty())
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    save(&mut app);
    app.wait_for("role:button[/^9:00 AM – 10:00 AM, Dinner, Personal, /]")
        .unwrap();
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].start.seconds, NEW_YEAR + 8 * DAY + 9 * HOUR);
}

#[test]
fn the_small_form_goes_from_where_it_was() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:tab[Day]").unwrap();
    let day = "id:calendar-day-2030-01-01";
    app.wait_for(day).unwrap();
    let title = "label:Title";
    let make = |app: &mut Headless| {
        app.press_at(day, point(px(200.0), px(10.0 * 48.0)))
            .unwrap();
        app.wait_for(title).unwrap();
        app.settle();
    };
    make(&mut app);
    let starts = |app: &Headless| {
        let text = app.screen().input_text("label:Starts").unwrap();
        text.map(str::to_owned)
    };
    let (place, start) = (bounds(&app, title), starts(&app));
    // Under its hour, not pushed over the sidebar.
    assert!(place.origin.x > px(100.0), "{place:?}");
    assert!(
        start.as_ref().is_some_and(|text| text.contains("10")),
        "{start:?}"
    );

    // A press elsewhere closes it: halfway out it is in its place still.
    app.pause_clock().unwrap();
    app.press_at(day, point(px(200.0), px(14.0 * 48.0)))
        .unwrap();
    app.run_for(Duration::from_millis(60)).unwrap();
    assert!(has(&app, title), "its exit is under way");
    let left = bounds(&app, title);
    assert!((left.origin.x - place.origin.x).0.abs() < 12.0, "{left:?}");
    assert!((left.origin.y - place.origin.y).0.abs() < 12.0, "{left:?}");
    assert_eq!(starts(&app), start);
    app.run_for(Duration::from_secs(1)).unwrap();
    assert!(!has(&app, title));

    // The day it points at goes: nothing of it is left to see.
    app.resume_clock().unwrap();
    make(&mut app);
    app.pause_clock().unwrap();
    app.press("role:button[Next]").unwrap();
    app.run_for(Duration::from_millis(60)).unwrap();
    assert!(!app.shows(title));
}

/// A day of the small month.
const FAR: &str = "role:button[Go to Saturday, Jan 19, 2030]";

#[test]
fn the_small_month_marks_the_day_gone_to() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:tab[Day]").unwrap();
    let mark = "id:calendar-chosen-day";
    let marks = |app: &mut Headless, day: &str| {
        let day = format!("role:button[Go to {day}, 2030]");
        app.wait_until("the mark on the day", TIMEOUT, |screen| {
            let frame = |selector: &str| screen.layout(selector).ok().flatten().map(|l| l.bounds);
            frame(mark).zip(frame(&day)).is_some_and(|(mark, day)| {
                let (mark, day) = (mark.center(), day.center());
                (mark.x - day.x).0.abs() < 1.0 && (mark.y - day.y).0.abs() < 1.0
            })
        })
        .unwrap();
    };
    marks(&mut app, "Tuesday, Jan 1");
    // Along the week, across weeks, and to a day of the next month.
    for day in ["Thursday, Jan 3", "Saturday, Jan 19", "Friday, Feb 1"] {
        app.press(&format!("role:button[Go to {day}, 2030]"))
            .unwrap();
        app.wait_for(&format!("text:{day}, 2030")).unwrap();
        marks(&mut app, day);
    }
    // A month without that day has no mark.
    let navigator = "id:calendar-navigator >> role:button[Next month]";
    app.press(navigator).unwrap();
    app.press(navigator).unwrap();
    app.wait_until("no mark", TIMEOUT, |screen| {
        !screen.matches(mark).unwrap_or(true)
    })
    .unwrap();
}

/// The surface of the view `selector` names.
fn tint(app: &Headless, selector: &str) -> Option<u32> {
    let style = app.screen().view_style(selector).unwrap();
    style.unwrap().background_color
}

#[test]
fn dragging_across_days_makes_one_event_of_them() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    // The small month takes events alone.
    let by = between(&app, &cell(8), FAR);
    let rest = tint(&app, &cell(19));
    app.drag_and_hold(&cell(8), by, DragOptions::default())
        .unwrap();
    assert_eq!(tint(&app, &cell(19)), rest);
    app.drop_held().unwrap();
    assert!(!has(&app, SAVE));
    let by = between(&app, &cell(8), &cell(10));
    drag(&mut app, &cell(8), by);
    app.wait_for(SAVE).unwrap();
    app.wait_for("Jan 8 – 10, 2030").unwrap();
    app.type_text("label:Title", "Trip").unwrap();
    save(&mut app);
    let trip = "role:button[All day, Trip, Personal, Jan 8 – 10, 2030]";
    app.wait_for(trip).unwrap();
    // One bar over its three days.
    assert_eq!(app.screen().count(trip), Ok(1));
    let (bar, day) = (bounds(&app, trip), bounds(&app, &cell(8)));
    assert!(bar.size.width > day.size.width * 2.8);

    // It is one bar over the hours too, and a drag there moves it a day.
    app.press(&cell(9)).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press("role:button[Open Wednesday, Jan 9, 2030]")
        .unwrap();
    app.press("role:tab[Week]").unwrap();
    app.wait_for("id:calendar-day-2030-01-09").unwrap();
    assert_eq!(app.screen().count(trip), Ok(1));
    let width = bounds(&app, "id:calendar-day-2030-01-09").size.width;
    drag(&mut app, trip, point(width, px(0.0)));
    app.wait_for("role:button[All day, Trip, Personal, Jan 9 – 11, 2030]")
        .unwrap();
    drop(app);
    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.start.seconds, NEW_YEAR + 8 * DAY);
    assert_eq!(event.end.seconds, NEW_YEAR + 11 * DAY);
}

#[test]
fn an_event_is_dragged_to_another_day_and_back_by_undo() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    let by = between(&app, REVIEW, &cell(17));
    drag(&mut app, REVIEW, by);
    app.wait_for("“Review” is now on Thursday, Jan 17, 2030, 9:00 AM – 10:00 AM")
        .unwrap();
    wait_on(&mut app, REVIEW, 17);
    app.press(UNDO).unwrap();
    wait_on(&mut app, REVIEW, 1);

    // The small month takes it to any day.
    let by = between(&app, REVIEW, FAR);
    let rest = tint(&app, &cell(19));
    app.drag_and_hold(REVIEW, by, DragOptions::default())
        .unwrap();
    assert_ne!(tint(&app, &cell(19)), rest);
    app.drop_held().unwrap();
    app.wait_for("“Review” is now on Saturday, Jan 19, 2030, 9:00 AM – 10:00 AM")
        .unwrap();
    drop(app);
    assert_eq!(
        stored(dir.path())[0].start.seconds,
        NEW_YEAR + 18 * DAY + 9 * HOUR
    );
}

#[test]
fn the_hours_move_and_stretch_events_and_make_new_ones() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    app.press("role:tab[Week]").unwrap();
    app.wait_for(REVIEW).unwrap();
    app.scroll("id:calendar-hours", px(384.0)).unwrap();

    // Two hours down and a day on, then its end an hour and a half later.
    let width = bounds(&app, "id:calendar-day-2030-01-01").size.width;
    drag(&mut app, REVIEW, point(width, px(96.0)));
    let moved = "role:button[/^11:00 AM – 12:00 PM, Review, Personal, /]";
    app.wait_for(moved).unwrap();
    drag(&mut app, "id:calendar-end", point(px(0.0), px(72.0)));
    let longer = "role:button[/^11:00 AM – 1:30 PM, Review, Personal, /]";
    app.wait_for(longer).unwrap();
    // The start never passes the end.
    drag(&mut app, "id:calendar-start", point(px(0.0), px(300.0)));
    let short = "role:button[/^1:15 PM – 1:30 PM, Review, Personal, /]";
    app.wait_for(short).unwrap();

    // Down from noon on the fourth, the middle of its column.
    drag(
        &mut app,
        "id:calendar-day-2030-01-04",
        point(px(0.0), px(72.0)),
    );
    app.wait_for(SAVE).unwrap();
    app.wait_for("12 – 1:30 PM").unwrap();
    app.type_text("label:Title", "Lunch").unwrap();
    save(&mut app);
    app.wait_for("role:button[/^12:00 PM – 1:30 PM, Lunch, Personal, /]")
        .unwrap();

    drop(app);
    let events = stored(dir.path());
    let review = events.iter().find(|e| e.summary == "Review").unwrap();
    assert_eq!(review.start.seconds, NEW_YEAR + DAY + 13 * HOUR + HOUR / 4);
}

/// Drags what `from` names by `by`, then presses `button` of the question
/// the app asks for it.
fn drag_answering(app: &mut Headless, from: &str, by: Point<Points>, button: &str) {
    let asked = app.screen().dialogs().len();
    drag(app, from, by);
    app.wait_until("a question", TIMEOUT, |screen| {
        screen.dialogs().len() > asked
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press(button.to_owned()))
        .unwrap();
}

#[test]
fn an_event_without_length_can_be_renamed_and_dragged() {
    let dir = tempdir().unwrap();
    {
        let mut db = database(dir.path());
        let calendar = personal(&mut db);
        let mut event = hour_long(calendar, "Deadline", 9);
        event.end = event.start.clone();
        db.insert_calendar_event(&event).unwrap();
    }
    let mut app = open(dir.path());
    let chip = "role:button[/Deadline/]";
    edit(&mut app, chip);
    app.type_text("label:Title", " for the report").unwrap();
    save(&mut app);
    app.wait_for(chip).unwrap();
    app.press("role:tab[Week]").unwrap();
    app.wait_for(chip).unwrap();
    app.scroll("id:calendar-hours", px(384.0)).unwrap();
    drag(&mut app, chip, point(px(0.0), px(96.0)));
    app.wait_for("role:button[/11:00 AM.*Deadline/]").unwrap();

    drop(app);
    let events = stored(dir.path());
    assert_ne!(events[0].summary, "Deadline");
    assert_eq!(events[0].start.seconds, NEW_YEAR + 11 * HOUR);
    assert_eq!(events[0].end, events[0].start);
}

#[test]
fn dragging_one_of_a_series_asks_whether_all_go() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Standup").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Every week").unwrap();
    save(&mut app);
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, Personal, /]";
    app.wait_until("five occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 5)
    })
    .unwrap();
    let second = format!("{standup} >> nth=1");
    let day = bounds(&app, &cell(8)).size.width;

    // Called off, it stays, and nothing of the drag does.
    app.answer_dialogs_myself();
    drag_answering(&mut app, &second, point(day, px(0.0)), "Cancel");
    wait_on(&mut app, &second, 8);
    turn(&mut app, "id:calendar-month", 0.0, 80.0);
    app.wait_for("role:header[February 2030]").unwrap();
    app.press_key("t").unwrap();
    wait_on(&mut app, &second, 8);

    drag_answering(&mut app, &second, point(day, px(0.0)), "This event");
    app.wait_for("This “Standup” is now on Wednesday, Jan 9, 2030, 9:00 AM – 10:00 AM")
        .unwrap();
    wait_on(&mut app, &second, 9);
    // On a day of its own it goes on alone, and nothing asks.
    let asked = app.screen().dialogs().len();
    drag(&mut app, &second, point(day, px(0.0)));
    wait_on(&mut app, &second, 10);
    assert_eq!(app.screen().dialogs().len(), asked);
    app.press(UNDO).unwrap();
    wait_on(&mut app, &second, 9);
    drag(&mut app, &second, point(-day, px(0.0)));
    wait_on(&mut app, &second, 8);
    app.press(&second).unwrap();
    app.press("role:button[Delete]").unwrap();
    app.press("role:menuitem[Delete this event]").unwrap();
    app.wait_until("the changed one gone", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 4)
    })
    .unwrap();

    drag_answering(&mut app, &second, point(day, px(0.0)), "All events");
    wait_on(&mut app, &format!("{standup} >> nth=0"), 2);
    drop(app);
    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.start.seconds, NEW_YEAR + DAY + 9 * HOUR);
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=WE"));
}

#[test]
fn a_crowded_day_lists_all_its_events() {
    let dir = tempdir().unwrap();
    let mut app = open_sized(dir.path(), 1200.0, 600.0);
    let titles = ["One", "Two", "Three", "Four", "Five", "Six"];
    let named = |title: &str| format!("role:button[/^9:00 AM – 10:00 AM, {title}, Personal, /]");
    for title in titles {
        create(&mut app, title);
    }
    // What a day has no room for, its last line counts.
    let left_out = |screen: &nsh_testing::Screen| {
        let shown = titles
            .iter()
            .filter(|title| screen.matches(&named(title)).unwrap_or(false))
            .count();
        (1..titles.len()).find(|left| screen.shows(&format!("+{left} more")) && shown + left == 6)
    };
    app.wait_until("a count of the others", TIMEOUT, |screen| {
        left_out(screen).is_some()
    })
    .unwrap();
    let left = left_out(app.screen()).unwrap();
    assert!(!app.screen().matches(&named("Six")).unwrap());

    app.press(&format!("role:button[{left} more on Tuesday, Jan 1, 2030]"))
        .unwrap();
    app.wait_for("role:header[Tuesday, Jan 1, 2030]").unwrap();
    app.press(&named("Six")).unwrap();
    app.wait_for(EDIT).unwrap();
}

/// Whether the view `selector` names was given the keyboard focus last.
fn focused(app: &Headless, selector: &str) -> bool {
    let Ok(Some(id)) = app.screen().press_target(selector) else {
        return false;
    };
    app.screen()
        .commands()
        .iter()
        .rfind(|(_, command)| matches!(command, Command::Focus))
        .is_some_and(|(target, _)| *target == id)
}

/// Goes on by Tab until `key` gives `selector` the focus: after how many.
fn tab_until(app: &mut Headless, key: &str, selector: &str) -> usize {
    for stops in 1..=80 {
        app.press_key("tab").unwrap();
        app.press_key(key).unwrap();
        if focused(app, selector) {
            return stops;
        }
    }
    panic!("{selector} never had the focus");
}

#[test]
fn the_arrows_go_from_day_to_day() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let day = |title: &str| format!("role:button[New event on {title}, 2030]");
    // The small month first, then the month's days: one stop each.
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    tab_until(&mut app, "pagedown", &day("Friday, Mar 1"));
    app.press_key("down").unwrap();
    assert!(focused(&app, &day("Friday, Mar 8")));
    app.press_key("right").unwrap();
    assert!(focused(&app, &day("Saturday, Mar 9")));
    app.press_key("home").unwrap();
    assert!(focused(&app, &day("Sunday, Mar 3")));

    // Past the month's end the month turns with the focus.
    for _ in 0..5 {
        app.press_key("down").unwrap();
    }
    app.wait_for("role:header[April 2030]").unwrap();
    assert!(focused(&app, &day("Sunday, Apr 7")));
    app.press_key("enter").unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Title", "Walk").unwrap();
    app.submit("label:Title").unwrap();
    app.wait_for("role:button[/^9:00 AM – 10:00 AM, Walk, Personal, /]")
        .unwrap();
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events[0].start.seconds, 1_901_782_800);
}

/// Turns a wheel by `dx` and `dy` points over what `selector` names, once
/// the touchpad has rested.
fn turn(app: &mut Headless, selector: &str, dx: f32, dy: f32) {
    app.run_for(Duration::from_millis(400)).unwrap();
    app.wheel(selector, point(px(dx), px(dy))).unwrap();
}

#[test]
fn a_wheel_turns_months_and_weeks_but_scrolls_the_hours() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let month = "id:calendar-month";
    turn(&mut app, month, 0.0, 80.0);
    app.wait_for("role:header[February 2030]").unwrap();
    turn(&mut app, month, 0.0, -80.0);
    app.wait_for("role:header[January 2030]").unwrap();
    turn(&mut app, month, -80.0, 0.0);
    app.wait_for("role:header[December 2029]").unwrap();
    app.press_key("t").unwrap();

    app.press_key("w").unwrap();
    let week = "role:header[Dec 30, 2029 – Jan 5, 2030]";
    let tuesday = "id:calendar-day-2030-01-01";
    app.wait_for(tuesday).unwrap();
    let before = bounds(&app, tuesday).origin.y;
    turn(&mut app, "id:calendar-hours", 0.0, 96.0);
    assert!(has(&app, week));
    assert!(bounds(&app, tuesday).origin.y < before);
    turn(&mut app, "id:calendar-hours", 80.0, 0.0);
    app.wait_for("role:header[Jan 6 – 12, 2030]").unwrap();
    turn(&mut app, "id:calendar-hours", -80.0, 0.0);
    app.wait_for(week).unwrap();
}

#[test]
fn a_view_changed_during_a_drag_keeps_nothing_of_it() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    let by = between(&app, REVIEW, &cell(9));
    app.drag_and_hold(REVIEW, by, DragOptions::default())
        .unwrap();
    app.press_key("a").unwrap();
    app.wait_for_gone("id:calendar-month", TIMEOUT).unwrap();
    app.press_key("escape").unwrap();
    // The wheel waits for a drag; none is left to wait for.
    app.press_key("m").unwrap();
    app.wait_for("id:calendar-month").unwrap();
    turn(&mut app, "id:calendar-month", 0.0, 80.0);
    app.wait_for("role:header[February 2030]").unwrap();
    app.press_key("t").unwrap();
    wait_on(&mut app, REVIEW, 1);

    app.drag_and_hold(REVIEW, by, DragOptions::default())
        .unwrap();
    let place = |name: &str| format!("role:tablist[Places] >> role:tab[{name}]");
    app.press(&place("Mail")).unwrap();
    app.wait_for_gone("id:calendar-month", TIMEOUT).unwrap();
    app.press(&place("Calendar")).unwrap();
    app.wait_for(REVIEW).unwrap();
    turn(&mut app, "id:calendar-month", 0.0, 80.0);
    app.wait_for("role:header[February 2030]").unwrap();
}

#[test]
fn a_wheel_never_takes_a_new_event_away() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(&cell(9)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    turn(&mut app, "id:calendar-month", 0.0, 80.0);
    assert!(has(&app, "role:header[January 2030]"));
    app.submit("label:Title").unwrap();
    wait_on(&mut app, REVIEW, 9);
}

#[test]
fn a_drag_moves_only_what_it_took_hold_of() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let mail = invitations(&mut db, "Work mail", None);
    db.insert_calendar_event(&hour_long(mail, "Kickoff", 24 + 9))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    let day = bounds(&app, &cell(8)).size.width;
    for view in ["Month", "Week"] {
        app.press(&format!("role:tab[{view}]")).unwrap();
        app.wait_for(REVIEW).unwrap();
        // A press held this one, which the next drag is not about.
        app.press(REVIEW).unwrap();
        app.wait_for(EDIT).unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone(EDIT, TIMEOUT).unwrap();
        drag(&mut app, "role:button[/, Kickoff, /]", point(day, px(0.0)));
    }
    app.press("role:tab[Month]").unwrap();
    let number = "role:button[Open Wednesday, Jan 9, 2030]";
    app.wait_for(number).unwrap();
    drag(&mut app, number, point(day, px(0.0)));
    assert!(!has(&app, SAVE));
    // Saved after anything the drags could have changed.
    create(&mut app, "Later");
    assert!(!has(&app, UNDO));
    drop(app);
    let events = stored(dir.path());
    let review = events.iter().find(|e| e.summary == "Review").unwrap();
    assert_eq!(review.start.seconds, NEW_YEAR + 9 * HOUR);
}

#[test]
fn a_drop_lands_only_on_what_is_in_sight() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let midnight = |day: i64| EventTime {
        all_day: true,
        ..at(24 * day)
    };
    for number in 1..=12 {
        db.insert_calendar_event(&CalendarEvent {
            start: midnight(0),
            end: midnight(1),
            ..hour_long(own, &format!("Day {number}"), 0)
        })
        .unwrap();
    }
    db.insert_calendar_event(&hour_long(own, "Review", 9))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.press("role:tab[Week]").unwrap();
    app.wait_for(REVIEW).unwrap();
    let hours = bounds(&app, "id:calendar-hours").origin.y;
    // Eight in the morning first: a drag near an edge scrolls them too.
    let from_eight = |app: &mut Headless| {
        let shown = hours - bounds(app, "id:calendar-day-2030-01-01").origin.y;
        app.scroll("id:calendar-hours", px(384.0) - shown).unwrap();
    };

    // The hours before are scrolled away under the headings.
    for over in ["role:button[Tuesday, Jan 1, 2030]", "role:tab[Week]"] {
        from_eight(&mut app);
        let by = between(&app, REVIEW, over);
        drag(&mut app, REVIEW, by);
        app.run_for(Duration::from_millis(300)).unwrap();
        assert!(!has(&app, UNDO), "{over}");
    }
    // The band has more lines than it shows, which are not over the hours.
    from_eight(&mut app);
    let by = hours + px(84.0) - center(&app, REVIEW).y;
    drag(&mut app, REVIEW, point(px(0.0), by));
    app.wait_for("role:button[/^9:15 AM – 10:15 AM, Review, /]")
        .unwrap();
}

#[test]
fn the_keyboard_goes_into_a_card_and_comes_back() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let day = |title: &str| format!("role:button[New event on {title}, 2030]");
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    tab_until(&mut app, "pagedown", &day("Friday, Mar 1"));
    app.press_key("enter").unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    app.submit("label:Title").unwrap();
    app.wait_for(REVIEW).unwrap();
    // Back on the day it came from, whose arrows go on from there.
    app.press_key("right").unwrap();
    assert!(focused(&app, &day("Saturday, Mar 2")));
    // Away from the days the arrows are the page's again.
    app.press_key("w").unwrap();
    app.wait_for("role:header[Feb 24 – Mar 2, 2030]").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("role:header[Mar 3 – 9, 2030]").unwrap();
    app.press_key("left").unwrap();
    app.press_key("m").unwrap();
    app.wait_for(REVIEW).unwrap();
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Tuesday, Apr 2, 2030]",
    );
    tab_until(&mut app, "pagedown", &day("Thursday, May 2"));
    for _ in 0..2 {
        app.press_key("pageup").unwrap();
    }
    assert!(focused(&app, &day("Saturday, Mar 2")));

    app.press_key("tab").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for(EDIT).unwrap();
    assert!(focused(&app, EDIT));
    app.press_key("escape").unwrap();
    app.wait_for_gone(EDIT, TIMEOUT).unwrap();
    assert!(focused(&app, REVIEW));
    app.press_key("enter").unwrap();
    app.wait_for(EDIT).unwrap();
    app.press_key("e").unwrap();
    app.wait_for("text:Edit event").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for(EDIT).unwrap();
}

#[test]
fn the_keyboard_skips_the_weekends_that_do_not_show() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:button[View options]").unwrap();
    app.press("role:menuitemcheckbox[Show weekends]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(&cell(5), TIMEOUT).unwrap();
    // The small month has them all. From one of them the month's days are
    // still reached, at the Friday before.
    let far = |title: &str| format!("role:button[Go to {title}, 2030]");
    tab_until(&mut app, "pagedown", &far("Friday, Feb 1"));
    app.press_key("right").unwrap();
    assert!(focused(&app, &far("Saturday, Feb 2")));
    app.press_key("pageup").unwrap();
    app.press_key("end").unwrap();
    assert!(focused(&app, &far("Saturday, Jan 5")));
    let day = |title: &str| format!("role:button[New event on {title}, 2030]");
    tab_until(&mut app, "pagedown", &day("Monday, Feb 4"));
    app.press_key("end").unwrap();
    assert!(focused(&app, &day("Friday, Feb 8")));
    app.press_key("home").unwrap();
    assert!(focused(&app, &day("Monday, Feb 4")));
    app.press_key("left").unwrap();
    assert!(focused(&app, &day("Friday, Feb 1")));
    app.press_key("enter").unwrap();
    app.wait_for(SAVE).unwrap();
    app.wait_for("text:Friday, Feb 1, 2030").unwrap();
}

#[test]
fn an_edit_ends_the_offer_to_undo_a_move() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    let by = between(&app, REVIEW, &cell(17));
    drag(&mut app, REVIEW, by);
    app.wait_for(UNDO).unwrap();
    wait_on(&mut app, REVIEW, 17);
    edit(&mut app, REVIEW);
    app.type_text("label:Description", "Bring the plan.")
        .unwrap();
    save(&mut app);
    app.run_for(Duration::from_millis(300)).unwrap();
    assert!(!has(&app, UNDO));
}

#[test]
fn an_open_card_follows_its_event() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.press("role:tab[Week]").unwrap();
    app.wait_for(REVIEW).unwrap();
    drag(&mut app, REVIEW, point(px(0.0), px(96.0)));
    let moved = "role:button[/^11:00 AM – 12:00 PM, Review, /]";
    app.wait_for(moved).unwrap();
    app.press(moved).unwrap();
    app.wait_for("text:11:00 AM – 12:00 PM").unwrap();
    app.press_key("Meta+z").unwrap();
    app.wait_for("text:9:00 AM – 10:00 AM").unwrap();
    assert!(has(&app, EDIT));
}

#[test]
fn a_typed_title_outlasts_page_keys_and_the_calendar() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(&cell(9)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    // With the focus on a switch, letters are not typed.
    app.press("role:switch[All day]").unwrap();
    app.press("role:switch[All day]").unwrap();
    for key in ["d", "t", "n", "right"] {
        app.press_key(key).unwrap();
    }
    assert!(has(&app, SAVE));
    assert!(has(&app, "role:header[January 2030]"));

    app.press_key("Meta+k").unwrap();
    app.type_text("text:Type a command", "Contacts").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for_gone("id:calendar-month", TIMEOUT).unwrap();
    app.press("role:tablist[Places] >> role:tab[Calendar]")
        .unwrap();
    app.wait_for(REVIEW).unwrap();
    wait_on(&mut app, REVIEW, 9);
}

#[test]
fn saving_the_form_keeps_what_changed_under_it() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    edit(&mut app, REVIEW);
    // A sync moves the event and adds its room while the form is open.
    let mut synced = stored(dir.path()).remove(0);
    synced.start.seconds += 3_600;
    synced.end.seconds += 3_600;
    synced.location = Some("Room 4".to_owned());
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    app.type_text("label:Title", " notes").unwrap();
    save(&mut app);

    let saved = stored(dir.path()).remove(0);
    assert!(saved.summary.contains("notes"), "{}", saved.summary);
    assert_eq!(saved.location.as_deref(), Some("Room 4"));
    assert_eq!(saved.start.seconds, synced.start.seconds);
    assert_eq!(saved.end.seconds, synced.end.seconds);
}

/// A weekly Tuesday standup, stored before the app opens.
fn weekly_standup(dir: &Path) {
    let mut db = database(dir);
    let own = personal(&mut db);
    db.insert_calendar_event(&series(own, "Standup", 9, "FREQ=WEEKLY;BYDAY=TU"))
        .unwrap();
}

/// What a sync changes about the instance of `week`: its room, an hour later.
fn moved_to_a_room(week: i64) -> EventOverride {
    let usual = week * 7 * 24 + 9;
    EventOverride {
        transparent: None,
        recurrence_id: at(usual),
        start: Some(at(usual + 1)),
        end: Some(at(usual + 2)),
        summary: None,
        location: Some("Room 4".to_owned()),
        description: None,
        reminders: None,
        cancelled: false,
        attendees: Vec::new(),
        replace_attendees: false,
        inherit_answers: false,
        invited_addresses: Vec::new(),
        message: None,
    }
}

#[test]
fn saving_one_of_a_series_keeps_what_changed_under_it() {
    let dir = tempdir().unwrap();
    weekly_standup(dir.path());
    let mut app = open(dir.path());
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, /]";
    app.wait_for(&format!("{standup} >> nth=1")).unwrap();
    edit(&mut app, &format!("{standup} >> nth=1"));
    app.wait_for("role:button[Edit: This event]").unwrap();
    let mut synced = stored(dir.path()).remove(0);
    synced.overrides.push(moved_to_a_room(1));
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    app.type_text("label:Title", " notes").unwrap();
    save(&mut app);

    let saved = stored(dir.path()).remove(0);
    let [change] = saved.overrides.as_slice() else {
        panic!("{:?}", saved.overrides);
    };
    assert_eq!(change.summary.as_deref(), Some("Standup notes"));
    assert_eq!(change.location.as_deref(), Some("Room 4"));
    assert_eq!(change.start, synced.overrides[0].start);
    assert_eq!(change.end, synced.overrides[0].end);
}

#[test]
fn saving_one_of_a_series_that_was_removed_does_not_bring_it_back() {
    let dir = tempdir().unwrap();
    weekly_standup(dir.path());
    let mut app = open(dir.path());
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, /]";
    app.wait_for(&format!("{standup} >> nth=1")).unwrap();
    edit(&mut app, &format!("{standup} >> nth=1"));
    let mut synced = stored(dir.path()).remove(0);
    synced.exdates.push(at(7 * 24 + 9));
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    app.type_text("label:Title", " notes").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("The event no longer exists.").unwrap();
    let saved = stored(dir.path()).remove(0);
    assert!(saved.overrides.is_empty(), "{:?}", saved.overrides);
}

#[test]
fn an_end_set_alone_is_saved_as_set() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    edit(&mut app, REVIEW);
    // A sync moves the event an hour later while the form is open.
    let mut synced = stored(dir.path()).remove(0);
    synced.start.seconds += HOUR;
    synced.end.seconds += HOUR;
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());
    let end_at = |app: &mut Headless, time: &str| {
        app.press("label:Ends").unwrap();
        app.wait_for("label:Time").unwrap();
        app.type_text("label:Time", time).unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone("label:Time", TIMEOUT).unwrap();
    };

    // Before the start it has now: no other end is made up for it.
    end_at(&mut app, "0930");
    app.press(SAVE).unwrap();
    app.wait_for("The event must end after it starts.").unwrap();
    assert_eq!(stored(dir.path())[0].end, synced.end);

    end_at(&mut app, "1100");
    save(&mut app);

    let saved = stored(dir.path()).remove(0);
    assert_eq!(saved.start.seconds, synced.start.seconds);
    assert_eq!(saved.end.seconds, at(11).seconds);
}

#[test]
fn saving_one_of_a_series_whose_times_moved_asks_to_open_it_again() {
    let dir = tempdir().unwrap();
    weekly_standup(dir.path());
    let mut app = open(dir.path());
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, /]";
    app.wait_for(&format!("{standup} >> nth=1")).unwrap();
    edit(&mut app, &format!("{standup} >> nth=1"));
    let mut synced = stored(dir.path()).remove(0);
    synced.start.seconds += HOUR;
    synced.end.seconds += HOUR;
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    app.type_text("label:Title", " notes").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("This occurrence is no longer at that time. Open it again.")
        .unwrap();

    assert_eq!(
        app.screen().input_text("label:Title").unwrap(),
        Some("Standup notes")
    );
    let saved = stored(dir.path()).remove(0);
    assert!(saved.overrides.is_empty(), "{:?}", saved.overrides);
}

#[test]
fn undoing_a_deletion_from_the_form_brings_back_the_event_as_it_was() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    edit(&mut app, REVIEW);
    let mut synced = stored(dir.path()).remove(0);
    synced.location = Some("Room 4".to_owned());
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    app.press("role:button[Delete]").unwrap();
    app.wait_for(UNDO).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for("role:button[/^9:00 AM – 10:00 AM, Review, /]")
        .unwrap();

    assert_eq!(stored(dir.path())[0].location.as_deref(), Some("Room 4"));
}

#[test]
fn a_move_keeps_what_changed_while_its_question_stood() {
    for scope in ["This event", "All events"] {
        let dir = tempdir().unwrap();
        weekly_standup(dir.path());
        let mut app = open(dir.path());
        let second = "role:button[/^9:00 AM – 10:00 AM, Standup, /] >> nth=1";
        app.wait_for(second).unwrap();
        let day = bounds(&app, &cell(8)).size.width;
        app.answer_dialogs_myself();
        drag(&mut app, second, point(day, px(0.0)));
        app.wait_until("a question", TIMEOUT, |screen| !screen.dialogs().is_empty())
            .unwrap();

        // A sync changes the instance, and the series, under the question.
        let mut synced = stored(dir.path()).remove(0);
        synced.description = Some("Bring notes.".to_owned());
        synced.overrides.push(moved_to_a_room(1));
        assert!(database(dir.path()).update_calendar_event(&synced).unwrap());
        app.answer_dialog(DialogAnswer::Press(scope.to_owned()))
            .unwrap();
        app.wait_until("the move saved", TIMEOUT, |_| {
            let saved = stored(dir.path()).remove(0);
            saved.recurrence.as_deref() == Some("FREQ=WEEKLY;BYDAY=WE")
                || saved.overrides[0]
                    .start
                    .as_ref()
                    .is_some_and(|start| start.seconds == at(8 * 24 + 9).seconds)
        })
        .unwrap();

        let saved = stored(dir.path()).remove(0);
        assert_eq!(
            saved.description.as_deref(),
            Some("Bring notes."),
            "{scope}"
        );
        let [change] = saved.overrides.as_slice() else {
            panic!("{scope}: {:?}", saved.overrides);
        };
        assert_eq!(change.location.as_deref(), Some("Room 4"), "{scope}");
    }
}

#[test]
fn a_changed_one_dragged_keeps_what_changed_since_it_was_shown() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    db.insert_calendar_event(&CalendarEvent {
        overrides: vec![moved_to_a_room(1)],
        ..series(own, "Standup", 9, "FREQ=WEEKLY;BYDAY=TU")
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let changed = "role:button[/^10:00 AM – 11:00 AM, Standup, /]";
    app.wait_for(changed).unwrap();
    let day = bounds(&app, &cell(8)).size.width;
    // A sync changes its room; the calendar still shows the old copy.
    let mut synced = stored(dir.path()).remove(0);
    synced.overrides[0].location = Some("Room 5".to_owned());
    assert!(database(dir.path()).update_calendar_event(&synced).unwrap());

    drag(&mut app, changed, point(day, px(0.0)));
    app.wait_for("This “Standup” is now on Wednesday, Jan 9, 2030, 10:00 AM – 11:00 AM")
        .unwrap();

    let saved = stored(dir.path()).remove(0);
    let [change] = saved.overrides.as_slice() else {
        panic!("{:?}", saved.overrides);
    };
    assert_eq!(
        change.start.as_ref().map(|start| start.seconds),
        Some(at(8 * 24 + 10).seconds)
    );
    assert_eq!(change.location.as_deref(), Some("Room 5"));
}

#[test]
fn a_new_event_that_cannot_be_saved_is_not_lost() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(&cell(9)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", &"x".repeat(201)).unwrap();
    app.submit("label:Title").unwrap();
    // The whole form has it, to be put right.
    app.wait_for("label:Location").unwrap();
    app.wait_for("The event title is too long.").unwrap();
    app.wait_for_gone("role:button[More options]", TIMEOUT)
        .unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();
    wait_on(&mut app, REVIEW, 9);

    // With another form open by then, it comes after that one.
    app.press(&cell(10)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", &"y".repeat(201)).unwrap();
    app.press_key("Meta+k").unwrap();
    app.type_text("text:Type a command", "New event").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("label:Location").unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    assert!(!app.shows("The event title is too long."));
    app.press_key("escape").unwrap();
    app.wait_for("The event title is too long.").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Retro").unwrap();
    save(&mut app);
    let retro = "role:button[/^9:00 AM – 10:00 AM, Retro, Personal, /]";
    app.wait_for(retro).unwrap();
    wait_on(&mut app, retro, 10);
}

#[test]
fn an_open_menu_keeps_the_calendar_still() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:button[View options]").unwrap();
    app.wait_for("role:menuitemcheckbox[Show weekends]")
        .unwrap();
    for key in ["d", "right"] {
        app.press_key(key).unwrap();
    }
    turn(&mut app, "id:calendar-month", 0.0, 80.0);
    assert!(has(&app, "role:header[January 2030]"));
    assert!(has(&app, "id:calendar-month"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitemcheckbox[Show weekends]", TIMEOUT)
        .unwrap();

    // The press that closes one makes no event.
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    app.right_click(REVIEW).unwrap();
    app.wait_for("role:menuitem[Delete]").unwrap();
    app.press(&cell(16)).unwrap();
    app.wait_for_gone("role:menuitem[Delete]", TIMEOUT).unwrap();
    assert!(!has(&app, SAVE));

    // Nor do the days go on under one.
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    tab_until(
        &mut app,
        "pagedown",
        "role:button[New event on Friday, Mar 1, 2030]",
    );
    app.press("role:button[View options]").unwrap();
    app.wait_for("role:menuitemcheckbox[Show weekends]")
        .unwrap();
    app.press_key("right").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitemcheckbox[Show weekends]", TIMEOUT)
        .unwrap();
    app.press("role:tab[Day]").unwrap();
    app.wait_for("role:header[Friday, Mar 1, 2030]").unwrap();
}

#[test]
fn an_event_over_midnight_keeps_its_ends() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    db.insert_calendar_event(&CalendarEvent {
        end: at(25),
        ..hour_long(own, "Shift", 23)
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.press("role:tab[Week]").unwrap();
    let shift = "role:button[/^11:00 PM – 1:00 AM, Shift, /]";
    app.wait_until("both days", TIMEOUT, |screen| {
        screen.count(shift).is_ok_and(|count| count == 2)
    })
    .unwrap();
    app.scroll("id:calendar-hours", px(600.0)).unwrap();
    // On one day now, its end is there to be dragged.
    drag(
        &mut app,
        &format!("{shift} >> nth=0"),
        point(px(0.0), px(-96.0)),
    );
    app.wait_for("role:button[/^9:00 PM – 11:00 PM, Shift, /]")
        .unwrap();
    drag(&mut app, "id:calendar-end", point(px(0.0), px(-48.0)));
    app.wait_for("role:button[/^9:00 PM – 10:00 PM, Shift, /]")
        .unwrap();

    // Late hours that become whole days take the day they start on.
    app.press_at(
        "id:calendar-day-2030-01-03",
        point(px(10.0), px(23.0 * 48.0 + 40.0)),
    )
    .unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    save(&mut app);
    app.wait_for("role:button[All day, Holiday, Personal, Thursday, Jan 3, 2030]")
        .unwrap();
}

#[test]
fn new_events_are_as_long_as_drawn_where_the_clocks_change() {
    let dir = tempdir().unwrap();
    let mut app = start_in(dir.path(), 1200.0, 800.0, "America/New_York");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app.press_key("y").unwrap();
    app.wait_for("role:header[2029]").unwrap();
    app.press_key("right").unwrap();

    // From noon up to half past midnight: an hour of it comes twice.
    app.press("role:button[Sunday, Nov 3, 2030]").unwrap();
    let autumn = "id:calendar-day-2030-11-03";
    app.wait_for(autumn).unwrap();
    app.settle();
    app.scroll("id:calendar-hours", px(-600.0)).unwrap();
    drag(&mut app, autumn, point(px(0.0), px(-11.5 * 48.0)));
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Title", "Walk").unwrap();
    save(&mut app);
    app.wait_for("role:button[/^12:30 AM – 12:00 PM, Walk, /]")
        .unwrap();

    // At an hour the day leaves out.
    app.press_key("y").unwrap();
    app.press("role:button[Sunday, Mar 10, 2030]").unwrap();
    let spring = "id:calendar-day-2030-03-10";
    app.wait_for(spring).unwrap();
    app.press_at(spring, point(px(10.0), px(2.0 * 48.0 + 4.0)))
        .unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Title", "Run").unwrap();
    save(&mut app);
    app.wait_for("role:button[/^3:00 AM – 4:00 AM, Run, /]")
        .unwrap();
    drop(app);
    let events = stored(dir.path());
    let walk = events.iter().find(|e| e.summary == "Walk").unwrap();
    assert_eq!(walk.end.seconds - walk.start.seconds, 25 * HOUR / 2);
}

/// A series of an hour each, by `rule` from `hour` hours after New Year.
fn series(calendar: CalendarId, summary: &str, hour: i64, rule: &str) -> CalendarEvent {
    CalendarEvent {
        recurrence: Some(rule.to_owned()),
        ..hour_long(calendar, summary, hour)
    }
}

#[test]
fn event_zone_in_the_card_follows_a_moved_occurrence_and_names_both_dates() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    let calendar = invitations(&mut db, "Shared", None);
    let new_york = |hour| EventTime {
        zone: EventZone::Named("America/New_York".to_owned()),
        ..at(hour)
    };
    db.insert_calendar_event(&CalendarEvent {
        start: new_york(4),
        end: new_york(5),
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: new_york(28),
            start: Some(EventTime {
                zone: EventZone::Named("Asia/Tokyo".to_owned()),
                ..at(24 + 9)
            }),
            end: None,
            summary: Some("Tokyo call".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        }],
        ..series(calendar, "New York call", 4, "FREQ=DAILY;COUNT=2")
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let first = "role:button[/^4:00 AM – 5:00 AM, New York call, Shared, /]";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    app.wait_for(
        "America/New_York · Monday, Dec 31, 2029, 11:00 PM – Tuesday, Jan 1, 2030, 12:00 AM",
    )
    .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:button[Use as template]", TIMEOUT)
        .unwrap();
    app.press("role:button[/^9:00 AM – 10:00 AM, Tokyo call, Shared, /]")
        .unwrap();
    app.wait_for("Asia/Tokyo · Wednesday, Jan 2, 2030, 6:00 PM – 7:00 PM")
        .unwrap();
    assert!(!says(&app, "America/New_York ·"));
}

#[test]
fn event_zone_in_the_card_distinguishes_the_two_occurrences_of_a_repeated_hour() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let day = 306 * DAY;
    let time = |hour| EventTime {
        seconds: NEW_YEAR + day + hour * HOUR + 1800,
        zone: EventZone::Named("America/New_York".to_owned()),
        all_day: false,
    };
    db.insert_calendar_event(&CalendarEvent {
        start: time(5),
        end: time(6),
        ..hour_long(calendar, "Overnight shift", 0)
    })
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs((NEW_YEAR + day).unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/^5:30 AM – 6:30 AM, Overnight shift, Personal, /]";
    app.wait_for(event).unwrap();
    app.press(event).unwrap();
    app.wait_for(
        "America/New_York · Sunday, Nov 3, 2030, 1:30 AM (UTC-04:00) – 1:30 AM (UTC-05:00)",
    )
    .unwrap();
}

#[test]
fn a_series_dragged_to_whole_days_takes_its_changed_ones_along() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let week = 7 * 24;
    db.insert_calendar_event(&CalendarEvent {
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(week + 9),
            start: Some(at(week + 9)),
            end: Some(at(week + 10)),
            summary: Some("Retro".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        }],
        ..series(own, "Standup", 9, "FREQ=WEEKLY;BYDAY=TU")
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.press("role:tab[Week]").unwrap();
    let standup = "role:button[/^9:00 AM – 10:00 AM, Standup, /]";
    app.wait_for(standup).unwrap();
    app.answer_dialogs_myself();
    let up = center(&app, "id:calendar-whole-days").y - center(&app, standup).y;
    drag_answering(&mut app, standup, point(px(0.0), up), "All events");
    app.wait_for("role:button[All day, Standup, Personal, Tuesday, Jan 1, 2030]")
        .unwrap();
    app.press_key("right").unwrap();
    app.wait_for("role:button[All day, Retro, Personal, Tuesday, Jan 8, 2030]")
        .unwrap();
}

#[test]
fn one_of_a_series_that_cannot_follow_goes_alone() {
    // No day of the month is both the rule's and the one it goes to.
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    db.insert_calendar_event(&series(
        own,
        "Rent",
        29 * 24 + 9,
        "FREQ=MONTHLY;BYMONTHDAY=30",
    ))
    .unwrap();
    db.insert_calendar_event(&series(own, "Pay", 9, "FREQ=MONTHLY;BYMONTHDAY=1"))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.answer_dialogs_myself();
    let pay = "role:button[/, Pay, Personal, Tuesday, Jan 1, 2030/]";
    app.wait_for(pay).unwrap();
    let day = bounds(&app, &cell(8)).size.width;
    drag(&mut app, pay, point(-day, px(0.0)));
    app.wait_for("This “Pay” is now on Monday, Dec 31, 2029, 9:00 AM – 10:00 AM")
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
    for month in ["February", "March", "April"] {
        app.press_key("right").unwrap();
        app.wait_for(&format!("role:header[{month} 2030]")).unwrap();
    }
    let rent = "role:button[/, Rent, Personal, Tuesday, Apr 30, 2030/]";
    app.wait_for(rent).unwrap();
    drag(&mut app, rent, point(day, px(0.0)));
    app.wait_for("This “Rent” is now on Wednesday, May 1, 2030, 9:00 AM – 10:00 AM")
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
    drop(app);

    // The rule names its Mondays by New York's clocks, where it is still
    // the evening before.
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let evening = |hour: i64| EventTime {
        zone: EventZone::Named("America/New_York".to_owned()),
        ..at(7 * 24 + hour)
    };
    db.insert_calendar_event(&CalendarEvent {
        start: evening(2),
        end: evening(3),
        ..series(own, "Call", 0, "FREQ=WEEKLY;BYDAY=MO")
    })
    .unwrap();
    // It reads as weekly here too, an hour later in New York's winter.
    let summer = |hour: i64| EventTime {
        zone: EventZone::Named("America/New_York".to_owned()),
        ..at(-183 * 24 + hour)
    };
    db.insert_calendar_event(&CalendarEvent {
        start: summer(13),
        end: summer(14),
        ..series(own, "Sync", 0, "FREQ=WEEKLY;BYDAY=MO")
    })
    .unwrap();
    drop(db);
    let mut app = start_in(dir.path(), 1200.0, 800.0, "Asia/Shanghai");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let call = "role:button[10:00 AM – 11:00 AM, Call, Personal, Tuesday, Jan 8, 2030]";
    app.wait_for(call).unwrap();
    app.answer_dialogs_myself();
    drag(&mut app, call, point(day, px(0.0)));
    app.wait_for("This “Call” is now on Wednesday, Jan 9, 2030, 10:00 AM – 11:00 AM")
        .unwrap();
    app.press("role:tab[Day]").unwrap();
    for _ in 0..6 {
        app.press_key("right").unwrap();
    }
    let sync = "role:button[10:00 PM – 11:00 PM, Sync, Personal, Monday, Jan 7, 2030]";
    app.wait_for(sync).unwrap();
    app.scroll("id:calendar-hours", px(400.0)).unwrap();
    drag(&mut app, sync, point(px(0.0), px(-48.0)));
    app.wait_for("This “Sync” is now on Monday, Jan 7, 2030, 9:00 PM – 10:00 PM")
        .unwrap();
    app.wait_for("role:button[9:00 PM – 10:00 PM, Sync, Personal, Monday, Jan 7, 2030]")
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
}

#[test]
fn a_series_of_another_zone_keeps_its_days_through_an_edit() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    // Monday evening in New York, Tuesday morning in Shanghai.
    let evening = |hour: i64| EventTime {
        zone: EventZone::Named("America/New_York".to_owned()),
        ..at(7 * 24 + hour)
    };
    db.insert_calendar_event(&CalendarEvent {
        start: evening(2),
        end: evening(3),
        ..series(own, "Call", 0, "FREQ=WEEKLY;BYDAY=MO")
    })
    .unwrap();
    drop(db);
    let mut app = start_in(dir.path(), 1200.0, 800.0, "Asia/Shanghai");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let call = "role:button[10:00 AM – 11:00 AM, Call, Personal, Tuesday, Jan 8, 2030]";
    app.wait_for(call).unwrap();
    edit(&mut app, call);
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("role:button[Edit: All events]").unwrap();
    app.press("label:Ends").unwrap();
    app.wait_for("label:Time").unwrap();
    app.type_text("label:Time", "1130").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Time", TIMEOUT).unwrap();
    save(&mut app);
    for day in [8, 15] {
        app.wait_for(&format!(
            "role:button[10:00 AM – 11:30 AM, Call, Personal, Tuesday, Jan {day}, 2030]"
        ))
        .unwrap();
    }
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.start, evening(2));
    assert_eq!(event.end.zone, evening(3).zone);
    assert_eq!(event.end.seconds, evening(3).seconds + HOUR / 2);
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO"));
}

/// Both local Monday starts fall on a different weekday in UTC.
fn rename_floating_shift(zone: &str, days: &str) {
    let (start, end, time) = match zone {
        "GMT+05:30" => ("003000", "013000", "12:30 AM"),
        "GMT-03:30" => ("220000", "230000", "10:00 PM"),
        _ => panic!("unexpected test zone"),
    };
    let dir = tempdir().unwrap();
    let file = dir.path().join("shifts.ics");
    let rule = format!("FREQ=WEEKLY;BYDAY={days};COUNT=3");
    std::fs::write(
        &file,
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:shift@example.org\r\n\
         SUMMARY:Desk duty\r\nDTSTART:20300107T{start}\r\nDTEND:20300107T{end}\r\n\
         RRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
    )
    .unwrap();
    let mut cfg = config(dir.path(), 1200.0, 800.0, zone);
    cfg.clock =
        Clock::manual(UNIX_EPOCH + Duration::from_secs((NEW_YEAR + 12 * HOUR).unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:button[Actions for Personal]").unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Actions for Personal]").unwrap();
    app.press("Import .ics file…").unwrap();
    app.wait_until("weekly shift", TIMEOUT, |s| !s.dialogs().is_empty())
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import new events".into()))
        .unwrap();
    app.wait_for("Imported 1 event").unwrap();
    let original = stored(dir.path()).pop().unwrap();
    assert_eq!(original.start.zone, EventZone::Floating);
    assert_eq!(original.recurrence.as_deref(), Some(rule.as_str()));
    edit(
        &mut app,
        &format!("role:button[/^{time} .*Desk duty, Personal, Monday, Jan 7, 2030/]"),
    );
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("role:button[Edit: All events]").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Reception").unwrap();
    app.wait_for("Upcoming starts · local time").unwrap();
    let preview = app.screen().texts().join("\n");
    save(&mut app);
    drop(app);
    let event = database(dir.path())
        .calendar_event(original.id)
        .unwrap()
        .unwrap();
    assert_eq!(event.summary, "Reception");
    assert_eq!(event.start, original.start);
    assert_eq!(event.end, original.end);
    assert_eq!(event.recurrence, original.recurrence, "{zone}\n{preview}");
    let dates = if days == "MO" {
        ["Monday, Jan 7", "Monday, Jan 14", "Monday, Jan 21"]
    } else {
        ["Monday, Jan 7", "Wednesday, Jan 9", "Monday, Jan 14"]
    };
    for date in dates {
        assert!(
            preview.contains(&format!("{date}, 2030, {time}")),
            "{zone}\n{preview}"
        );
    }
}

#[test]
fn a_floating_monday_series_keeps_its_weekday_east_and_west_of_utc() {
    for zone in ["GMT+05:30", "GMT-03:30"] {
        rename_floating_shift(zone, "MO");
    }
}

#[test]
fn a_floating_multi_day_series_keeps_its_local_first_weekday() {
    for zone in ["GMT-03:30", "GMT+05:30"] {
        rename_floating_shift(zone, "MO,WE");
    }
}

#[test]
fn an_event_of_another_zone_begins_to_repeat_by_the_clocks_here() {
    for (typed, hour) in [(None, 9), (Some("800"), 8)] {
        let dir = tempdir().unwrap();
        let mut db = database(dir.path());
        let own = personal(&mut db);
        let shanghai = |hour: i64| EventTime {
            zone: EventZone::Named("Asia/Shanghai".to_owned()),
            ..at(7 * 24 + hour)
        };
        // Nine in the morning in New York.
        db.insert_calendar_event(&CalendarEvent {
            start: shanghai(14),
            end: shanghai(15),
            ..hour_long(own, "Call", 0)
        })
        .unwrap();
        drop(db);
        let mut app = start_in(dir.path(), 1200.0, 800.0, "America/New_York");
        app.wait_for("Welcome to FluxMail").unwrap();
        app.press("role:tab[Calendar]").unwrap();
        app.wait_for("role:header[December 2029]").unwrap();
        app.press_key("right").unwrap();
        let call = "role:button[9:00 AM – 10:00 AM, Call, Personal, Tuesday, Jan 8, 2030]";
        app.wait_for(call).unwrap();
        edit(&mut app, call);
        if let Some(typed) = typed {
            app.press("label:Starts").unwrap();
            app.wait_for("label:Time").unwrap();
            app.type_text("label:Time", typed).unwrap();
            app.press_key("escape").unwrap();
            app.wait_for_gone("label:Time", TIMEOUT).unwrap();
        }
        app.press("role:button[Repeat: Does not repeat]").unwrap();
        app.press("Every week").unwrap();
        save(&mut app);
        // The clocks have changed by then.
        for month in ["February", "March", "April"] {
            app.press_key("right").unwrap();
            app.wait_for(&format!("role:header[{month} 2030]")).unwrap();
        }
        app.wait_for(&format!(
            "role:button[{hour}:00 AM – {}:00 AM, Call, Personal, Tuesday, Apr 9, 2030]",
            hour + 1
        ))
        .unwrap();
        drop(app);

        let events = stored(dir.path());
        let [event] = events.as_slice() else {
            panic!("{events:?}");
        };
        let here = EventZone::Named("America/New_York".to_owned());
        assert_eq!(event.start.zone, here);
        assert_eq!(event.end.zone, here);
        assert_eq!(event.start.seconds, at(7 * 24 + 5 + hour).seconds);
        assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=TU"));
    }
}

#[test]
fn whole_days_of_one_event_give_all_of_them_their_own_hours() {
    let week = 7 * 24;
    for (usual, moved, shown, hours_again) in [
        (9, 14, "2:00 PM – 3:00 PM", true),
        (9, 7, "7:00 AM – 8:00 AM", true),
        // Its hours end on the next day: still one whole day.
        (23, 10, "10:00 AM – 11:00 AM", false),
    ] {
        let dir = tempdir().unwrap();
        let mut db = database(dir.path());
        let own = personal(&mut db);
        db.insert_calendar_event(&CalendarEvent {
            overrides: vec![EventOverride {
                transparent: None,
                recurrence_id: at(week + usual),
                start: Some(at(week + moved)),
                end: Some(at(week + moved + 1)),
                summary: None,
                location: None,
                description: None,
                reminders: None,
                cancelled: false,
                attendees: Vec::new(),
                replace_attendees: false,
                inherit_answers: false,
                invited_addresses: Vec::new(),
                message: None,
            }],
            ..series(own, "Standup", usual, "FREQ=WEEKLY;BYDAY=TU")
        })
        .unwrap();
        drop(db);
        let mut app = open(dir.path());
        let standup = format!("role:button[{shown}, Standup, Personal, Tuesday, Jan 8, 2030]");
        app.wait_for(&standup).unwrap();
        edit(&mut app, &standup);
        app.press("role:switch[All day]").unwrap();
        app.press("role:button[Edit: This event]").unwrap();
        app.press("All events").unwrap();
        app.wait_for("role:button[Edit: All events]").unwrap();
        if hours_again {
            app.press("role:switch[All day]").unwrap();
        }
        save(&mut app);
        drop(app);

        let events = stored(dir.path());
        let [event] = events.as_slice() else {
            panic!("{events:?}");
        };
        let (start, length) = if hours_again {
            (at(usual).seconds, HOUR)
        } else {
            (NEW_YEAR, DAY)
        };
        assert_eq!(event.start.seconds, start, "{shown}");
        assert_eq!(event.end.seconds - event.start.seconds, length, "{shown}");
    }
}

#[test]
fn what_was_typed_for_one_event_goes_to_all_of_them() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    db.insert_calendar_event(&series(own, "Standup", 9, "FREQ=WEEKLY;BYDAY=TU"))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let standup = "role:button[9:00 AM – 10:00 AM, Standup, Personal, Tuesday, Jan 8, 2030]";
    app.wait_for(standup).unwrap();
    edit(&mut app, standup);
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Planning").unwrap();
    app.press("label:Ends").unwrap();
    app.wait_for("label:Time").unwrap();
    app.type_text("label:Time", "1030").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Time", TIMEOUT).unwrap();
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("role:button[Edit: All events]").unwrap();
    save(&mut app);
    app.wait_for("role:button[9:00 AM – 10:30 AM, Planning, Personal, Tuesday, Jan 1, 2030]")
        .unwrap();
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.summary, "Planning");
    assert_eq!(event.start.seconds, NEW_YEAR + 9 * HOUR);
    assert_eq!(event.end.seconds, NEW_YEAR + 10 * HOUR + HOUR / 2);
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=WEEKLY;BYDAY=TU"));
    assert!(event.overrides.is_empty());
}

#[test]
fn a_new_event_from_another_tab_takes_the_present_hour() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press_key("Meta+k").unwrap();
    app.press("role:option[Contacts]").unwrap();
    app.wait_for_gone("id:calendar-month", TIMEOUT).unwrap();
    app.fast_forward(Duration::from_secs(15 * 3_600 + 20 * 60))
        .unwrap();
    app.press_key("Meta+k").unwrap();
    app.press("role:option[New event]").unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Title", "Review").unwrap();
    save(&mut app);
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.start.seconds, NEW_YEAR + 16 * HOUR);
    assert_eq!(event.end.seconds, NEW_YEAR + 17 * HOUR);
}

#[test]
fn whole_days_leave_out_an_end_at_midnight() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.fast_forward(Duration::from_secs(22 * 3_600 + 30 * 60))
        .unwrap();
    // Hours again, the end is midnight as before.
    for (title, presses) in [("Holiday", 1), ("Party", 2), ("Trip", 3)] {
        app.press_key("n").unwrap();
        app.wait_for(SAVE).unwrap();
        app.type_text("label:Title", title).unwrap();
        for _ in 0..presses {
            app.press("role:switch[All day]").unwrap();
        }
        save(&mut app);
    }
    drop(app);

    let events = stored(dir.path());
    for (title, start, length) in [
        ("Holiday", NEW_YEAR, DAY),
        ("Party", NEW_YEAR + 23 * HOUR, HOUR),
        ("Trip", NEW_YEAR, DAY),
    ] {
        let event = events.iter().find(|e| e.summary == title).unwrap();
        assert_eq!(event.start.seconds, start, "{title}");
        assert_eq!(event.end.seconds - event.start.seconds, length, "{title}");
    }
}

#[test]
fn the_small_form_saves_the_end_it_shows() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(&cell(9)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Call").unwrap();
    app.type_text("label:Ends", "910").unwrap();
    save(&mut app);
    app.wait_for("role:button[/^9:00 AM – 9:10 AM, Call, Personal, /]")
        .unwrap();
    drop(app);

    let events = stored(dir.path());
    let [event] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(event.end.seconds - event.start.seconds, 600);
}

#[test]
fn chinese_puts_the_half_of_the_day_first() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let half_past = |hour: i64| EventTime {
        seconds: at(hour).seconds + HOUR / 2,
        ..at(hour)
    };
    db.insert_calendar_event(&CalendarEvent {
        end: half_past(10),
        ..hour_long(own, "Review", 9)
    })
    .unwrap();
    db.insert_calendar_event(&CalendarEvent {
        end: at(13),
        ..hour_long(own, "Lunch", 11)
    })
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
    cfg.environment.locale = Locale::parse("zh-Hans-CN").unwrap();
    cfg.environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[日历]").unwrap();
    app.press("role:tab[日历]").unwrap();
    app.wait_for("role:tab[日]").unwrap();
    app.press("role:tab[日]").unwrap();
    // An hour's name, a range within a half and one across noon.
    for shown in ["上午9:00", "上午9:00 – 10:30", "上午11:00 – 下午1:00"] {
        app.wait_until(shown, TIMEOUT, |screen| screen.texts().contains(&shown))
            .unwrap();
    }
    // What is read aloud has both halves in full.
    app.wait_for("role:button[/^上午9:00 – 上午10:30/]")
        .unwrap();
    // The time fields of a new event.
    app.press_at(
        "id:calendar-day-2030-01-01",
        point(px(10.0), px(7.0 * 48.0 + 4.0)),
    )
    .unwrap();
    app.wait_until("the half in the fields", TIMEOUT, |screen| {
        screen.texts().contains(&"上午")
    })
    .unwrap();
    assert!(!app.screen().texts().contains(&"AM"));
}

#[test]
fn an_open_account_menu_keeps_the_calendar_still() {
    const ACCOUNT: &str = "role:button[bo@example.org]";

    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    drop(db);
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:header[January 2030]").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    for (menu, item) in [
        (ACCOUNT, "text:Account settings"),
        ("role:button[All accounts]", "text:Mark all as read"),
    ] {
        app.right_click(menu).unwrap();
        app.wait_for(item).unwrap();
        for key in ["n", "d"] {
            app.press_key(key).unwrap();
        }
        app.settle();
        assert!(!has(&app, SAVE), "{menu}");
        assert!(has(&app, "id:calendar-month"), "{menu}");
        app.press_key("escape").unwrap();
        app.wait_for_gone(item, TIMEOUT).unwrap();
    }
    // Closed, they give the keys back.
    app.press_key("n").unwrap();
    app.wait_for(SAVE).unwrap();
}

#[test]
fn a_drag_held_at_the_edge_lands_where_the_hours_went() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.press("role:tab[Week]").unwrap();
    app.wait_for(REVIEW).unwrap();
    // Held by its middle over the last of the hours, which scroll under it.
    let hours = bounds(&app, "id:calendar-hours");
    let pointer = hours.origin.y + hours.size.height - px(8.0);
    let by = pointer - center(&app, REVIEW).y;
    app.drag_and_hold(REVIEW, point(px(0.0), by), DragOptions::default())
        .unwrap();
    let before = bounds(&app, "id:calendar-day-2030-01-01").origin.y;
    app.run_for(Duration::from_millis(200)).unwrap();
    assert!(bounds(&app, "id:calendar-day-2030-01-01").origin.y < before);
    app.drop_held().unwrap();
    app.wait_for(UNDO).unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    let top = bounds(&app, "role:button[/, Review, Personal, /] >> nth=0")
        .origin
        .y;
    assert!((top + px(24.0) - pointer).0.abs() <= 8.0);
}

#[test]
fn a_titled_event_is_kept_as_another_begins() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(&cell(9)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    app.press_key("Meta+k").unwrap();
    app.type_text("text:Type a command", "New event").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("label:Location").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.wait_for(REVIEW).unwrap();
    wait_on(&mut app, REVIEW, 9);

    // Also when the keyboard goes out of its form to other days.
    app.press(&cell(10)).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press_key("pageup").unwrap();
    app.wait_for("role:button[All day, Holiday, Personal, Thursday, Jan 10, 2030]")
        .unwrap();
}

#[test]
fn the_small_month_follows_the_arrows_out_of_the_month_it_was_turned_to() {
    let first = tempdir().unwrap();
    let stops = tab_until(
        &mut open(first.path()),
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    // The stop before the days turns it on, the calendar stays.
    for _ in 1..stops {
        app.press_key("tab").unwrap();
    }
    app.press_key("enter").unwrap();
    app.wait_for("role:button[Open February 2030]").unwrap();
    assert!(has(&app, "role:header[January 2030]"));
    app.press_key("tab").unwrap();
    app.press_key("left").unwrap();
    app.wait_for("role:button[Open January 2030]").unwrap();
    // The day has the focus: past it the arrows are the page's again.
    app.press_key("tab").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("role:header[February 2030]").unwrap();
    app.press_key("left").unwrap();
    app.wait_for("role:header[January 2030]").unwrap();

    // Today brings it back, also where the calendar is there already.
    app.press_key("t").unwrap();
    app.press("role:button[Next month]").unwrap();
    app.wait_for("role:button[Open February 2030]").unwrap();
    app.press_key("t").unwrap();
    app.wait_for("role:button[Open January 2030]").unwrap();
}

#[test]
fn a_compact_date_picker_stays_open_while_the_keys_move_between_days() {
    let dir = tempdir().unwrap();
    database(dir.path())
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    // A browser as narrow as a phone, with a keyboard: the platform where
    // the window is compact and Tab still reaches the days.
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Web;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Date and calendars]");
    tab_until(
        &mut app,
        "pagedown",
        "role:button[Go to Friday, Feb 1, 2030]",
    );
    app.press_key("right").unwrap();
    let next = "role:button[Go to Saturday, Feb 2, 2030]";
    assert!(focused(&app, next));
    // Choosing the day is what closes the picker.
    app.press_key("enter").unwrap();
    app.wait_for_gone(next, TIMEOUT).unwrap();
}

#[test]
fn a_whole_day_series_says_how_it_repeats_west_of_greenwich() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let midnight = |day: i64| EventTime {
        all_day: true,
        ..at(24 * day)
    };
    db.insert_calendar_event(&CalendarEvent {
        start: midnight(7),
        end: midnight(8),
        ..series(own, "Bins", 0, "FREQ=WEEKLY;BYDAY=TU")
    })
    .unwrap();
    drop(db);
    let mut app = start_in(dir.path(), 1200.0, 800.0, "America/New_York");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app.press_key("right").unwrap();
    app.press("role:button[All day, Bins, Personal, Tuesday, Jan 8, 2030]")
        .unwrap();
    app.wait_for("Every week").unwrap();
}

#[test]
fn a_right_click_offers_what_the_card_does() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();
    for view in ["Month", "Week", "Agenda"] {
        app.press(&format!("role:tab[{view}]")).unwrap();
        app.wait_for(REVIEW).unwrap();
        app.right_click(REVIEW).unwrap();
        app.press("role:menuitem[Delete]").unwrap();
        app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
        app.press(UNDO).unwrap();
        app.wait_for(REVIEW).unwrap();
        app.wait_for_gone(UNDO, TIMEOUT).unwrap();
    }
    app.right_click(REVIEW).unwrap();
    app.press("role:menuitem[Edit event]").unwrap();
    app.wait_for(SAVE).unwrap();
}

/// Open the original mail so the calendar gets a real invitation record.
/// The account has no credentials, so replies stay in the local outbox.
fn open_repeating_invitation(dir: &Path, recurrence: &str) -> Headless {
    use fluxmail_engine::{MailboxRecord, NewMessage};
    use fluxmail_proto::{Correspondent, GmailSettings, MailboxRole, ServerSettings};

    let mut db = database(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    let inbox = db
        .insert_mailbox(
            account.id,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox;
    let raw = format!(
        "From: grace@example.org\r\nTo: ada@example.org\r\nSubject: Project invitation\r\n\
        Message-ID: <planning@example.org>\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/alternative; boundary=meeting\r\n\r\n\
        --meeting\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nPlease join us.\r\n\
        --meeting\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n\
        BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
        BEGIN:VEVENT\r\nUID:planning@example.org\r\nSEQUENCE:1\r\nDTSTAMP:20291210T120000Z\r\n\
        DTSTART:20300101T090000Z\r\nDTEND:20300101T100000Z\r\n{recurrence}\r\n\
        SUMMARY:Planning session\r\nORGANIZER:mailto:grace@example.org\r\n\
        ATTENDEE;RSVP=TRUE:mailto:ada@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n--meeting--\r\n"
    );
    let correspondent = |address: &str| Correspondent {
        name: None,
        address: address.to_owned(),
    };
    db.insert_messages(
        inbox.id,
        vec![NewMessage {
            uid: 1,
            subject: "Project invitation".to_owned(),
            date: NEW_YEAR - HOUR,
            from: Some(correspondent("grace@example.org")),
            to: vec![correspondent("ada@example.org")],
            raw: Some(raw.into_bytes()),
            ..NewMessage::default()
        }],
    )
    .unwrap();
    drop(db);
    let mut app = start(dir, 1200.0, 800.0);
    app.wait_for("role:header[Planning session]").unwrap();
    app
}

fn open_weekly_invitation(dir: &Path) -> Headless {
    open_repeating_invitation(dir, "RRULE:FREQ=WEEKLY;COUNT=3")
}

#[test]
fn a_series_of_one_and_one_unreadable_participant_are_counted_in_the_singular() {
    let dir = tempdir().unwrap();
    let mut app = open_repeating_invitation(
        dir.path(),
        "RRULE:FREQ=WEEKLY;BYDAY=TU;COUNT=1\r\nATTENDEE:mailto:room@",
    );
    app.press("role:tab[Calendar]").unwrap();
    let meeting = "role:button[/, Planning session, /]";
    app.wait_for(meeting).unwrap();
    app.press(meeting).unwrap();
    app.wait_for("text:/Every week · 1 occurrence$/").unwrap();
    app.press("role:button[Email participants]").unwrap();
    app.wait_for("Skipped 1 entry without a valid email address.")
        .unwrap();
}

fn open_moved_support_meeting(dir: &Path) -> (Headless, CalendarEvent) {
    use fluxmail_proto::{GmailSettings, ServerSettings};

    let mut db = database(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    db.insert_identity(
        account.id,
        &IdentityFields {
            name: "Support".into(),
            address: EmailAddress::parse("support@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: false,
            signature_position: Default::default(),
        },
    )
    .unwrap();
    let calendar = invitations(&mut db, "Invites", Some(account.id));
    let roster = vec![
        person("support@example.org", ParticipationStatus::Accepted),
        person("guest@example.org", ParticipationStatus::Tentative),
        person("away@example.org", ParticipationStatus::Declined),
    ];
    let original = db
        .insert_calendar_event(&CalendarEvent {
            description: Some("Private notes".into()),
            location: Some("https://meeting.example.org/private".into()),
            organizer: Some(person("chair@example.org", ParticipationStatus::Accepted)),
            attendees: vec![
                person("ada@example.org", ParticipationStatus::Accepted),
                person("series-only@example.org", ParticipationStatus::Accepted),
            ],
            overrides: vec![EventOverride {
                transparent: None,
                recurrence_id: at(9),
                start: Some(at(15)),
                end: Some(at(17)),
                summary: Some("Late support".to_owned()),
                location: None,
                description: None,
                reminders: None,
                replace_attendees: false,
                inherit_answers: false,
                invited_addresses: roster.iter().map(|p| p.address.clone()).collect(),
                attendees: roster,
                message: None,
                cancelled: false,
            }],
            ..series(calendar, "Weekly", 9, "FREQ=WEEKLY;COUNT=3")
        })
        .unwrap();
    drop(db);
    let mut app = start_in(dir, 1200.0, 800.0, "Asia/Shanghai");
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let meeting = "role:button[/, Late support, /]";
    app.wait_for(meeting).unwrap();
    app.right_click(meeting).unwrap();
    assert!(!has(&app, "role:menuitem[New invitation]"));
    app.press("role:menuitem[Email participants]").unwrap();
    app.wait_for("role:button[From: support@example.org · ada@example.org]")
        .unwrap();
    (app, original)
}

#[test]
fn meeting_notes_use_the_moved_occurrence_and_its_invited_alias_without_sending() {
    use fluxmail_proto::OutboxKind;

    let dir = tempdir().unwrap();
    let (mut app, original) = open_moved_support_meeting(dir.path());
    app.wait_for("Selected · 2").unwrap();
    assert!(!has(&app, "text:series-only@example.org"));
    app.press("role:radio[Meeting notes]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Notes and next steps for Late support")
    );
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    app.type_text("label:Message", "Ada will follow up.")
        .unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    let db = database(dir.path());
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    let addresses = draft
        .item
        .to
        .iter()
        .map(|person| person.address.as_str())
        .collect::<Vec<_>>();
    assert_eq!(addresses, ["chair@example.org", "guest@example.org"]);
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let text = message.body_text(0).unwrap();
    for expected in [
        "Ada will follow up.",
        "Jan 1, 2030",
        "Jan 2, 2030",
        "11:00 PM",
        "1:00 AM",
        "UTC+08:00",
        "Action items, owners and due dates",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("Private notes") && !text.contains("https://meeting"));
    assert!(draft.item.invitation_reply.is_none());
}

#[test]
fn suggesting_a_time_addresses_only_the_organizer_from_the_moved_occurrences_alias() {
    let dir = tempdir().unwrap();
    let (mut app, original) = open_moved_support_meeting(dir.path());
    app.press("role:button[Suggest another time]").unwrap();
    let write = "role:button[Draft suggestion]";
    app.wait_for("To organizer · chair@example.org").unwrap();
    assert!(!app.screen().enabled(write).unwrap());
    let option = "role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 11:00 AM]";
    app.wait_for(option).unwrap();
    app.press(option).unwrap();
    app.wait_for("role:button[Choose another time]").unwrap();
    app.press(write).unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Another time for Late support")
    );
    assert!(!has(&app, "role:button[Edit meeting]"));
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    let db = database(dir.path());
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    assert_eq!(draft.envelope.recipients, ["chair@example.org"]);
    assert!(draft.item.invitation_reply.is_none());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("text/calendar"));
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let text = message.body_text(0).unwrap();
    for expected in [
        "Late support",
        "Jan 1, 2030",
        "Jan 2, 2030",
        "11:00 PM",
        "1:00 AM",
        "9:00 AM",
        "11:00 AM",
        "UTC+08:00",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("Private notes") && !text.contains("https://meeting"));
}

#[test]
fn suggesting_a_time_on_a_phone_keeps_the_original_busy_and_can_go_back() {
    let dir = tempdir().unwrap();
    drop(open_weekly_invitation(dir.path()));
    let original = stored(dir.path());
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    app.wait_for("role:button[Email participants]").unwrap();
    app.press("role:button[Email participants]").unwrap();
    app.wait_for("role:button[Clear selection]").unwrap();
    app.press("role:button[Clear selection]").unwrap();
    let suggest = "role:button[Suggest another time]";
    app.press(suggest).unwrap();
    let option = "role:button[Use Tuesday, Jan 1, 2030, 10:00 AM – 11:00 AM]";
    app.wait_for(option).unwrap();
    let layout = app.screen().layout(option).unwrap().unwrap();
    if layout.clipped || layout.hidden {
        app.scroll(option, layout.bounds.origin.y - px(230.0))
            .unwrap();
    }
    app.press(option).unwrap();
    app.wait_for("role:button[Choose another time]").unwrap();
    let write = "role:button[Draft suggestion]";
    let layout = app.screen().layout(write).unwrap().unwrap();
    assert!(
        !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
        "{layout:?}"
    );
    assert!(app.screen().enabled(write).unwrap());
    app.press("role:button[Back]").unwrap();
    app.wait_for("role:button[Restore suggestions]").unwrap();
    assert!(!app.screen().enabled("role:button[Open draft]").unwrap());
    app.press("role:button[Close]").unwrap();
    assert!(!has(&app, "label:Subject"));
    drop(app);
    assert_eq!(stored(dir.path()), original);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn meeting_mail_on_a_phone_reviews_the_actual_invitation_and_can_be_cancelled() {
    let dir = tempdir().unwrap();
    drop(open_weekly_invitation(dir.path()));
    let mut cfg = config(dir.path(), 360.0, 640.0, "Asia/Shanghai");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    let write = "role:button[Open draft]";
    for cancel in [true, false] {
        app.wait_for(first).unwrap();
        app.press(first).unwrap();
        app.wait_for("role:button[Email participants]").unwrap();
        assert!(!has(&app, "role:button[New invitation]"));
        app.press("role:button[Email participants]").unwrap();
        app.wait_for(write).unwrap();
        app.wait_for("Selected · 1").unwrap();
        app.press("role:button[Clear selection]").unwrap();
        assert!(!app.screen().enabled(write).unwrap());
        app.press("role:button[grace@example.org, Organizer]")
            .unwrap();
        assert!(app.screen().enabled(write).unwrap());
        if cancel {
            app.press("role:button[Close]").unwrap();
            app.wait_for_gone(write, TIMEOUT).unwrap();
            assert!(!has(&app, "label:Subject"));
        } else {
            app.press(write).unwrap();
            app.wait_for("label:Subject").unwrap();
            assert_eq!(
                app.screen().input_text("label:Subject").unwrap(),
                Some("Agenda for Planning session")
            );
        }
    }
    drop(app);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn sharing_a_local_meeting_keeps_a_reopenable_attachment_and_adds_the_link_only_if_chosen() {
    use fluxmail_proto::{GmailSettings, OutboxKind, ServerSettings};

    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let mut db = database(dir.path());
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".into(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap();
        db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        let calendar = personal(&mut db);
        let place = "https://meeting.example.org/join";
        let original = db
            .insert_calendar_event(&CalendarEvent {
                location: Some(place.into()),
                description: Some("Budget limits".into()),
                reminders: vec![EventReminder { minutes_before: 20 }],
                ..hour_long(calendar, "Demo", 9)
            })
            .unwrap();
        drop(db);
        let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
        if phone {
            cfg.viewport = Size::new(px(360.0), px(640.0));
            cfg.environment.os = Os::Android;
            cfg.environment.idiom = Idiom::Phone;
        }
        let mut app = Headless::start(cfg).unwrap();
        app.wait_for("role:tab[Calendar]").unwrap();
        app.press("role:tab[Calendar]").unwrap();
        app.wait_for("role:button[/, Demo, /]").unwrap();
        app.press("role:button[/, Demo, /]").unwrap();
        app.wait_for("role:button[Share time]").unwrap();
        app.press("role:button[Share time]").unwrap();
        let toggle = "role:switch[Include location or meeting link]";
        app.wait_for(toggle).unwrap();
        assert_eq!(
            app.screen().accessibility_state(toggle).unwrap().checked,
            Some(nsh_core::Checked::False)
        );
        if phone {
            app.press(toggle).unwrap();
        }
        app.press("role:button[Open draft]").unwrap();
        app.wait_for("role:button[Remove meeting.ics]").unwrap();
        assert_eq!(
            app.screen().input_text("label:Subject").unwrap(),
            Some("Time for Demo")
        );
        assert!(database(dir.path()).outbox(None).unwrap().is_empty());
        if phone {
            app.press("role:button[More message actions]").unwrap();
            app.press("role:menuitem[Save draft]").unwrap();
        } else {
            app.press("role:button[Save draft]").unwrap();
        }
        app.wait_for("Draft saved").unwrap();
        drop(app);
        let db = database(dir.path());
        let outbox = db.outbox(None).unwrap();
        assert_eq!(outbox.len(), 1);
        let draft = outbox.first().unwrap();
        assert_eq!(draft.item.kind, OutboxKind::SaveDraft);
        assert!(draft.item.to.is_empty());
        let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
        drop(db);
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let text = message.body_text(0).unwrap();
        assert_eq!(text.contains(place), phone);
        assert!(!text.contains("Budget limits"));
        let file = message.attachments().next().unwrap();
        assert_eq!(file.attachment_name(), Some("meeting.ics"));
        let bytes = file.decoded();
        let ics = std::str::from_utf8(&bytes).unwrap();
        assert!(ics.contains("DTSTART:20300101T090000Z"));
        assert_eq!(ics.contains(place), phone);
        assert!(!ics.contains(&original.uid) && !ics.contains("Budget limits"));
        assert!(!ics.contains("METHOD:") && !ics.contains("VALARM"));
        let mut reopened = start(dir.path(), 1200.0, 800.0);
        reopened.wait_for("role:button[Outbox]").unwrap();
        reopened.press("role:button[Outbox]").unwrap();
        reopened.wait_for("role:button[Edit]").unwrap();
        reopened.press("role:button[Edit]").unwrap();
        reopened
            .wait_for("role:button[Remove meeting.ics]")
            .unwrap();
        assert_eq!(
            reopened.screen().input_text("label:Subject").unwrap(),
            Some("Time for Demo")
        );
    }
}

fn choose_reply(app: &mut Headless, control: &str, title: &str, detail: &str, choice: &str) {
    let before = app.screen().dialogs().len();
    app.press(control).unwrap();
    app.wait_until("which meetings to answer", TIMEOUT, |screen| {
        screen.dialogs().len() > before
    })
    .unwrap();
    let screen = app.screen();
    let question = screen.dialogs().last().unwrap();
    assert_eq!(question.title.as_deref(), Some(title));
    let description = question.message.as_deref().unwrap();
    assert!(description.contains(detail), "{description}");
    app.answer_dialog(DialogAnswer::Press(choice.to_owned()))
        .unwrap();
}

#[test]
fn an_incomplete_series_offers_the_original_without_sending_a_series_reply() {
    let dir = tempdir().unwrap();
    let mut app = open_repeating_invitation(dir.path(), "RDATE:20300108T090000Z,20300115T090000Z");
    app.press("role:tab[Calendar]").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    let decline = "role:button[Decline]";
    app.wait_for(decline).unwrap();
    app.answer_dialogs_myself();
    for choice in ["Cancel", "Open original invitation"] {
        app.wait_until("the meeting can be answered", TIMEOUT, |screen| {
            screen.enabled(decline) == Ok(true)
        })
        .unwrap();
        choose_reply(
            &mut app,
            decline,
            "Can’t reply to this meeting separately",
            "No reply was sent.",
            choice,
        );
    }
    app.wait_for("Replies from this invitation apply to the entire series.")
        .unwrap();
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    let meetings = stored(dir.path());
    let meeting = meetings.first().unwrap();
    assert!(meeting.overrides.is_empty());
    assert_eq!(
        meeting.attendees.first().unwrap().status,
        ParticipationStatus::NeedsAction
    );
    app.press("role:button[Accept]").unwrap();
    app.wait_for("Reply failed · Accept").unwrap();
    app.wait_for("Entire series").unwrap();
    drop(app);
    let db = database(dir.path());
    let sent = db.outbox(None).unwrap();
    assert_eq!(sent.len(), 1);
    let raw = db
        .outbox_raw(sent.first().unwrap().item.id)
        .unwrap()
        .unwrap();
    let body = fluxmail_engine::parse::body(fluxmail_proto::MessageId::new(0), &raw);
    assert!(body.invitation.unwrap().recurrence_id.is_none());
}

#[test]
fn calendar_card_and_menu_reply_to_one_meeting_then_the_series() {
    use fluxmail_proto::{FailureKind, OutboxState};

    let dir = tempdir().unwrap();
    let mut app = open_weekly_invitation(dir.path());
    app.press("role:tab[Calendar]").unwrap();
    let second = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 8, 2030/]";
    app.wait_for(second).unwrap();
    app.press(second).unwrap();
    app.wait_for("role:button[Decline]").unwrap();
    assert!(!has(&app, EDIT));
    app.answer_dialogs_myself();
    choose_reply(
        &mut app,
        "role:button[Decline]",
        "Decline “Planning session”?",
        "Tuesday, Jan 8, 2030 · 9:00 AM – 10:00 AM",
        "This meeting only",
    );
    let declined = "role:button[/, Planning session, .*This meeting only, Reply failed · Decline, Tuesday, Jan 8, 2030/]";
    app.wait_for(declined).unwrap();
    app.press_key("escape").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.wait_for(first).unwrap();
    app.right_click(first).unwrap();
    choose_reply(
        &mut app,
        "role:menuitemradio[Accept]",
        "Accept “Planning session”?",
        "Tuesday, Jan 1, 2030",
        "Entire series",
    );
    app.wait_for("role:button[/, Planning session, .*Entire series, Reply failed · Accept, Tuesday, Jan 15, 2030/]")
        .unwrap();
    app.wait_for_gone(first, TIMEOUT).unwrap();
    app.wait_for(declined).unwrap();
    drop(app);

    let meetings = stored(dir.path());
    let meeting = meetings.first().unwrap();
    assert_eq!(
        meeting.attendees.first().unwrap().status,
        ParticipationStatus::NeedsAction
    );
    assert!(meeting.overrides.is_empty());
    let db = database(dir.path());
    let sent = db.outbox(None).unwrap();
    assert!(sent.iter().all(|entry| {
        matches!(&entry.item.state, OutboxState::Failed(error) if error.kind == FailureKind::Unauthenticated)
    }));
    let mut ids: Vec<_> = sent
        .iter()
        .map(|entry| {
            let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
            let body = fluxmail_engine::parse::body(fluxmail_proto::MessageId::new(0), &raw);
            body.invitation.unwrap().recurrence_id.map(|id| id.seconds)
        })
        .collect();
    ids.sort();
    assert_eq!(ids, [None, Some(at(7 * 24 + 9).seconds)]);
    drop(db);

    // The series and the exception both survive a restart. Dropping the
    // exception exposes the queued series answer for that date as well.
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("Reply 1 of 2").unwrap();
    app.wait_for("Reply failed · Accept").unwrap();
    app.press("role:button[Next reply in the outbox]").unwrap();
    app.wait_for("This meeting only · Jan 8, 2030 9:00 AM")
        .unwrap();
    app.wait_for("Reply failed · Decline").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(declined).unwrap();
    app.press(declined).unwrap();
    app.wait_for("role:button[Cancel reply…]").unwrap();
    app.on_dialog(|dialog| {
        assert!(
            dialog
                .title
                .as_deref()
                .is_some_and(|title| title.contains("Jan 8, 2030"))
        );
        DialogAnswer::Press("Remove from outbox".to_owned())
    });
    app.press("role:button[Cancel reply…]").unwrap();
    app.wait_for_gone(declined, TIMEOUT).unwrap();
    app.wait_for("role:button[/, Planning session, .*Entire series, Reply failed · Accept, Tuesday, Jan 8, 2030/]").unwrap();
    app.press("role:button[Open message]").unwrap();
    app.wait_for("Reply failed · Accept").unwrap();
    app.wait_for("role:header[Planning session]").unwrap();
    assert!(!has(&app, "Reply 1 of 2"));
    assert!(!has(&app, "Reply failed · Decline"));
    let kept = database(dir.path()).outbox(None).unwrap();
    assert_eq!(kept.len(), 1);
    assert!(
        kept.first()
            .unwrap()
            .item
            .invitation_reply
            .as_ref()
            .unwrap()
            .recurrence_id
            .is_none()
    );
}

#[test]
fn cancelling_a_calendar_reply_on_a_phone_leaves_the_invitation_unanswered() {
    let dir = tempdir().unwrap();
    drop(open_weekly_invitation(dir.path()));
    let mut cfg = config(dir.path(), 360.0, 640.0, "Asia/Shanghai");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    let control = "role:button[Tentative]";
    app.wait_for(control).unwrap();
    app.answer_dialogs_myself();
    choose_reply(
        &mut app,
        control,
        "Mark “Planning session” as tentative?",
        "Tuesday, Jan 1, 2030 · 5:00 PM – 6:00 PM",
        "Cancel",
    );
    app.wait_until("ready to answer again", TIMEOUT, |screen| {
        screen.enabled(control) == Ok(true)
    })
    .unwrap();
    drop(app);
    let meetings = stored(dir.path());
    let meeting = meetings.first().unwrap();
    assert!(meeting.overrides.is_empty());
    assert_eq!(
        meeting.attendees.first().unwrap().status,
        ParticipationStatus::NeedsAction
    );
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn an_invitation_says_whether_the_person_goes() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let account = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Bo".to_owned(),
            address: EmailAddress::parse("bo@example.org").unwrap(),
        })
        .unwrap()
        .0
        .id;
    db.insert_identity(
        account,
        &IdentityFields {
            name: "Support".to_owned(),
            address: EmailAddress::parse("support@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: false,
            signature_position: Default::default(),
        },
    )
    .unwrap();
    let calendar = invitations(&mut db, "Invites", Some(account));
    for (summary, hour, status) in [
        ("Kickoff", 9, ParticipationStatus::NeedsAction),
        ("Party", 9, ParticipationStatus::Declined),
        ("Retro", 10, ParticipationStatus::Tentative),
        ("Sync", 12, ParticipationStatus::Accepted),
    ] {
        db.insert_calendar_event(&CalendarEvent {
            organizer: Some(person("ada@example.org", ParticipationStatus::Accepted)),
            // Another's answer says nothing about the person's own, nor
            // does one of their aliases where their usual address is asked.
            attendees: vec![
                person("cleo@example.org", ParticipationStatus::Declined),
                person("support@example.org", ParticipationStatus::NeedsAction),
                person("BO@example.org", status),
            ],
            ..hour_long(calendar, summary, hour)
        })
        .unwrap();
    }
    // The organizer invited only the support alias to this week's meeting.
    // Its decline should free the hour even though the primary is going to
    // the rest of the series.
    db.insert_calendar_event(&CalendarEvent {
        organizer: Some(person("ada@example.org", ParticipationStatus::Accepted)),
        attendees: vec![person("bo@example.org", ParticipationStatus::Accepted)],
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(11),
            start: None,
            end: None,
            summary: None,
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: vec![person("SUPPORT@example.org", ParticipationStatus::Declined)],
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: vec!["support@example.org".to_owned()],
            message: None,
        }],
        ..series(calendar, "Triage", 11, "FREQ=WEEKLY;COUNT=3")
    })
    .unwrap();
    drop(db);

    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:tab[Day]").unwrap();
    app.press("role:tab[Day]").unwrap();
    for event in [
        "9:00 AM – 10:00 AM, Kickoff, Invites, No reply yet",
        "9:00 AM – 10:00 AM, Party, Invites, Declined",
        "10:00 AM – 11:00 AM, Retro, Invites, Tentatively accepted",
        "11:00 AM – 12:00 PM, Triage, Invites, Declined",
        "12:00 PM – 1:00 PM, Sync, Invites",
    ] {
        app.wait_for(&format!("role:button[{event}, Tuesday, Jan 1, 2030]"))
            .unwrap();
    }

    // What was declined is in nobody's way.
    app.press(NEW).unwrap();
    app.wait_for("Overlaps “Kickoff” (9:00 AM – 10:00 AM).")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press("role:button[/, Party, /]").unwrap();
    app.wait_for("BO@example.org: Declined").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("BO@example.org: Declined", TIMEOUT)
        .unwrap();
    app.press(NEW).unwrap();
    app.wait_for("role:button[Find a time]").unwrap();
    app.press("role:button[Find a time]").unwrap();
    app.wait_for("role:button[Use Tuesday, Jan 1, 2030, 11:00 AM – 12:00 PM]")
        .unwrap();
}

#[test]
fn the_palette_makes_an_event_from_anywhere() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("Welcome to FluxMail").unwrap();
    // The calendar has not shown yet: the form waits for the calendars.
    app.press_key("Meta+k").unwrap();
    app.press("role:option[New event]").unwrap();
    app.wait_for(SAVE).unwrap();
    app.wait_for("role:button[Calendar: Personal]").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();
}

#[test]
fn the_calendar_comes_back_as_it_was_left() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:button[View options]").unwrap();
    app.press("role:menuitemcheckbox[Show weekends]").unwrap();
    app.press("role:menuitemcheckbox[Show week numbers]")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(&cell(5), TIMEOUT).unwrap();
    app.wait_for(&cell(4)).unwrap();
    app.press("role:tab[Week]").unwrap();
    app.wait_for("Week 1").unwrap();
    assert!(!has(&app, "id:calendar-day-2030-01-05"));
    drop(app);

    let mut cfg_app = open_titled(dir.path(), "Dec 30, 2029 – Jan 5, 2030");
    cfg_app.wait_for("Week 1").unwrap();
    assert!(!has(&cfg_app, "id:calendar-day-2030-01-05"));
}

fn roster_file(path: &Path, items: &[(&str, &str)]) {
    let events=items.iter().map(|(uid,day)| format!("BEGIN:VEVENT\r\nUID:{uid}@office\r\nSUMMARY:Shift {uid}\r\nDTSTART:203001{day}T090000Z\r\nDTEND:203001{day}T110000Z\r\nEND:VEVENT")).collect::<Vec<_>>().join("\r\n");
    std::fs::write(
        path,
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}\r\nEND:VCALENDAR\r\n"),
    )
    .unwrap();
}

#[test]
fn reimporting_one_schedule_rechecks_the_preview_and_applies_only_a_chosen_shift() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("source.ics");
    roster_file(&path, &[("A", "02"), ("B", "05"), ("C", "07")]);
    let mut app = open(dir.path());
    let import = |app: &mut Headless, path: &Path| {
        app.on_open_dialog(vec![path.to_owned()]).unwrap();
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Import .ics file…").unwrap();
    };
    app.answer_dialogs_myself();
    import(&mut app, &path);
    app.wait_until("review schedule", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import new events".to_owned()))
        .unwrap();
    app.wait_for("Imported 3 events").unwrap();
    let find = |title: &str| {
        stored(dir.path())
            .into_iter()
            .find(|event| event.summary == title)
            .unwrap()
    };
    let mut a = find("Shift A");
    let b = find("Shift B");
    let c = find("Shift C");
    roster_file(&path, &[("A", "03"), ("B", "06")]);
    let other = dir.path().join("other.ics");
    roster_file(&other, &[("A", "03"), ("B", "06")]);
    import(&mut app, &other);
    app.wait_for("No events added. 2 already present, 0 invalid or unsupported.")
        .unwrap();
    import(&mut app, &path);
    app.wait_for("text:/^2 changed/").unwrap();
    app.wait_for("text:/Wednesday, Jan 2, 2030/").unwrap();
    app.wait_for("text:/Thursday, Jan 3, 2030/").unwrap();
    assert!(!app.screen().enabled("role:button[Apply (0)]").unwrap());
    press_option(&mut app, "role:switch[Apply this change]");
    a.reminders = vec![EventReminder { minutes_before: 45 }];
    database(dir.path()).update_calendar_event(&a).unwrap();
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("text:/^Nothing was saved/").unwrap();
    assert_eq!(find("Shift A"), a);
    app.press("role:button[Cancel]").unwrap();
    import(&mut app, &path);
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Next schedule item]");
    app.wait_for("text:/^ID · B@office/").unwrap();
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let moved = find("Shift A");
    assert_eq!(moved.id, a.id);
    assert_eq!(moved.start.seconds, a.start.seconds + DAY);
    assert_eq!(moved.reminders, a.reminders);
    assert_eq!(find("Shift B"), b);
    assert_eq!(find("Shift C"), c);
}

#[test]
fn a_phone_uses_a_named_schedule_for_renamed_downloads() {
    let dir = tempdir().unwrap();
    offer_calendar(dir.path(), false);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.idiom = Idiom::Phone;
    cfg.environment.os = Os::Android;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Date and calendars]");
    for (name, day, action) in [
        ("week.ics", "02", "Add this event"),
        ("new-name.ics", "03", "Apply this change"),
    ] {
        let path = dir.path().join(name);
        roster_file(&path, &[("D", day)]);
        app.on_open_dialog(vec![path]).unwrap();
        press_option(&mut app, "role:button[Actions for Personal]");
        app.press("Import or update a schedule…").unwrap();
        app.wait_for("label:Schedule name").unwrap();
        if day == "02" {
            app.type_text("label:Schedule name", "Duty roster").unwrap();
        } else {
            press_option(&mut app, "role:button[Choose an existing schedule]");
            app.press("role:menuitemradio[Duty roster]").unwrap();
        }
        press_option(&mut app, "role:button[Choose file]");
        press_option(&mut app, &format!("role:switch[{action}]"));
        press_option(&mut app, "role:button[Apply (1)]");
        app.wait_for_gone("role:button[Apply (1)]", TIMEOUT)
            .unwrap();
    }
    drop(app);
    let events = stored(dir.path());
    assert_eq!(events.len(), 1);
    assert_eq!(
        events.first().unwrap().start.seconds,
        at(2 * 24 + 9).seconds
    );
}

#[test]
fn calendar_file_preview_can_be_cancelled_and_a_second_import_keeps_the_original() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("source.ics");
    std::fs::write(&path,"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review@office\r\nSUMMARY:Review\r\nDTSTART:20300101T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").unwrap();
    let mut app = open(dir.path());
    app.on_open_dialog(vec![path]).unwrap();
    let import = |app: &mut Headless| {
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Import .ics file…").unwrap();
    };
    app.answer_dialogs_myself();
    for action in ["Cancel", "Import new events"] {
        let before = app.screen().dialogs().len();
        import(&mut app);
        app.wait_until("a review before inserting", TIMEOUT, |screen| {
            screen.dialogs().len() > before
        })
        .unwrap();
        assert!(stored(dir.path()).is_empty());
        app.answer_dialog(DialogAnswer::Press(action.to_owned()))
            .unwrap();
    }
    app.wait_for("Imported 1 event").unwrap();
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("role:button[Delete]").unwrap();
    app.press("role:button[Delete]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    app.wait_for(UNDO).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(REVIEW).unwrap();
    // Undo keeps the original UID, so importing the same file still skips it.
    import(&mut app);
    app.wait_for("No events added. 1 already present, 0 invalid or unsupported.")
        .unwrap();
    let target = dir.path().join("export.ics");
    app.on_save_dialog(Some(target.clone())).unwrap();
    app.press("role:button[Actions for Personal]").unwrap();
    app.press("Export calendar…").unwrap();
    app.wait_for("Calendar file saved").unwrap();
    let text = std::fs::read_to_string(target).unwrap();
    assert_eq!(text.matches("UID:review@office").count(), 1);
    drop(app);
    assert_eq!(stored(dir.path()).len(), 1);
}

#[test]
fn editing_one_imported_occurrence_preserves_its_people_zones_and_series_defaults_on_export() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("original.ics");
    std::fs::write(
        &source,
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
        BEGIN:VEVENT\r\nUID:review@office\r\nSUMMARY:Review\r\nLOCATION:Room A\r\n\
        DTSTART;TZID=America/New_York:20300101T090000\r\n\
        DTEND;TZID=America/New_York:20300101T100000\r\n\
        RRULE:FREQ=DAILY;COUNT=3\r\n\
        ATTENDEE;CN=Ada:mailto:ada@example.org\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:review@office\r\nRECURRENCE-ID:20300102T140000Z\r\n\
        SUMMARY:Tokyo call\r\nDTSTART;TZID=Asia/Tokyo:20300102T180000\r\n\
        DTEND;TZID=Asia/Tokyo:20300102T190000\r\n\
        ATTENDEE;CN=Bo;PARTSTAT=ACCEPTED:mailto:bo@example.org\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n",
    )
    .unwrap();
    let moved = "role:button[/^9:00 AM – 10:00 AM, Tokyo call, /]";
    let import = |dir: &Path, source| {
        let mut app = open(dir);
        app.on_open_dialog(vec![source]).unwrap();
        app.answer_dialogs_myself();
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Import .ics file…").unwrap();
        app.wait_until("review import", TIMEOUT, |screen| {
            !screen.dialogs().is_empty()
        })
        .unwrap();
        app.answer_dialog(DialogAnswer::Press("Import new events".to_owned()))
            .unwrap();
        app.wait_for(moved).unwrap();
        app
    };
    let mut app = import(dir.path(), source);
    edit(&mut app, moved);
    app.type_text("label:Description", "Bring notes").unwrap();
    save(&mut app);
    // The meeting changed its notes only. A later series edit should still
    // supply the room and alarms for this occurrence and the others.
    edit(
        &mut app,
        "role:button[/^2:00 PM – 3:00 PM, Review, Room A, /] >> nth=0",
    );
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.clear("label:Location").unwrap();
    app.type_text("label:Location", "Room B").unwrap();
    app.press("role:button[Reminder: 10 minutes before]")
        .unwrap();
    app.press("30 minutes before").unwrap();
    save(&mut app);
    app.wait_for("role:button[/^9:00 AM – 10:00 AM, Tokyo call, Room B, /]")
        .unwrap();
    let target = dir.path().join("edited.ics");
    app.on_save_dialog(Some(target.clone())).unwrap();
    for answer in ["Cancel", "Save as .ics file"] {
        let asked = app.screen().dialogs().len();
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Export calendar…").unwrap();
        app.wait_until("review addresses before exporting", TIMEOUT, |screen| {
            screen.dialogs().len() > asked
        })
        .unwrap();
        assert!(!target.exists());
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
    }
    app.wait_for("Calendar file saved").unwrap();
    drop(app);
    let other = tempdir().unwrap();
    let mut app = import(other.path(), target);
    app.press(moved).unwrap();
    app.wait_for("Bring notes").unwrap();
    app.wait_for("30 minutes before").unwrap();
    app.wait_for("Asia/Tokyo · Wednesday, Jan 2, 2030, 6:00 PM – 7:00 PM")
        .unwrap();
    drop(app);
    let events = stored(other.path());
    assert_eq!(events.len(), 1);
    let event = events.first().unwrap();
    assert_eq!(event.attendees.first().unwrap().address, "ada@example.org");
    assert_eq!(event.location.as_deref(), Some("Room B"));
    assert_eq!(event.overrides.len(), 1);
    let change = event.overrides.first().unwrap();
    assert_eq!(change.recurrence_id, at(24 + 14));
    assert_eq!(change.location, None);
    assert_eq!(change.reminders, None);
    assert_eq!(change.description.as_deref(), Some("Bring notes"));
    let attendee = change.attendees.first().unwrap();
    assert_eq!(attendee.address, "bo@example.org");
    assert_eq!(attendee.status, ParticipationStatus::Accepted);
    let zone = EventZone::Named("Asia/Tokyo".to_owned());
    assert_eq!(change.start.as_ref().unwrap().zone, zone);
    assert_eq!(change.end.as_ref().unwrap().zone, zone);
}

#[test]
fn search_combines_attendees_and_place_and_reveals_the_right_month() {
    let dir = tempdir().unwrap();
    {
        let mut db = database(dir.path());
        let calendar = personal(&mut db);
        for (index, title) in ["Design", "Planning"].into_iter().enumerate() {
            let mut event = hour_long(calendar, title, 24 * 36 + 9 + i64::try_from(index).unwrap());
            event.location = Some("Room 4".to_owned());
            if index == 0 {
                event
                    .attendees
                    .push(person("dev@example.org", ParticipationStatus::Accepted));
            }
            db.insert_calendar_event(&event).unwrap();
        }
    }
    let mut app = open(dir.path());
    app.press_key("mod+f").unwrap();
    app.wait_for("label:Search visible calendars").unwrap();
    app.type_text("label:Search visible calendars", "room dev@")
        .unwrap();
    app.wait_for("1 event").unwrap();
    app.press("role:button[Search next year]").unwrap();
    app.wait_for("No matches this year. Try another year or a different search.")
        .unwrap();
    app.press("role:button[Search previous year]").unwrap();
    app.wait_for("1 event").unwrap();
    app.press("role:button[Show “Design” in calendar, Feb 6, 2030 · 9:00 AM – 10:00 AM · Personal · Room 4]")
        .unwrap();
    app.wait_for("February 2030").unwrap();
    app.press("role:button[Find events]").unwrap();
    let row = "role:button[Planning · Feb 6, 2030 · 10:00 AM – 11:00 AM · Personal · Room 4]";
    app.wait_for(row).unwrap();
    app.press(row).unwrap();
    app.wait_for("text:Edit event").unwrap();
    app.wait_for("label:Title").unwrap();
}

#[test]
fn calendar_search_distinguishes_overnight_shifts_and_uses_the_local_year_for_all_day_dates() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let day = |d| EventTime {
        all_day: true,
        ..at(d * 24)
    };
    for (name, first, after) in [("Last year", -1_i64, 0_i64), ("Leave", 0, 2)] {
        db.insert_calendar_event(&CalendarEvent {
            start: day(first),
            end: day(after),
            ..hour_long(calendar, name, 0)
        })
        .unwrap();
    }
    db.insert_calendar_event(&series(calendar, "Shift", 9, "FREQ=DAILY;COUNT=2"))
        .unwrap();
    drop(db);
    // 09:00 UTC is 23:00 here and these two shifts both end at midnight.
    let mut app = start_in(dir.path(), 1200.0, 800.0, "Pacific/Kiritimati");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app.press("role:button[Find events]").unwrap();
    app.wait_for("3 events").unwrap();
    app.wait_for("role:button[Leave · Jan 1 – 2, 2030 · All day · Personal]")
        .unwrap();
    app.wait_for("role:button[Shift · Jan 1 – 2, 2030 · 11:00 PM – 12:00 AM · Personal]")
        .unwrap();
    app.wait_for("role:button[Shift · Jan 2 – 3, 2030 · 11:00 PM – 12:00 AM · Personal]")
        .unwrap();
    assert!(!has(&app, "role:button[/^Last year · /]"));
    app.press(
        "role:button[Show “Shift” in calendar, Jan 2 – 3, 2030 · 11:00 PM – 12:00 AM · Personal]",
    )
    .unwrap();
    app.wait_for_gone("label:Search visible calendars", TIMEOUT)
        .unwrap();
    app.press_key("d").unwrap();
    app.wait_for("Wednesday, Jan 2, 2030").unwrap();
}

#[test]
fn biweekly_meetings_validate_the_count_and_keep_it_through_a_series_edit() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Planning meeting").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Every other week").unwrap();
    let count = "label:Total occurrences (including the first, blank for no limit)";
    app.wait_for(count).unwrap();
    app.type_text(count, "0").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/Enter a positive whole number/")
        .unwrap();
    app.clear(count).unwrap();
    app.type_text(count, "2").unwrap();
    save(&mut app);
    let row = "role:button[/^9:00 AM – 10:00 AM, Planning meeting, Personal, /]";
    app.wait_until("exactly two occurrences", TIMEOUT, |screen| {
        screen.count(row).is_ok_and(|count| count == 2)
    })
    .unwrap();
    edit(&mut app, &format!("{row} >> nth=1"));
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for(count).unwrap();
    assert_eq!(app.screen().input_text(count).unwrap(), Some("2"));
    app.type_text("label:Location", "Room 2").unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events
        .iter()
        .find(|e| e.summary == "Planning meeting")
        .unwrap();
    assert_eq!(
        event.recurrence.as_deref(),
        Some("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;COUNT=2")
    );
}

#[test]
fn a_foreign_series_can_end_on_its_own_first_date_even_when_it_is_already_tomorrow_here() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let own = personal(&mut db);
    let evening = |hour: i64| EventTime {
        zone: EventZone::Named("America/New_York".to_owned()),
        ..at(7 * 24 + hour)
    };
    let original = db
        .insert_calendar_event(&CalendarEvent {
            start: evening(2),
            end: evening(3),
            ..series(own, "Late review", 0, "FREQ=WEEKLY;BYDAY=MO,TH")
        })
        .unwrap();
    drop(db);
    let mut app = start_in(dir.path(), 1200.0, 800.0, "Asia/Shanghai");
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let call = "role:button[10:00 AM – 11:00 AM, Late review, Personal, Tuesday, Jan 8, 2030]";
    edit(&mut app, call);
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("Weekdays and the end date use America/New_York. The preview shows local times.")
        .unwrap();
    press_option(&mut app, "label:End date");
    let date = "role:button[2030-01-07]";
    assert!(app.screen().enabled(date).unwrap());
    app.press(date).unwrap();
    app.wait_for("text:/^Tuesday, Jan 8, 2030, 10:00 AM/")
        .unwrap();
    save(&mut app);
    drop(app);
    let saved = database(dir.path())
        .calendar_event(original.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.start, original.start);
    assert_eq!(
        saved.recurrence.as_deref(),
        Some("FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=20300108T045959Z")
    );
}

#[test]
fn selected_weekdays_preview_and_keep_the_last_day_through_a_series_edit() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Support round").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Selected weekdays").unwrap();
    for day in ["Monday", "Wednesday", "Friday", "Tuesday"] {
        press_option(&mut app, &format!("role:switch[{day}]"));
    }
    press_option(&mut app, "role:button[Start on Wednesday, Jan 2, 2030]");
    press_option(&mut app, "label:End date");
    app.press("role:button[2030-01-11]").unwrap();
    app.wait_for("text:/^Friday, Jan 11, 2030, 9:00 AM/")
        .unwrap();
    save(&mut app);
    let row = "role:button[/^9:00 AM – 10:00 AM, Support round, Personal, /]";
    app.wait_until("all five dates including the end date", TIMEOUT, |screen| {
        screen.count(row).is_ok_and(|count| count == 5)
    })
    .unwrap();
    edit(&mut app, &format!("{row} >> nth=1"));
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_for("role:button[Repeat: Selected weekdays]")
        .unwrap();
    app.wait_for("text:/^Friday, Jan 11, 2030, 9:00 AM/")
        .unwrap();
    app.type_text("label:Location", "Studio").unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events
        .iter()
        .find(|e| e.summary == "Support round")
        .unwrap();
    assert_eq!(event.start.seconds, NEW_YEAR + DAY + 9 * HOUR);
    assert_eq!(
        event.recurrence.as_deref(),
        Some("FREQ=WEEKLY;BYDAY=MO,WE,FR;UNTIL=20300111T235959Z")
    );
}

#[test]
fn a_phone_can_preview_and_save_a_last_friday_meeting() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    personal(&mut db);
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(NEW).unwrap();
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Monthly wrap-up").unwrap();
    press_option(&mut app, "role:button[Repeat: Does not repeat]");
    app.press("Monthly by weekday").unwrap();
    press_option(&mut app, "role:button[In the month: First]");
    app.press("Last").unwrap();
    press_option(&mut app, "role:button[Day of the week: Tuesday]");
    app.press("Friday").unwrap();
    press_option(&mut app, "role:button[Start on Friday, Jan 25, 2030]");
    app.wait_for("text:/^Friday, Feb 22, 2030, 9:00 AM/")
        .unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events
        .iter()
        .find(|e| e.summary == "Monthly wrap-up")
        .unwrap();
    assert_eq!(event.start.seconds, NEW_YEAR + 24 * DAY + 9 * HOUR);
    assert_eq!(event.recurrence.as_deref(), Some("FREQ=MONTHLY;BYDAY=-1FR"));
}

#[test]
fn weekday_meeting_skips_the_weekend_and_counts_the_first_day() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Morning round").unwrap();
    app.press("role:button[Repeat: Does not repeat]").unwrap();
    app.press("Every weekday").unwrap();
    app.type_text(
        "label:Total occurrences (including the first, blank for no limit)",
        "5",
    )
    .unwrap();
    save(&mut app);
    let row = "role:button[/^9:00 AM – 10:00 AM, Morning round, Personal, /]";
    app.wait_until("five meeting days", TIMEOUT, |screen| {
        screen.count(row).is_ok_and(|count| count == 5)
    })
    .unwrap();
    drop(app);
    let events = stored(dir.path());
    let event = events
        .iter()
        .find(|e| e.summary == "Morning round")
        .unwrap();
    assert_eq!(
        event.recurrence.as_deref(),
        Some("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;COUNT=5")
    );
}

#[test]
fn local_participants_are_reviewed_before_saving_without_sending_mail() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Review").unwrap();
    app.press("role:button[Participants (0)]").unwrap();
    app.wait_for("label:Email addresses").unwrap();
    app.type_text("label:Email addresses", "ada@work.test, malformed")
        .unwrap();
    app.press("role:button[Add addresses]").unwrap();
    app.wait_for("Check address 2. No addresses from this paste were added.")
        .unwrap();
    assert!(has(&app, "role:button[Apply list (0)]"));
    app.clear("label:Email addresses").unwrap();
    app.type_text(
        "label:Email addresses",
        "Ada <ada@work.test>; ADA@work.test, bo@work.test",
    )
    .unwrap();
    app.press("role:button[Add addresses]").unwrap();
    app.wait_for("Duplicate addresses skipped · 1").unwrap();
    app.press("role:button[Edit participant bo@work.test]")
        .unwrap();
    app.wait_for("label:Display name").unwrap();
    app.type_text("label:Display name", "Bo").unwrap();
    app.press("role:radio[Optional]").unwrap();
    app.press("role:button[Done]").unwrap();
    app.wait_for("role:button[Apply list (2)]").unwrap();
    app.press("role:button[Apply list (2)]").unwrap();
    app.wait_for("role:button[Participants (2)]").unwrap();
    assert!(stored(dir.path()).is_empty());
    app.press("role:button[Participants (2)]").unwrap();
    app.wait_for("role:button[Remove participant ada@work.test]")
        .unwrap();
    app.press("role:button[Remove participant ada@work.test]")
        .unwrap();
    app.wait_for("role:button[Apply list (1)]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("role:button[Participants (2)]").unwrap();
    save(&mut app);
    app.wait_for(REVIEW).unwrap();
    edit(&mut app, REVIEW);
    app.press("role:button[Participants (2)]").unwrap();
    app.wait_for("role:button[Remove participant ada@work.test]")
        .unwrap();
    app.press("role:button[Remove participant ada@work.test]")
        .unwrap();
    app.press("role:button[Apply list (1)]").unwrap();
    app.wait_for(SAVE).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events.first().unwrap();
    assert_eq!(event.attendees.len(), 1);
    let bo = event.attendees.first().unwrap();
    assert_eq!(bo.address, "bo@work.test");
    assert_eq!(bo.name.as_deref(), Some("Bo"));
    assert_eq!(bo.role, ParticipantRole::Optional);
    assert_eq!(bo.status, ParticipationStatus::NeedsAction);
    assert!(!bo.rsvp);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn a_phone_can_pick_a_saved_contacts_secondary_address_and_review_it_locally() {
    use fluxmail_engine::{ContactState, StoredContact};
    use fluxmail_proto::{Contact, ContactEmail, ContactFields, ContactId};

    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    db.insert_account_with_identity(&NewAccount {
        display_name: "Bo".to_owned(),
        address: EmailAddress::parse("bo@example.org").unwrap(),
    })
    .unwrap();
    db.insert_contact(&StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name: "Ada".to_owned(),
                emails: ["ada@home.test", "ada@work.test"]
                    .into_iter()
                    .map(|address| ContactEmail {
                        address: address.to_owned(),
                        label: None,
                    })
                    .collect(),
                ..Default::default()
            },
            uid: "ada".to_owned(),
            collected: false,
            uses: 0,
            last_used: None,
            source: None,
        },
        members: None,
        link: None,
        vcard: None,
        state: ContactState::Clean,
    })
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(NEW).unwrap();
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Planning").unwrap();
    let open = "role:button[Participants (0)]";
    let by = bounds(&app, open).origin.y - px(220.0);
    if by > px(0.0) {
        app.scroll(open, by).unwrap();
    }
    app.press(open).unwrap();
    app.wait_for("role:button[Contacts]").unwrap();
    app.press("role:button[Contacts]").unwrap();
    let work = "role:button[ada@work.test, Ada]";
    app.wait_for(work).unwrap();
    app.press(work).unwrap();
    app.press("role:button[Add selected (1)]").unwrap();
    app.wait_for("role:button[Edit participant ada@work.test]")
        .unwrap();
    let apply = "role:button[Apply list (1)]";
    let layout = app.screen().layout(apply).unwrap().unwrap();
    assert!(
        !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
        "{layout:?}"
    );
    app.press(apply).unwrap();
    app.wait_for(SAVE).unwrap();
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    let event = events.first().unwrap();
    assert_eq!(event.attendees.len(), 1);
    let selected = event.attendees.first().unwrap();
    assert_eq!(selected.name.as_deref(), Some("Ada"));
    assert_eq!(selected.address, "ada@work.test");
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn editing_a_moved_meetings_roster_never_replaces_the_series_list() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let ada = person("ada@example.org", ParticipationStatus::Accepted);
    let bo = person("bo@example.org", ParticipationStatus::Tentative);
    db.insert_calendar_event(&CalendarEvent {
        attendees: vec![ada.clone()],
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(24 + 9),
            start: Some(at(24 + 11)),
            end: None,
            summary: Some("Later".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: vec![bo],
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        }],
        ..series(calendar, "Review", 9, "FREQ=DAILY;COUNT=3")
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let moved = "role:button[/^11:00 AM – 12:00 PM, Later, Personal, /]";
    app.wait_for(moved).unwrap();
    edit(&mut app, moved);
    app.press("role:button[Participants (2)]").unwrap();
    app.wait_for("role:button[Remove participant ada@example.org]")
        .unwrap();
    app.press("role:button[Remove participant ada@example.org]")
        .unwrap();
    app.press("role:button[Apply list (1)]").unwrap();
    app.wait_for("role:button[Participants (1)]").unwrap();

    // Changing scope cannot apply a one-day change to everybody.
    app.answer_dialogs_myself();
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    app.wait_until("confirm switching", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_until("keep this event", TIMEOUT, |screen| {
        screen.enabled(SAVE).unwrap_or_default()
    })
    .unwrap();
    assert!(has(&app, "role:button[Edit: This event]"));
    // Wait for the calendar to display the changed occurrence before
    // opening it again. The old and new times are deliberately the same.
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Project review").unwrap();
    save(&mut app);
    let current = "role:button[/^11:00 AM – 12:00 PM, Project review, Personal, /]";
    app.wait_for(current).unwrap();
    app.press(current).unwrap();
    app.wait_for("label:bo@example.org: Tentatively accepted")
        .unwrap();
    assert!(!has(&app, "text:ada@example.org"));
    app.press(EDIT).unwrap();
    app.wait_for("role:button[Participants (1)]").unwrap();
    app.press("role:button[Participants (1)]").unwrap();
    app.wait_for("role:button[Remove participant bo@example.org]")
        .unwrap();
    app.press("role:button[Remove participant bo@example.org]")
        .unwrap();
    app.press("role:button[Apply list (0)]").unwrap();
    app.wait_for("role:button[Participants (0)]").unwrap();
    save(&mut app);
    drop(app);
    let after = stored(dir.path());
    let event = after.first().unwrap();
    assert_eq!(event.attendees, [ada]);
    let change = event.overrides.first().unwrap();
    assert_eq!(change.recurrence_id, at(24 + 9));
    assert_eq!(change.start, Some(at(24 + 11)));
    assert_eq!(change.summary.as_deref(), Some("Project review"));
    assert!(change.replace_attendees && change.attendees.is_empty());
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn a_new_invitation_reviews_a_moved_local_meeting_without_sending_or_changing_the_series() {
    use fluxmail_proto::{GmailSettings, ServerSettings};

    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    db.insert_identity(
        account.id,
        &IdentityFields {
            name: "Projects".into(),
            address: EmailAddress::parse("project@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: false,
            signature_position: Default::default(),
        },
    )
    .unwrap();
    let calendar = personal(&mut db);
    let original = db
        .insert_calendar_event(&CalendarEvent {
            location: Some("https://meet.example.org/join".into()),
            description: Some("Confidential objectives".into()),
            organizer: Some(person("chair@example.org", ParticipationStatus::Accepted)),
            attendees: vec![person("master@example.org", ParticipationStatus::Accepted)],
            overrides: vec![EventOverride {
                transparent: None,
                recurrence_id: at(9),
                start: Some(at(15)),
                end: Some(at(17)),
                summary: Some("Evening launch".into()),
                location: None,
                description: None,
                reminders: None,
                cancelled: false,
                replace_attendees: true,
                inherit_answers: false,
                invited_addresses: Vec::new(),
                attendees: vec![
                    person("project@example.org", ParticipationStatus::Accepted),
                    person("guest@example.org", ParticipationStatus::NeedsAction),
                    Participant {
                        role: ParticipantRole::Optional,
                        ..person("copy@example.org", ParticipationStatus::NeedsAction)
                    },
                    person("away@example.org", ParticipationStatus::Declined),
                ],
                message: None,
            }],
            ..series(calendar, "Planning", 9, "FREQ=WEEKLY;COUNT=3")
        })
        .unwrap();
    drop(db);
    let mut app = start_in(dir.path(), 1200.0, 800.0, "Asia/Shanghai");
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/, Evening launch, /]";
    app.wait_for(event).unwrap();
    app.right_click(event).unwrap();
    app.press("role:menuitem[New invitation]").unwrap();
    app.wait_for("role:button[Organizer: project@example.org · ada@example.org]")
        .unwrap();
    app.wait_for("Selected · 2").unwrap();
    app.wait_for("role:button[copy@example.org, Optional]")
        .unwrap();
    app.wait_for("role:button[guest@example.org, Required]")
        .unwrap();
    assert!(!has(&app, "text:master@example.org"));
    let toggle = "role:switch[Include location or meeting link]";
    assert_eq!(
        app.screen().accessibility_state(toggle).unwrap().checked,
        Some(nsh_core::Checked::False)
    );
    let texts = app.screen().texts().join("\n");
    for when in [
        "Jan 1, 2030",
        "Jan 2, 2030",
        "11:00 PM",
        "1:00 AM",
        "UTC+08:00",
    ] {
        assert!(texts.contains(when), "{texts}");
    }
    assert!(!texts.contains("Confidential objectives"));
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    app.press("role:button[Open draft]").unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Evening launch")
    );
    app.wait_for("role:button[Edit meeting]").unwrap();
    app.wait_for("role:button[Remove guest@example.org]")
        .unwrap();
    app.wait_for("role:button[Remove copy@example.org]")
        .unwrap();
    for excluded in ["master", "away", "chair", "project"] {
        assert!(!has(
            &app,
            &format!("role:button[Remove {excluded}@example.org]")
        ));
    }
    app.press("role:button[Edit meeting]").unwrap();
    app.wait_for("text:/^No other overlaps on your visible calendars/")
        .unwrap();
    app.press("role:button[Cancel]").unwrap();
    drop(app);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    assert_eq!(stored(dir.path()), [original]);
}

#[test]
fn removing_an_invitation_forgets_only_its_calendar_exclusion_even_after_undo_and_reopening() {
    let dir = tempdir().unwrap();
    let calendar = offer_calendar(dir.path(), false);
    let original = database(dir.path())
        .insert_calendar_event(&CalendarEvent {
            attendees: vec![person(
                "guest@example.org",
                ParticipationStatus::NeedsAction,
            )],
            ..hour_long(calendar, "Roadmap", 9)
        })
        .unwrap();
    // The next new meeting is at 9 as well, so its title, guest and time
    // will match the original. They are not an association with its event.
    let launch = || {
        let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
        cfg.clock =
            Clock::manual(UNIX_EPOCH + Duration::from_secs((NEW_YEAR + 8 * HOUR).unsigned_abs()));
        Headless::start(cfg).unwrap()
    };
    let mut app = launch();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/, Roadmap, /]";
    app.wait_for(event).unwrap();
    app.right_click(event).unwrap();
    app.press("role:menuitem[New invitation]").unwrap();
    app.wait_for("role:button[Open draft]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    let edit = "role:button[Edit meeting]";
    let add = "role:button[Add meeting…]";
    let remove = "role:button[Remove meeting]";
    let clear = "text:/^No other overlaps on your visible calendars/";
    let conflict = "Other events at this time on your visible calendars · 1";
    let switch_tabs = |app: &mut Headless| {
        app.press("role:tablist[Places] >> role:tab[Calendar]")
            .unwrap();
        app.wait_for_gone("label:Subject", TIMEOUT).unwrap();
        app.press("role:tab[Roadmap]").unwrap();
        app.wait_for("role:button[Remove guest@example.org]")
            .unwrap();
        assert_eq!(
            app.screen().input_text("label:Subject").unwrap(),
            Some("Roadmap")
        );
    };
    app.wait_for(edit).unwrap();
    app.type_text("label:Message", "Please join").unwrap();
    switch_tabs(&mut app);
    app.press(edit).unwrap();
    app.wait_for(clear).unwrap();
    app.answer_dialogs_myself();
    for answer in ["Cancel", "Remove meeting"] {
        app.wait_until("can remove the meeting", TIMEOUT, |s| {
            s.enabled(remove) == Ok(true)
        })
        .unwrap();
        app.wait_for(clear).unwrap();
        choose_reply(
            &mut app,
            remove,
            "Remove the meeting from this message?",
            "This removes the invitation.",
            answer,
        );
    }
    app.wait_for(add).unwrap();
    switch_tabs(&mut app);
    app.press(add).unwrap();
    app.wait_for(conflict).unwrap();
    app.press("role:button[Add meeting]").unwrap();
    app.wait_for(edit).unwrap();
    switch_tabs(&mut app);
    app.wait_for("Please join").unwrap();
    choose_reply(
        &mut app,
        "role:button[Send]",
        "Organize this meeting as ada@example.org?",
        conflict,
        "Send invitation",
    );
    app.wait_for_gone(edit, TIMEOUT).unwrap();
    app.wait_for(UNDO).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(edit).unwrap();
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    app.press(edit).unwrap();
    app.wait_for(conflict).unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(remove, TIMEOUT).unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    drop(app);
    let mut app = launch();
    app.wait_for("role:button[Outbox]").unwrap();
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("role:button[Edit]").unwrap();
    app.press("role:button[Edit]").unwrap();
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(conflict).unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
}

#[test]
fn an_empty_local_meeting_on_a_phone_can_be_reviewed_cancelled_and_opened_as_a_draft() {
    use fluxmail_proto::{GmailSettings, ServerSettings};

    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    let calendar = personal(&mut db);
    let original = db
        .insert_calendar_event(&hour_long(calendar, "Planning", 9))
        .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/, Planning, /]";
    for cancel in [true, false] {
        app.wait_for(event).unwrap();
        app.press(event).unwrap();
        let invite = "role:button[New invitation]";
        app.wait_for(invite).unwrap();
        let layout = app.screen().layout(invite).unwrap().unwrap();
        assert!(
            !layout.clipped && !layout.hidden && layout.bounds.right() <= px(360.0),
            "{layout:?}"
        );
        assert!(layout.bounds.size.height >= px(48.0), "{layout:?}");
        app.press(invite).unwrap();
        app.wait_for("Add participants in the draft.").unwrap();
        let write = "role:button[Open draft]";
        assert!(app.screen().enabled(write).unwrap());
        if cancel {
            app.press("role:button[Close]").unwrap();
            app.wait_for_gone(write, TIMEOUT).unwrap();
            assert!(!has(&app, "label:Subject"));
        } else {
            app.press(write).unwrap();
            app.wait_for("label:Subject").unwrap();
            assert_eq!(
                app.screen().input_text("label:Subject").unwrap(),
                Some("Planning")
            );
            app.wait_for("role:button[Edit meeting]").unwrap();
        }
    }
    drop(app);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    assert_eq!(stored(dir.path()), [original]);
}

#[test]
fn a_preparation_alert_can_be_added_to_one_meeting_without_replacing_the_join_reminder() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let local = personal(&mut db);
    db.insert_calendar_event(&CalendarEvent {
        reminders: vec![EventReminder { minutes_before: 10 }],
        ..series(local, "Review", 48 + 9, "FREQ=WEEKLY;COUNT=2")
    })
    .unwrap();
    drop(db);
    let mut app = open(dir.path());
    let first = format!("{REVIEW} >> nth=0");
    app.wait_for(&first).unwrap();
    edit(&mut app, &first);
    app.press("role:button[Reminder: 10 minutes before]")
        .unwrap();
    app.press("role:menuitem[Manage reminders…]").unwrap();
    let input = "label:Time before the event";
    app.wait_for(input).unwrap();
    app.press("role:radio[Days]").unwrap();
    app.type_text(input, "29").unwrap();
    app.press("role:button[Add reminder]").unwrap();
    app.wait_for("Enter a whole number from 0 to 28 days, 672 hours or 40,320 minutes.")
        .unwrap();
    app.clear(input).unwrap();
    app.type_text(input, "1").unwrap();
    app.press("role:button[Add reminder]").unwrap();
    app.wait_for("role:button[Remove reminder · 1 day before]")
        .unwrap();
    app.press("role:radio[Hours]").unwrap();
    app.type_text(input, "24").unwrap();
    app.press("role:button[Add reminder]").unwrap();
    app.wait_for("This reminder is already on the list.")
        .unwrap();
    app.clear(input).unwrap();
    app.press("role:button[Apply (2)]").unwrap();
    app.wait_for("1 day before · 10 minutes before").unwrap();

    // The quick single choice needs explicit approval to erase the list.
    app.answer_dialogs_myself();
    app.press("role:button[Reminder: Custom]").unwrap();
    app.press("role:menuitemradio[30 minutes before]").unwrap();
    app.wait_until("replacement warning", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_until("keep both alerts", TIMEOUT, |screen| {
        screen.enabled(SAVE).unwrap_or_default()
    })
    .unwrap();
    assert!(has(&app, "1 day before · 10 minutes before"));
    save(&mut app);
    drop(app);

    let events = stored(dir.path());
    let event = events.first().unwrap();
    let join = EventReminder { minutes_before: 10 };
    assert_eq!(event.reminders, [join]);
    let change = event.overrides.first().unwrap();
    assert_eq!(change.recurrence_id, at(48 + 9));
    assert_eq!(
        change.reminders,
        Some(vec![
            join,
            EventReminder {
                minutes_before: 1440
            }
        ])
    );
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn a_phone_can_cancel_and_apply_individual_reminder_edits() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    db.insert_account_with_identity(&NewAccount {
        display_name: "Ada".to_owned(),
        address: EmailAddress::parse("ada@example.org").unwrap(),
    })
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for(NEW).unwrap();
    app.press(NEW).unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "Workshop").unwrap();
    let open = "role:button[Reminder: 10 minutes before]";
    for cancel in [true, false] {
        app.wait_for(open).unwrap();
        let layout = app.screen().layout(open).unwrap().unwrap();
        if layout.clipped || layout.hidden {
            app.scroll(open, layout.bounds.origin.y - px(220.0))
                .unwrap();
        }
        app.press(open).unwrap();
        app.press("role:menuitem[Manage reminders…]").unwrap();
        let remove = "role:button[Remove reminder · 10 minutes before]";
        app.wait_for(remove).unwrap();
        app.press(remove).unwrap();
        app.wait_for("No reminders for this event.").unwrap();
        if cancel {
            app.press("role:button[Cancel]").unwrap();
            continue;
        }
        app.type_text("label:Time before the event", "45").unwrap();
        app.press("role:button[Add reminder]").unwrap();
        let apply = "role:button[Apply (1)]";
        let layout = app.screen().layout(apply).unwrap().unwrap();
        assert!(
            !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
            "{layout:?}"
        );
        app.press(apply).unwrap();
        app.wait_for("45 minutes before").unwrap();
    }
    save(&mut app);
    drop(app);
    let events = stored(dir.path());
    assert_eq!(
        events.first().unwrap().reminders,
        [EventReminder { minutes_before: 45 }]
    );
}

#[test]
fn closing_the_reminder_list_returns_the_keyboard_to_its_field() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.wait_for(NEW).unwrap();
    app.press(NEW).unwrap();
    let field = "role:button[Reminder: 10 minutes before]";
    let manage = "role:menuitem[Manage reminders…]";
    let add = "role:button[Add reminder]";
    app.wait_for(field).unwrap();
    for leave in ["Cancel", "Escape"] {
        app.press(field).unwrap();
        app.wait_for(manage).unwrap();
        app.run_for(Duration::from_millis(300)).unwrap();
        app.press(manage).unwrap();
        app.wait_for(add).unwrap();
        if leave == "Escape" {
            app.press_key("escape").unwrap();
        } else {
            app.press("role:button[Cancel]").unwrap();
        }
        app.wait_for_gone(add, TIMEOUT).unwrap();
        assert!(focused(&app, field), "after {leave}");
    }
}

#[test]
fn find_a_time_leaves_room_before_and_after_invitations_but_only_saves_meeting_time() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let mut db = database(dir.path());
        let calendar = personal(&mut db);
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".into(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap();
        let shared = invitations(&mut db, "Invitations", Some(account.id));
        db.insert_calendar_event(&hour_long(calendar, "Morning update", 9))
            .unwrap();
        for (name, hour, answer) in [
            ("Daily review", 11, ParticipationStatus::Tentative),
            ("Optional lunch", 12, ParticipationStatus::Declined),
        ] {
            db.insert_calendar_event(&CalendarEvent {
                start: EventTime {
                    seconds: at(hour).seconds + 20 * 60,
                    ..at(hour)
                },
                organizer: Some(person("bo@work.test", ParticipationStatus::Accepted)),
                attendees: vec![person("ada@example.org", answer)],
                ..hour_long(shared, name, hour)
            })
            .unwrap();
        }
        drop(db);

        let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
        if phone {
            cfg.environment.idiom = Idiom::Phone;
            cfg.environment.os = Os::Android;
            cfg.viewport = Size::new(px(360.0), px(640.0));
        }
        let mut app = Headless::start(cfg).unwrap();
        app.wait_for("role:tab[Calendar]").unwrap();
        app.press("role:tab[Calendar]").unwrap();
        app.wait_for(NEW).unwrap();
        app.press(NEW).unwrap();
        app.wait_for("label:Title").unwrap();
        app.type_text("label:Title", "Workshop").unwrap();
        app.press("role:button[Find a time]").unwrap();
        app.wait_for("role:button[Use Tuesday, Jan 1, 2030, 10:00 AM – 11:00 AM]")
            .unwrap();
        let press = |app: &mut Headless, selector: &str| {
            app.wait_for(selector).unwrap();
            let layout = app.screen().layout(selector).unwrap().unwrap();
            if layout.clipped || layout.hidden {
                app.scroll(selector, layout.bounds.origin.y - px(230.0))
                    .unwrap();
            }
            let layout = app.screen().layout(selector).unwrap().unwrap();
            assert!(!layout.clipped && !layout.hidden, "{selector}: {layout:?}");
            assert!(
                !phone || layout.bounds.right() <= px(360.0),
                "{selector}: {layout:?}"
            );
            app.press(selector).unwrap();
        };
        press(&mut app, "role:button[Meeting gaps]");
        press(&mut app, "role:button[Before meeting: None]");
        app.press("role:menuitemradio[15 min]").unwrap();
        app.wait_for_gone("role:menuitemradio[15 min]", TIMEOUT)
            .unwrap();
        let short = "role:button[Use Tuesday, Jan 1, 2030, 10:15 AM – 11:15 AM]";
        app.wait_for(short).unwrap();
        press(&mut app, "role:button[After meeting: None]");
        app.press("role:menuitemradio[10 min]").unwrap();
        app.wait_for_gone(short, TIMEOUT).unwrap();
        let slot = "role:button[Use Tuesday, Jan 1, 2030, 12:15 PM – 1:15 PM]";
        press(&mut app, slot);
        app.wait_for_gone(slot, TIMEOUT).unwrap();
        save(&mut app);
        drop(app);

        let events = stored(dir.path());
        assert_eq!(events.len(), 4);
        let meeting = events
            .iter()
            .find(|entry| entry.summary == "Workshop")
            .unwrap();
        assert_eq!(meeting.start.seconds, at(12).seconds + 15 * 60);
        assert_eq!(meeting.end.seconds, at(13).seconds + 15 * 60);
        assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    }
}

fn unverified_check_in_claim(dir: &Path) -> CalendarEvent {
    use fluxmail_proto::{GmailSettings, ServerSettings};

    let mut db = database(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    db.insert_identity(
        account.id,
        &IdentityFields {
            name: "Support".into(),
            address: EmailAddress::parse("support@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: false,
            signature_position: Default::default(),
        },
    )
    .unwrap();
    let calendar = invitations(&mut db, "Invites", Some(account.id));
    let attendee = |address: &str| person(address, ParticipationStatus::NeedsAction);
    let guests = vec![
        attendee("lee@example.org"),
        attendee("sam@example.org"),
        person("accepted@example.org", ParticipationStatus::Accepted),
        person("declined@example.org", ParticipationStatus::Declined),
        attendee("ada@example.org"),
    ];
    db.insert_calendar_event(&CalendarEvent {
        description: Some("Confidential".into()),
        organizer: Some(person("support@example.org", ParticipationStatus::Accepted)),
        attendees: vec![attendee("series-only@example.org")],
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(9),
            start: Some(at(14)),
            end: Some(at(15)),
            summary: Some("Launch review".into()),
            location: None,
            description: None,
            reminders: None,
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: guests.iter().map(|guest| guest.address.clone()).collect(),
            attendees: guests,
            message: None,
            cancelled: false,
        }],
        ..series(calendar, "Weekly", 9, "FREQ=WEEKLY;COUNT=3")
    })
    .unwrap()
}

// Exercise the real submission and calendar mirror, then reopen the
// temporary database in the UI. No network or system credentials.
mod meeting_submission {
    use super::*;
    use fluxmail_engine::{
        Engine, EngineOptions, Envelope, Interrupt, Login, PopConnector, PopSession, RemoteError,
        RemoteErrorKind, SecretSlot, Secrets, SecretsError, Submission, SubmissionFeatures,
        Submitter,
    };
    use fluxmail_proto::{
        Auth, ComposeId, Correspondent, Draft, Endpoint, GmailSettings, InvitationMethod,
        NewInvitation, Pop3Retention, Pop3Settings, Security, ServerSettings,
    };
    use std::sync::{Arc, mpsc};

    struct Offline;

    impl Secrets for Offline {
        fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
            Ok(matches!(slot, SecretSlot::Password(_)).then(|| "test".to_owned()))
        }
        fn set(&self, _: SecretSlot, _: &str) -> Result<(), SecretsError> {
            Ok(())
        }
        fn delete(&self, _: SecretSlot) -> Result<(), SecretsError> {
            Ok(())
        }
    }

    impl PopConnector for Offline {
        fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn PopSession>, RemoteError> {
            Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "offline inbox",
            ))
        }
    }

    #[derive(Clone)]
    struct Mail {
        submitted: mpsc::Sender<(Envelope, Vec<u8>)>,
        closed: mpsc::Sender<()>,
    }
    impl Submitter for Mail {
        fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn Submission>, RemoteError> {
            Ok(Box::new(self.clone()))
        }
    }
    impl Submission for Mail {
        fn features(&self) -> SubmissionFeatures {
            SubmissionFeatures::default()
        }

        fn send(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError> {
            self.submitted
                .send((envelope.clone(), message.to_vec()))
                .map_err(|_| RemoteError::new(RemoteErrorKind::Unreachable, "test receiver gone"))
        }

        fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
            None
        }
        fn quit(&mut self) {
            self.closed.send(()).unwrap();
        }
    }

    pub(super) fn check_in_meeting(dir: &Path) -> CalendarEvent {
        sent_meeting(dir, false)
    }

    pub(super) fn sent_meeting(dir: &Path, keep_route: bool) -> CalendarEvent {
        let mut db = database(dir);
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".into(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap();
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: 1,
            security: Security::Tls,
        };
        db.set_account_settings(
            account.id,
            &ServerSettings::Pop3(Pop3Settings {
                incoming: endpoint.clone(),
                outgoing: endpoint,
                username: "ada@example.org".to_owned(),
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            }),
        )
        .unwrap();
        let from = db
            .insert_identity(
                account.id,
                &IdentityFields {
                    name: "Support".into(),
                    address: EmailAddress::parse("support@example.org").unwrap(),
                    reply_to: None,
                    signature: String::new(),
                    signature_html: None,
                    is_default: false,
                    signature_position: Default::default(),
                },
            )
            .unwrap();
        invitations(&mut db, "Invites", Some(account.id));
        let mut services = fluxmail_host::services(Box::new(db), Box::new(Offline), false, None);
        let (submitted, deliveries) = mpsc::channel();
        let (closed, quit) = mpsc::channel();
        services.submitter = Box::new(Mail { submitted, closed });
        services.pop3 = Box::new(Offline);
        let engine = Engine::new(services, EngineOptions::default());
        let guests = [
            "lee@example.org",
            "sam@example.org",
            "accepted@example.org",
            "declined@example.org",
            "ada@example.org",
        ];
        let draft = Draft {
            compose: ComposeId(1),
            account: account.id,
            identity: Some(from.id),
            expected_sender: Some(from.address.as_str().to_owned()),
            expected_mailbox: None,
            to: guests
                .iter()
                .map(|address| Correspondent {
                    address: (*address).to_owned(),
                    name: None,
                })
                .collect(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Launch review".to_owned(),
            text: None,
            html: None,
            attachments: Vec::new(),
            reply_of: None,
            forward_of: None,
            request_receipt: false,
            protection: None,
            dsn: None,
            require_tls: false,
            priority: None,
            sensitivity: None,
            reply_to: None,
            headers: Vec::new(),
            deliver_by: None,
            invitation: Some(NewInvitation {
                method: InvitationMethod::Request,
                uid: None,
                sequence: 0,
                summary: None,
                recurrence: None,
                location: None,
                description: Some("Confidential".to_owned()),
                start: at(14),
                end: Some(at(15)),
                attendees: guests
                    .iter()
                    .map(|address| person(address, ParticipationStatus::NeedsAction))
                    .collect(),
            }),
        };
        engine
            .execute(fluxmail_proto::Command::SendMessage {
                draft,
                replaces: None,
            })
            .unwrap();
        quit.recv_timeout(TIMEOUT).unwrap();
        drop(engine);
        let (envelope, message) = deliveries.try_recv().unwrap();
        assert!(deliveries.try_recv().is_err());
        assert_eq!(envelope.from, "support@example.org");
        assert_eq!(envelope.recipients.len(), guests.len());
        let request = fluxmail_engine::parse::invitation(&message).unwrap();
        assert_eq!(request.method, InvitationMethod::Request);
        assert_eq!(request.attendees.len(), guests.len());
        for address in guests {
            assert!(envelope.recipients.iter().any(|to| to == address));
            assert!(request.attendees.iter().any(|to| to.address == address));
        }

        let mut db = database(dir);
        assert!(db.outbox(None).unwrap().is_empty());
        let mut events = db.calendar_events(NEW_YEAR, NEW_YEAR + DAY).unwrap();
        assert_eq!(events.len(), 1);
        let mut event = events.pop().unwrap();
        assert!(
            db.invitation_proof(account.id, &event.uid, "")
                .unwrap()
                .is_some()
        );
        let mut record = db.invitation(account.id, &event.uid, "").unwrap().unwrap();
        for guest in event
            .attendees
            .iter_mut()
            .chain(record.attendees.iter_mut().map(|row| &mut row.participant))
        {
            guest.status = match guest.address.as_str() {
                "accepted@example.org" => ParticipationStatus::Accepted,
                "declined@example.org" => ParticipationStatus::Declined,
                _ => ParticipationStatus::NeedsAction,
            };
        }
        assert!(db.put_invitation(&record).unwrap());
        assert!(db.update_calendar_event(&event).unwrap());
        // The headless client has no credentials. Older check-in tests
        // deliberately reopen with another route. Formal updates must not.
        if !keep_route {
            db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
                .unwrap();
        }
        event
    }
}

use meeting_submission::check_in_meeting;

fn open_meeting_card(app: &mut Headless) {
    app.wait_for("role:tab[Calendar]").unwrap();
    // A desktop with an open draft also has a Calendar workspace tab.
    let rail = "role:tablist[Places] >> role:tab[Calendar]";
    app.press(if has(app, rail) {
        rail
    } else {
        "role:tab[Calendar]"
    })
    .unwrap();
    let meeting = "role:button[/, Launch review, /]";
    app.wait_for(meeting).unwrap();
    app.press(meeting).unwrap();
    app.wait_for("role:button[Email participants]").unwrap();
}

fn open_meeting_mail(app: &mut Headless) {
    open_meeting_card(app);
    app.press("role:button[Email participants]").unwrap();
}

const MANAGE_MEETING: &str = "role:button[Update or cancel meeting]";
const CHANGE_MEETING: &str = "role:button[Review update]";
const CANCEL_MEETING: &str = "role:button[Cancel meeting…]";

fn open_organizer(app: &mut Headless) {
    open_meeting_card(app);
    press_option(app, MANAGE_MEETING);
    app.wait_for(CHANGE_MEETING).unwrap();
    app.wait_for("Organizer · support@example.org · ada@example.org")
        .unwrap();
}

fn check_queued_revision(
    dir: &Path,
    original: &CalendarEvent,
    method: fluxmail_proto::InvitationMethod,
) -> fluxmail_proto::Invitation {
    let db = database(dir);
    let outbox = db.outbox(None).unwrap();
    let [mail] = outbox.as_slice() else {
        panic!("expected only the reviewed change: {outbox:?}")
    };
    assert!(!mail.item.accepted);
    assert_eq!(mail.item.compose, fluxmail_proto::ComposeId(0));
    assert_eq!(mail.envelope.from, "support@example.org");
    assert_eq!(mail.envelope.recipients.len(), original.attendees.len());
    for guest in &original.attendees {
        assert!(mail.envelope.recipients.contains(&guest.address));
    }
    let raw = db.outbox_raw(mail.item.id).unwrap().unwrap();
    let parsed = fluxmail_engine::parse::invitation(&raw).unwrap();
    let body = fluxmail_engine::parse::body(fluxmail_proto::MessageId::new(0), &raw);
    assert!(!body.text.unwrap().contains("Private appointment"));
    assert_eq!(parsed.summary.as_deref(), Some("Launch review"));
    assert_eq!(parsed.method, method);
    assert_eq!(parsed.uid, original.uid);
    assert_eq!(parsed.sequence, 1);
    assert_eq!(parsed.description, original.description);
    assert_eq!(
        db.calendar_event(original.id).unwrap().as_ref(),
        Some(original)
    );
    parsed
}

#[test]
fn a_meeting_update_reviews_the_original_list_and_queues_only_the_final_choice() {
    let dir = tempdir().unwrap();
    let original = meeting_submission::sent_meeting(dir.path(), true);
    let mut db = database(dir.path());
    let local = db
        .calendars()
        .unwrap()
        .into_iter()
        .find(|calendar| calendar.kind == CalendarKind::Local)
        .map_or_else(|| personal(&mut db), |calendar| calendar.id);
    db.insert_calendar_event(&hour_long(local, "Private appointment", 16))
        .unwrap();
    drop(db);
    let mut app = start(dir.path(), 1200.0, 800.0);
    open_organizer(&mut app);
    app.press(CHANGE_MEETING).unwrap();
    app.wait_for("Change the time or location to review an update.")
        .unwrap();
    app.press("label:Starts").unwrap();
    app.wait_for("label:Time").unwrap();
    app.type_text("label:Time", "330").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Time", TIMEOUT).unwrap();
    app.type_text("label:Location", "Studio").unwrap();
    app.press(CHANGE_MEETING).unwrap();
    let send = "role:button[Send update]";
    app.wait_for(send).unwrap();
    app.wait_for("Original guests · 5").unwrap();
    app.wait_for("Updated location · Studio").unwrap();
    app.wait_for("text:/Overlaps “Private appointment”/")
        .unwrap();
    app.wait_for("text:/^Updated · Tuesday, Jan 1, 2030, 3:30 PM/")
        .unwrap();
    app.wait_for("text:Confidential").unwrap();
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    app.press_key("escape").unwrap();
    app.wait_for(CHANGE_MEETING).unwrap();
    assert_eq!(
        app.screen().input_text("label:Location").unwrap(),
        Some("Studio")
    );
    app.press(CHANGE_MEETING).unwrap();
    press_option(&mut app, send);
    app.wait_for_gone(send, TIMEOUT).unwrap();
    drop(app);
    let update = check_queued_revision(
        dir.path(),
        &original,
        fluxmail_proto::InvitationMethod::Request,
    );
    assert_eq!(update.start.unwrap().seconds, NEW_YEAR + 15 * HOUR + 1800);
    assert_eq!(update.end.unwrap().seconds, NEW_YEAR + 16 * HOUR + 1800);
    assert_eq!(update.location.as_deref(), Some("Studio"));
    let mut outbox = start(dir.path(), 1200.0, 800.0);
    outbox.wait_for("role:button[Outbox]").unwrap();
    outbox.press("role:button[Outbox]").unwrap();
    outbox.wait_for("Meeting update · Launch review").unwrap();
    drop(outbox);
    let mut again = start(dir.path(), 1200.0, 800.0);
    open_meeting_card(&mut again);
    again.wait_for("text:/A change is in the Outbox/").unwrap();
    assert!(!has(&again, MANAGE_MEETING));
}

#[test]
fn phone_cancellation_requires_confirmation_and_keeps_the_meeting_while_offline() {
    let dir = tempdir().unwrap();
    let original = meeting_submission::sent_meeting(dir.path(), true);
    let mut cfg = config(dir.path(), 360.0, 640.0, "Asia/Tokyo");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    open_organizer(&mut app);
    app.wait_for("text:/Original · Tuesday, Jan 1, 2030, 11:00 PM/")
        .unwrap();
    press_option(&mut app, CANCEL_MEETING);
    let send = "role:button[Send cancellation]";
    app.wait_for(send).unwrap();
    app.wait_for("Original guests · 5").unwrap();
    press_option(&mut app, "role:button[Back]");
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
    press_option(&mut app, CANCEL_MEETING);
    app.wait_for(send).unwrap();
    let layout = app.screen().layout(send).unwrap().unwrap();
    assert!(layout.bounds.right() <= px(360.0) && !layout.clipped);
    app.press(send).unwrap();
    app.wait_for_gone(send, TIMEOUT).unwrap();
    drop(app);
    let cancel = check_queued_revision(
        dir.path(),
        &original,
        fluxmail_proto::InvitationMethod::Cancel,
    );
    assert_eq!(cancel.start, Some(original.start));
    assert_eq!(cancel.end, Some(original.end));
}

#[test]
fn a_cancellation_that_may_have_arrived_has_no_retry_and_explains_removal() {
    use fluxmail_proto::{Failure, FailureKind, OutboxState};

    let dir = tempdir().unwrap();
    let original = meeting_submission::sent_meeting(dir.path(), true);
    let mut app = start(dir.path(), 1200.0, 800.0);
    open_organizer(&mut app);
    press_option(&mut app, CANCEL_MEETING);
    let send = "role:button[Send cancellation]";
    app.wait_for(send).unwrap();
    press_option(&mut app, send);
    app.wait_for_gone(send, TIMEOUT).unwrap();
    drop(app);

    let mut db = database(dir.path());
    let rows = db.outbox(None).unwrap();
    let [row] = rows.as_slice() else {
        panic!("expected one cancellation")
    };
    let id = row.item.id;
    db.set_outbox_progress(
        id,
        Some(&OutboxState::Failed(Failure::new(
            FailureKind::Unconfirmed,
            "no answer",
        ))),
        Some(&fluxmail_engine::OutboxPhase::Submitting),
    )
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.answer_dialogs_myself();
    app.wait_for("role:button[More mailbox actions]").unwrap();
    app.press("role:button[More mailbox actions]").unwrap();
    app.press("role:menuitem[Outbox…]").unwrap();
    app.wait_for("Meeting cancellation · Launch review")
        .unwrap();
    app.wait_for("Sending not confirmed").unwrap();
    app.wait_for("text:/Guests may already have this notice/")
        .unwrap();
    assert!(!has(&app, "role:button[Retry]"));
    assert!(!has(&app, "role:button[Edit]"));
    let remove = "role:button[Remove…]";
    app.wait_for(remove).unwrap();
    choose_reply(
        &mut app,
        remove,
        "Remove “Meeting cancellation · Launch review” from the outbox?",
        "no longer be able to update or cancel",
        "Cancel",
    );
    assert!(database(dir.path()).outbox_entry(id).unwrap().is_some());
    app.wait_until("ready to review removal again", TIMEOUT, |screen| {
        screen.enabled(remove) == Ok(true)
    })
    .unwrap();
    choose_reply(
        &mut app,
        remove,
        "Remove “Meeting cancellation · Launch review” from the outbox?",
        "won’t recall it",
        "Remove from outbox",
    );
    app.wait_for_gone(remove, TIMEOUT).unwrap();
    drop(app);
    let db = database(dir.path());
    assert!(db.outbox_entry(id).unwrap().is_none());
    assert_eq!(db.calendar_event(original.id).unwrap(), Some(original));
}

#[test]
fn a_newer_version_while_reviewing_a_meeting_blocks_its_cancellation() {
    let dir = tempdir().unwrap();
    let original = meeting_submission::sent_meeting(dir.path(), true);
    let mut app = start(dir.path(), 1200.0, 800.0);
    open_organizer(&mut app);
    press_option(&mut app, CANCEL_MEETING);
    let send = "role:button[Send cancellation]";
    app.wait_for(send).unwrap();
    let mut db = database(dir.path());
    let account = db.accounts().unwrap().first().unwrap().id;
    let mut changed = db.invitation(account, &original.uid, "").unwrap().unwrap();
    changed.sequence += 1;
    db.put_invitation(&changed).unwrap();
    drop(db);
    app.press(send).unwrap();
    app.wait_for(
        "The meeting or sending account changed. Reopen the meeting to check the latest details.",
    )
    .unwrap();
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

fn start_check_in(app: &mut Headless) {
    open_meeting_mail(app);
    app.wait_for("role:button[Ask about attendance]").unwrap();
    app.press("role:button[Ask about attendance]").unwrap();
    app.wait_for("Choose one guest").unwrap();
    app.wait_for("role:button[lee@example.org, No reply recorded]")
        .unwrap();
    assert!(!app.screen().enabled("role:button[Draft email]").unwrap());
}

#[test]
fn unverified_organizer_claims_keep_ordinary_mail_but_never_offer_attendance_check_ins() {
    let dir = tempdir().unwrap();
    let original = unverified_check_in_claim(dir.path());
    let mut app = start(dir.path(), 1200.0, 800.0);
    open_meeting_mail(&mut app);
    let choose = "role:button[From: Choose a sender]";
    app.wait_for(choose).unwrap();
    assert!(!has(&app, "role:button[Ask about attendance]"));
    assert!(!app.screen().enabled("role:button[Open draft]").unwrap());
    app.press(choose).unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.wait_for("role:button[From: ada@example.org]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    app.wait_for("label:Subject").unwrap();
    assert!(!has(&app, "role:button[Edit meeting]"));
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn attendance_check_ins_recheck_the_submitted_version_when_opening_the_draft() {
    let dir = tempdir().unwrap();
    let original = check_in_meeting(dir.path());
    let mut app = start(dir.path(), 1200.0, 800.0);
    start_check_in(&mut app);
    app.press("role:button[lee@example.org, No reply recorded]")
        .unwrap();
    app.wait_for("To · lee@example.org").unwrap();
    let mut db = database(dir.path());
    let account = db.accounts().unwrap().first().unwrap().id;
    let mut changed = db.invitation(account, &original.uid, "").unwrap().unwrap();
    changed.sequence += 1;
    assert!(db.put_invitation(&changed).unwrap());
    drop(db);
    app.press("role:button[Draft email]").unwrap();
    app.wait_for(
        "The meeting or sending account changed. Reopen the meeting to check the latest details.",
    )
    .unwrap();
    assert!(!has(&app, "label:Subject"));
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn attendance_check_ins_address_one_guest_and_reuse_the_open_draft() {
    let dir = tempdir().unwrap();
    let original = check_in_meeting(dir.path());
    let mut app = start(dir.path(), 1200.0, 800.0);
    start_check_in(&mut app);
    app.press("role:button[lee@example.org, No reply recorded]")
        .unwrap();
    app.wait_for("To · lee@example.org").unwrap();
    app.press("role:button[sam@example.org, No reply recorded]")
        .unwrap();
    app.wait_for("To · sam@example.org").unwrap();
    app.press("role:button[Draft email]").unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Can you attend Launch review?")
    );
    assert!(!has(&app, "role:button[Edit meeting]"));
    app.type_text("label:Message", "Keep my edits. ").unwrap();
    start_check_in(&mut app);
    app.press("role:button[lee@example.org, No reply recorded]")
        .unwrap();
    assert!(app.screen().enabled("role:button[Draft email]").unwrap());
    app.press("role:button[sam@example.org, No reply recorded]")
        .unwrap();
    app.wait_for("role:button[Review recent draft]").unwrap();
    app.press("role:button[Review recent draft]").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    let db = database(dir.path());
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    assert_eq!(draft.envelope.recipients, ["sam@example.org"]);
    assert!(draft.item.invitation_reply.is_none());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("text/calendar"));
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let text = message.body_text(0).unwrap();
    for expected in ["Keep my edits.", "2:00 PM", "3:00 PM", "UTC+00:00"] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("Confidential") && !text.contains("@example.org"));
}

#[test]
fn phone_attendance_check_ins_require_an_explicit_choice_and_allow_backing_out() {
    let dir = tempdir().unwrap();
    let original = check_in_meeting(dir.path());
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    start_check_in(&mut app);
    let guest = "role:button[lee@example.org, No reply recorded]";
    let layout = app.screen().layout(guest).unwrap().unwrap();
    if layout.hidden || layout.clipped {
        app.scroll(guest, layout.bounds.origin.y - px(230.0))
            .unwrap();
    }
    app.press(guest).unwrap();
    app.wait_for("To · lee@example.org").unwrap();
    let write = "role:button[Draft email]";
    let layout = app.screen().layout(write).unwrap().unwrap();
    assert!(
        !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
        "{layout:?}"
    );
    assert!(app.screen().enabled(write).unwrap());
    app.press(guest).unwrap();
    assert!(!app.screen().enabled(write).unwrap());
    app.press("role:button[Back]").unwrap();
    app.wait_for("role:button[Ask about attendance]").unwrap();
    app.press("role:button[Close]").unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [original]);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

const FOLLOW_UP: &str = "role:button[Follow up on this message]";
const SAVE_FOLLOW_UP: &str = "role:button[Save record]";
const FOLLOW_UP_SCOPE: &str = "Open the message’s follow-up?";

#[test]
fn meetings_with_the_same_mail_share_one_follow_up_and_keep_the_saved_project() {
    let dir = tempdir().unwrap();
    let mut app = open_weekly_invitation(dir.path());
    let original = stored(dir.path());
    let id = original.first().unwrap().message.unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let second = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 8, 2030/]";
    app.wait_for(second).unwrap();
    app.right_click(second).unwrap();
    let item = "role:menuitem[Follow up on this message]";
    app.wait_for(item).unwrap();
    app.answer_dialogs_myself();
    choose_reply(
        &mut app,
        item,
        FOLLOW_UP_SCOPE,
        "Tuesday, Jan 8, 2030",
        "Open follow-up",
    );
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    app.type_text("label:Project", "Launch").unwrap();
    app.type_text("label:Owner or contact", "Lee").unwrap();
    app.press("label:Due date").unwrap();
    app.press("role:button[2030-01-12]").unwrap();
    app.type_text("label:Note", "Share the estimate").unwrap();
    app.press(SAVE_FOLLOW_UP).unwrap();
    app.wait_for_gone(SAVE_FOLLOW_UP, TIMEOUT).unwrap();

    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.press(first).unwrap();
    app.wait_for(FOLLOW_UP).unwrap();
    choose_reply(
        &mut app,
        FOLLOW_UP,
        FOLLOW_UP_SCOPE,
        "All dates linked to this email share one follow-up.",
        "Open follow-up",
    );
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    for (field, expected) in [
        ("label:Project", "Launch"),
        ("label:Owner or contact", "Lee"),
        ("label:Note", "Share the estimate"),
    ] {
        assert_eq!(app.screen().input_text(field).unwrap(), Some(expected));
    }
    assert!(app.screen().matches("text:Jan 12").unwrap());
    assert!(!app.screen().matches("role:button[Close]").unwrap());
    app.press("role:button[Cancel]").unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), original);
    let db = database(dir.path());
    let record = db.message_record(id).unwrap().unwrap();
    assert!(record.other_tasks.is_empty());
    let task = record.task.unwrap();
    assert_eq!(task.project, "Launch");
    assert_eq!(task.person, "Lee");
    assert_eq!(task.note, "Share the estimate");
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn meeting_follow_up_on_a_phone_can_be_cancelled_and_rechecks_a_detached_invitation() {
    let dir = tempdir().unwrap();
    drop(open_weekly_invitation(dir.path()));
    let mut original = stored(dir.path()).into_iter().next().unwrap();
    let id = original.message.unwrap();
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let first = "role:button[/, Planning session, .*No reply yet, Tuesday, Jan 1, 2030/]";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    app.wait_for(FOLLOW_UP).unwrap();
    let layout = app.screen().layout(FOLLOW_UP).unwrap().unwrap();
    assert!(
        !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
        "{layout:?}"
    );
    app.answer_dialogs_myself();
    choose_reply(
        &mut app,
        FOLLOW_UP,
        FOLLOW_UP_SCOPE,
        "Project invitation",
        "Cancel",
    );
    assert!(!has(&app, SAVE_FOLLOW_UP));
    app.wait_for(FOLLOW_UP).unwrap();
    let count = app.screen().dialogs().len();
    app.press(FOLLOW_UP).unwrap();
    app.wait_until("review the linked email", TIMEOUT, |screen| {
        screen.dialogs().len() > count
    })
    .unwrap();
    // The series loses its source while the person is deciding.
    original.message = None;
    assert!(
        database(dir.path())
            .update_calendar_event(&original)
            .unwrap()
    );
    app.answer_dialog(DialogAnswer::Press("Open follow-up".into()))
        .unwrap();
    app.wait_for("Couldn’t open the follow-up").unwrap();
    assert!(!has(&app, SAVE_FOLLOW_UP));
    drop(app);
    assert!(
        database(dir.path())
            .message_record(id)
            .unwrap()
            .unwrap()
            .task
            .is_none()
    );
}

#[test]
fn a_reminders_dialog_opens_the_follow_up_of_the_linked_message() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let ids = daily_mail(
        &mut db,
        "ada@example.org",
        &[("Project invitation", NEW_YEAR + DAY, Open)],
    );
    let now = SystemClock.now();
    let meeting = active_meeting(&mut db, calendar, now);
    assert!(
        db.update_calendar_event(&CalendarEvent {
            recurrence: Some("FREQ=WEEKLY;COUNT=3".to_owned()),
            message: ids.first().copied(),
            ..meeting
        })
        .unwrap()
    );
    drop(db);
    let mut app = alarm_window(dir.path(), now, false);
    app.wait_for("role:button[Open event]").unwrap();
    app.press("role:button[Open event]").unwrap();
    app.wait_for(FOLLOW_UP).unwrap();
    app.answer_dialogs_myself();
    for choice in ["Cancel", "Open follow-up"] {
        app.wait_for("role:button[Remind later]").unwrap();
        choose_reply(
            &mut app,
            FOLLOW_UP,
            FOLLOW_UP_SCOPE,
            "Project invitation",
            choice,
        );
    }
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    assert!(!has(&app, "role:button[Remind later]"));
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Privately held")
    );
}

#[test]
fn the_calendar_keys_rest_while_a_dialog_covers_it() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    daily_mail(
        &mut db,
        "ada@example.org",
        &[("Review quote", NEW_YEAR + 12 * HOUR, Open)],
    );
    drop(db);
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Day plan]");
    let edit = "role:button[/^Edit follow-up for Review quote /]";
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    let search = "label:Search visible calendars";
    app.press_key("Meta+f").unwrap();
    app.run_for(Duration::from_millis(300)).unwrap();
    assert!(!has(&app, search));
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SAVE_FOLLOW_UP, TIMEOUT).unwrap();
    // The page is in front again, and so are its keys.
    app.press_key("Meta+f").unwrap();
    app.wait_for(search).unwrap();
}

#[test]
fn follow_up_never_invents_mail_for_an_unlinked_local_meeting() {
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    db.insert_calendar_event(&hour_long(calendar, "Review", 9))
        .unwrap();
    drop(db);
    let mut app = open(dir.path());
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("role:button[Use as template]").unwrap();
    assert!(!has(&app, FOLLOW_UP));
}

fn daily_mail(
    db: &mut SqliteStorage,
    address: &str,
    tasks: &[(&str, i64, fluxmail_proto::TaskStatus)],
) -> Vec<fluxmail_proto::MessageId> {
    use fluxmail_engine::{MailboxRecord, NewMessage};
    use fluxmail_proto::{Correspondent, MailTask, MailboxRole, MessageRecord};
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: address.into(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    let inbox = db
        .insert_mailbox(
            account.id,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox;
    let arrivals = tasks
        .iter()
        .enumerate()
        .map(|(index, (subject, _, _))| {
            let uid = u32::try_from(index + 1).unwrap();
            let raw = format!("From: team@example.org\r\nTo: {address}\r\nSubject: {subject}\r\nMessage-ID: <{uid}.{address}>\r\n\r\nOriginal message for {subject}\r\n");
            NewMessage {
                uid,
                subject: (*subject).to_owned(),
                date: NEW_YEAR - 30 * DAY - i64::from(uid),
                from: Some(Correspondent { name: None, address: "team@example.org".into() }),
                raw: Some(raw.into_bytes()),
                ..NewMessage::default()
            }
        })
        .collect();
    let inserted = db.insert_messages(inbox.id, arrivals).unwrap().added;
    assert_eq!(inserted.len(), tasks.len());
    for (row, &(_, due, status)) in inserted.iter().zip(tasks) {
        assert!(
            db.set_message_record(
                row.id,
                &MessageRecord {
                    task: Some(MailTask {
                        status,
                        due: Some(due),
                        project: "Privately held".to_owned(),
                        note: "Internal budget".to_owned(),
                        ..MailTask::default()
                    }),
                    ..MessageRecord::default()
                }
            )
            .unwrap()
        );
    }
    inserted.into_iter().map(|item| item.id).collect()
}

#[test]
fn day_plan_shows_only_visible_meetings_and_edits_the_original_scoped_follow_up() {
    use fluxmail_proto::TaskStatus::{Done, Open, Waiting};
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    let review = db
        .insert_calendar_event(&hour_long(calendar, "Review", 9))
        .unwrap();
    let hidden = db
        .insert_calendar("Hidden", KeywordHue::Blue, CalendarKind::Local, None, false)
        .unwrap();
    db.insert_calendar_event(&hour_long(hidden.id, "Hidden meeting", 10))
        .unwrap();
    let ids = daily_mail(
        &mut db,
        "ada@example.org",
        &[
            ("Brief for Lee", NEW_YEAR + 12 * HOUR, Open),
            ("Old request", NEW_YEAR - HOUR, Waiting),
            ("Already done", NEW_YEAR + HOUR, Done),
            ("Tomorrow at midnight", NEW_YEAR + DAY, Open),
        ],
    );
    daily_mail(
        &mut db,
        "sam@example.org",
        &[("Travel funding", NEW_YEAR + 14 * HOUR, Open)],
    );
    drop(db);
    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("role:button[Day plan]").unwrap();
    app.press_key("p").unwrap();
    app.wait_for("Visible calendars · 1").unwrap();
    app.wait_for(REVIEW).unwrap();
    app.wait_for("Mail due later today · 2").unwrap();
    app.wait_for("Overdue mail tasks · 1").unwrap();
    app.wait_for("text:Old request").unwrap();
    app.wait_for("text:Travel funding").unwrap();
    for text in [
        "Hidden meeting",
        "Already done",
        "Tomorrow at midnight",
        "Internal budget",
        "Privately held",
    ] {
        assert!(!has(&app, &format!("text:{text}")), "{text}");
    }
    app.press("role:button[Mail tasks · All local mail accounts]")
        .unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    let one = "role:button[Mail tasks · ada@example.org]";
    app.wait_for(one).unwrap();
    app.wait_for("Mail due later today · 1").unwrap();
    assert!(!has(&app, "text:Travel funding"));
    assert!(has(&app, REVIEW));
    let edit = "role:button[/^Edit follow-up for Brief for Lee .*12:00 PM/]";
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Internal budget")
    );
    app.press("label:Due date").unwrap();
    app.press("role:button[2030-01-02]").unwrap();
    app.press(SAVE_FOLLOW_UP).unwrap();
    app.wait_for_gone(SAVE_FOLLOW_UP, TIMEOUT).unwrap();
    app.wait_for("Mail due later today · 0").unwrap();
    app.press_key("right").unwrap();
    app.wait_for("Mail due this day · 2").unwrap();
    app.wait_for("text:Tomorrow at midnight").unwrap();
    assert!(has(&app, one));
    assert!(!has(&app, "text:Old request"));
    assert!(!has(&app, "Overdue mail tasks · 1"));
    app.press("role:button[Open original message Brief for Lee]")
        .unwrap();
    app.wait_for("text:/Original message for Brief for Lee/")
        .unwrap();
    drop(app);
    let db = database(dir.path());
    let changed = db
        .message_record(*ids.first().unwrap())
        .unwrap()
        .unwrap()
        .task
        .unwrap();
    assert_eq!(changed.due, Some(NEW_YEAR + 2 * DAY - 1));
    assert_eq!(changed.note, "Internal budget");
    assert_eq!(changed.project, "Privately held");
    assert_eq!(db.calendar_event(review.id).unwrap(), Some(review));
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn phone_day_plan_remains_usable_when_calendars_are_hidden_and_closes_to_the_agenda() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let hidden = db
        .insert_calendar(
            "Personal",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            false,
        )
        .unwrap();
    let event = db
        .insert_calendar_event(&hour_long(hidden.id, "Private review", 9))
        .unwrap();
    daily_mail(
        &mut db,
        "ada@example.org",
        &[("Review quote", NEW_YEAR + 12 * HOUR, Open)],
    );
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Date and calendars]");
    // At startup the engine also adds this account's invitation calendar.
    // Hide that one too and keep the same account's mail tasks in scope.
    press_option(&mut app, "role:switch[ada@example.org]");
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("text:/^All calendars are hidden/").unwrap();
    let edit = "role:button[/^Edit follow-up for Review quote /]";
    app.wait_for(edit).unwrap();
    let layout = app.screen().layout(edit).unwrap().unwrap();
    assert!(
        !layout.hidden && !layout.clipped && layout.bounds.right() <= px(360.0),
        "{layout:?}"
    );
    assert!(!has(&app, "text:Private review"));
    app.press(edit).unwrap();
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    app.press("role:button[Close]").unwrap();
    app.wait_for_gone(SAVE_FOLLOW_UP, TIMEOUT).unwrap();
    app.press("role:button[Close day plan]").unwrap();
    app.wait_for("Nothing planned").unwrap();
    assert!(!has(&app, edit));
    drop(app);
    assert_eq!(stored(dir.path()), [event]);
}

fn offer_calendar(dir: &Path, alias: bool) -> CalendarId {
    use fluxmail_proto::{GmailSettings, ServerSettings};

    let mut db = database(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    if alias {
        db.insert_identity(
            account.id,
            &IdentityFields {
                name: "Support".into(),
                address: EmailAddress::parse("support@example.org").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: Default::default(),
            },
        )
        .unwrap();
    }
    personal(&mut db)
}

fn press_option(app: &mut Headless, selector: &str) {
    app.wait_for(selector).unwrap();
    let layout = app.screen().layout(selector).unwrap().unwrap();
    if layout.clipped || layout.hidden {
        app.scroll(selector, layout.bounds.origin.y - px(230.0))
            .unwrap();
    }
    let layout = app.screen().layout(selector).unwrap().unwrap();
    assert!(!layout.clipped && !layout.hidden, "{selector}: {layout:?}");
    app.press(selector).unwrap();
}

fn offering_times(mut cfg: EngineConfig, phone: bool) -> Headless {
    if phone {
        cfg.viewport = Size::new(px(360.0), px(640.0));
        cfg.environment.os = Os::Android;
        cfg.environment.idiom = Idiom::Phone;
    }
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    if phone {
        press_option(&mut app, "role:button[Date and calendars]");
    }
    press_option(&mut app, "role:button[Offer times by email]");
    app.wait_for("role:button[Review (0/5)]").unwrap();
    app
}

const DRAFT_TIMES: &str = "role:button[Draft email]";

fn save_times(mut app: Headless, dir: &Path, phone: bool, from: &str) -> String {
    press_option(&mut app, DRAFT_TIMES);
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Meeting time options")
    );
    assert!(!has(&app, "role:button[Edit meeting]"));
    assert!(database(dir).outbox(None).unwrap().is_empty());
    if phone {
        app.press("role:button[More message actions]").unwrap();
        app.press("role:menuitem[Save draft]").unwrap();
    } else {
        app.press("role:button[Save draft]").unwrap();
    }
    app.wait_for("Draft saved").unwrap();
    drop(app);
    let db = database(dir);
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, from);
    assert!(draft.envelope.recipients.is_empty());
    assert!(draft.item.to.is_empty());
    assert!(draft.item.invitation_reply.is_none());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("text/calendar"));
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    message.body_text(0).unwrap().into_owned()
}

fn reserve_two_options(dir: &Path) -> CalendarId {
    let calendar = offer_calendar(dir, false);
    let mut app = offering_times(config(dir, 1200.0, 800.0, "UTC"), true);
    press_option(
        &mut app,
        "role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 9:30 AM]",
    );
    press_option(
        &mut app,
        "role:button[Use Wednesday, Jan 2, 2030, 9:00 AM – 9:30 AM]",
    );
    press_option(&mut app, "role:button[Review (2/5)]");
    press_option(&mut app, "role:switch[Hold these times on this device]");
    app.type_text("label:Private label", "Private review ID")
        .unwrap();
    press_option(&mut app, "role:button[Hold and draft]");
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Meeting time options")
    );
    assert!(!app.screen().texts().join(" ").contains("Private review ID"));
    drop(app);
    let db = database(dir);
    let held = db.calendar_holds(NEW_YEAR).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held.first().unwrap().slots.len(), 2);
    assert!(db.outbox(None).unwrap().is_empty());
    assert!(
        db.calendar_events(NEW_YEAR, NEW_YEAR + 7 * DAY)
            .unwrap()
            .is_empty()
    );
    calendar
}

#[test]
fn an_open_series_drops_an_underway_start_and_expired_reservation_in_the_second_local_hour() {
    let dir = tempdir().unwrap();
    let calendar = reserve_two_options(dir.path());
    // New York has two 01:30s. A 01:45 EDT meeting is still running
    // at the second 01:30, but its temporary reservation has expired.
    let first = NEW_YEAR + 306 * DAY + 5 * HOUR + 1800;
    let start = first + 900;
    {
        let mut db = database(dir.path());
        let prior = db.calendar_holds(NEW_YEAR).unwrap().pop().unwrap();
        let mut expiring = prior.clone();
        expiring.expires = first + 1200;
        for (slot, time) in expiring.slots.iter_mut().zip([start, start + DAY]) {
            slot.start = time;
            slot.end = time + 1800;
        }
        assert!(
            db.change_calendar_hold(NEW_YEAR, Some(&prior), Some(&expiring))
                .unwrap()
        );
        db.insert_calendar_event(&CalendarEvent {
            start: EventTime {
                seconds: start,
                ..at(0)
            },
            end: EventTime {
                seconds: start + 2 * HOUR,
                ..at(0)
            },
            ..series(calendar, "Fall review", 0, "FREQ=DAILY;COUNT=2")
        })
        .unwrap();
    }
    let mut cfg = config(dir.path(), 1200.0, 800.0, "America/New_York");
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(first.unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    edit(&mut app, "role:button[/, Fall review, /] >> nth=0");
    app.press("role:button[Edit: This event]").unwrap();
    app.press("All events").unwrap();
    let underway = "text:Sunday, Nov 3, 2030, 1:45 AM (UTC-04:00)";
    let upcoming = "text:Monday, Nov 4, 2030, 12:45 AM (UTC-05:00)";
    let overlap = "Conflicts with a time reserved in Offer times by email.";
    app.wait_for(underway).unwrap();
    app.wait_for(upcoming).unwrap();
    app.wait_for(overlap).unwrap();
    app.fast_forward(Duration::from_secs(3600)).unwrap();
    assert!(
        database(dir.path())
            .calendar_holds(first + HOUR)
            .unwrap()
            .is_empty()
    );
    app.wait_for_gone(underway, TIMEOUT).unwrap();
    app.wait_for_gone(overlap, TIMEOUT).unwrap();
    app.wait_for(upcoming).unwrap();
    assert!(!has(&app, underway));
    assert!(!has(&app, overlap));
    assert!(has(&app, SAVE));
}

#[test]
fn review_probe_open_invitation_drops_expired_conflicts() {
    let dir = tempdir().unwrap();
    let calendar = reserve_two_options(dir.path());
    let now = NEW_YEAR + 8 * HOUR;
    {
        let mut db = database(dir.path());
        let prior = db.calendar_holds(now).unwrap().pop().unwrap();
        let mut expiring = prior.clone();
        expiring.expires = now + 120;
        assert!(
            db.change_calendar_hold(now, Some(&prior), Some(&expiring))
                .unwrap()
        );
        db.insert_calendar_event(&CalendarEvent {
            attendees: vec![person(
                "guest@example.org",
                ParticipationStatus::NeedsAction,
            )],
            ..hour_long(calendar, "Roadmap", 9)
        })
        .unwrap();
    }
    let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(now.unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/, Roadmap, /]";
    app.wait_for(event).unwrap();
    app.right_click(event).unwrap();
    app.press("role:menuitem[New invitation]").unwrap();
    app.wait_for("role:button[Open draft]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    let edit = "role:button[Edit meeting]";
    let conflict = "Other events at this time on your visible calendars · 1";
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(conflict).unwrap();
    app.fast_forward(Duration::from_secs(60)).unwrap();
    assert!(has(&app, conflict));
    app.fast_forward(Duration::from_secs(180)).unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    assert!(
        database(dir.path())
            .calendar_holds(now + 240)
            .unwrap()
            .is_empty()
    );
    assert!(
        !has(&app, conflict),
        "Meeting editor still shows the expired reservation as a conflict"
    );
    app.wait_for("text:/^No other overlaps on your visible calendars/")
        .unwrap();
}

#[test]
fn private_time_holds_reopen_on_phone_and_keep_only_the_reviewed_unsent_meeting() {
    let dir = tempdir().unwrap();
    reserve_two_options(dir.path());
    let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "UTC"), true);
    app.wait_for("role:button[Use Tuesday, Jan 1, 2030, 9:30 AM – 10:00 AM]")
        .unwrap();
    press_option(&mut app, "role:button[Reserved times (1)]");
    app.wait_for("text:/^Private review ID/").unwrap();
    press_option(&mut app, "role:button[/^Review time Wednesday,/]");
    press_option(&mut app, "role:button[Choose and draft invitation]");
    app.wait_for("role:button[Edit meeting]").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Meeting invitation")
    );
    app.press("role:button[Edit meeting]").unwrap();
    app.wait_for("text:/^No other overlaps on your visible calendars/")
        .unwrap();
    drop(app);
    let db = database(dir.path());
    let kept = db
        .calendar_holds(NEW_YEAR)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(kept.slots.len(), 1);
    assert_eq!(kept.slots.first().unwrap().start, NEW_YEAR + DAY + 9 * HOUR);
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn a_new_overlap_keeps_every_option_until_the_user_releases_them() {
    let dir = tempdir().unwrap();
    let calendar = reserve_two_options(dir.path());
    let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "UTC"), false);
    press_option(&mut app, "role:button[Reserved times (1)]");
    press_option(&mut app, "role:button[/^Review time Tuesday,/]");
    let original = database(dir.path())
        .insert_calendar_event(&hour_long(calendar, "New booking", 9))
        .unwrap();
    press_option(&mut app, "role:button[Choose and draft invitation]");
    app.wait_for("text:/^Couldn’t reserve this time/").unwrap();
    assert!(!has(&app, "label:Subject"));
    assert_eq!(
        database(dir.path())
            .calendar_holds(NEW_YEAR)
            .unwrap()
            .first()
            .unwrap()
            .slots
            .len(),
        2
    );
    press_option(&mut app, "role:button[Release reservation…]");
    press_option(&mut app, "role:button[Release times]");
    app.wait_for_gone("role:button[Reserved times (1)]", TIMEOUT)
        .unwrap();
    app.wait_for("role:button[Use Wednesday, Jan 2, 2030, 9:00 AM – 9:30 AM]")
        .unwrap();
    drop(app);
    assert!(
        database(dir.path())
            .calendar_holds(NEW_YEAR)
            .unwrap()
            .is_empty()
    );
    assert_eq!(stored(dir.path()), [original]);
}

#[test]
fn london_can_offer_an_overnight_hour_to_shanghai_with_both_dates_in_the_draft() {
    let dir = tempdir().unwrap();
    offer_calendar(dir.path(), false);
    let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "Europe/London"), false);
    press_option(&mut app, "role:button[Duration: 30 min]");
    app.press("role:menuitemradio[60 min]").unwrap();
    app.wait_for_gone("role:menuitemradio[60 min]", TIMEOUT)
        .unwrap();
    press_option(&mut app, "role:switch[Compare working hours]");
    app.clear("label:Your hours").unwrap();
    app.type_text("label:Your hours", "00:00-02:00,22:00-24:00")
        .unwrap();
    app.clear("label:Their hours").unwrap();
    app.type_text("label:Their hours", "07:30-08:30").unwrap();
    let first = "role:button[/^Use Europe.London.*Tuesday, Jan 1, 2030, 11:30 PM.*Wednesday, Jan 2, 2030, 12:30 AM.*Asia.Shanghai.*7:30 AM.*8:30 AM/]";
    press_option(&mut app, first);
    app.wait_for_gone(first, TIMEOUT).unwrap();
    press_option(
        &mut app,
        "role:button[/^Use Europe.London.*Wednesday, Jan 2, 2030, 11:30 PM.*Thursday, Jan 3, 2030, 12:30 AM/]",
    );
    press_option(&mut app, "role:button[Review (2/5)]");
    let text = save_times(app, dir.path(), false, "ada@example.org");
    assert_eq!(text.matches("Europe/London").count(), 2, "{text}");
    assert_eq!(text.matches("Asia/Shanghai").count(), 2, "{text}");
    // Unfold the draft's format=flowed soft breaks within each date.
    let text = text.replace(" \r\n", " ");
    assert!(
        text.contains(
            "Tuesday, Jan 1, 2030, 11:30 PM – Wednesday, Jan 2, 2030, 12:30 AM (UTC+00:00)"
        ),
        "{text}"
    );
    assert!(text.contains("Wednesday, Jan 2, 2030, 7:30 AM (UTC+08:00) – Wednesday, Jan 2, 2030, 8:30 AM (UTC+08:00)"), "{text}");
}

#[test]
fn fixed_viewer_invitation_checks_a_floating_shift_at_its_local_time() {
    let dir = tempdir().unwrap();
    let calendar = offer_calendar(dir.path(), false);
    {
        let mut db = database(dir.path());
        let mut shift = hour_long(calendar, "Local support shift", 9);
        shift.start.zone = EventZone::Floating;
        shift.end.zone = EventZone::Floating;
        db.insert_calendar_event(&shift).unwrap();
        // A separate UTC appointment at 03:30 occupies 09:00 on this device.
        let mut event = hour_long(calendar, "Roadmap", 3);
        event.start.seconds += 1_800;
        event.end.seconds += 1_800;
        event.attendees.push(person(
            "guest@example.org",
            ParticipationStatus::NeedsAction,
        ));
        db.insert_calendar_event(&event).unwrap();
    }
    let mut app = start_in(dir.path(), 1200.0, 800.0, "GMT+05:30");
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    let event = "role:button[/, Roadmap, /]";
    app.wait_for(event).unwrap();
    app.right_click(event).unwrap();
    app.press("role:menuitem[New invitation]").unwrap();
    app.wait_for("role:button[Open draft]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    let edit = "role:button[Edit meeting]";
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for("Other events at this time on your visible calendars · 1")
        .unwrap();
    assert!(has(&app, "text:/Times are in UTC\\+05:30/"));
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn fixed_viewer_offsets_keep_floating_shifts_out_of_android_time_offers() {
    for (zone, offset) in [("GMT+05:30", 19_800), ("GMT-03:30", -12_600)] {
        let dir = tempdir().unwrap();
        let calendar = offer_calendar(dir.path(), false);
        let mut shift = hour_long(calendar, "Local shift", 9);
        shift.start.zone = EventZone::Floating;
        shift.end.zone = EventZone::Floating;
        shift.recurrence = Some("FREQ=DAILY;COUNT=2".into());
        database(dir.path()).insert_calendar_event(&shift).unwrap();
        let mut cfg = config(dir.path(), 360.0, 640.0, zone);
        let midnight = NEW_YEAR - offset;
        cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(midnight.unsigned_abs()));
        let mut app = offering_times(cfg, true);
        let free = "role:button[Use Tuesday, Jan 1, 2030, 10:00 AM – 10:30 AM]";
        app.wait_for(free).unwrap();
        assert!(!has(
            &app,
            "role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 9:30 AM]"
        ));
        press_option(&mut app, free);
        press_option(
            &mut app,
            "role:button[Use Wednesday, Jan 2, 2030, 10:00 AM – 10:30 AM]",
        );
        press_option(&mut app, "role:button[Review (2/5)]");
        press_option(&mut app, "role:switch[Hold these times on this device]");
        press_option(&mut app, "role:button[Hold and draft]");
        app.wait_for("label:Subject").unwrap();
        drop(app);
        let db = database(dir.path());
        let holds = db.calendar_holds(midnight).unwrap();
        let slots = &holds.first().unwrap().slots;
        assert_eq!(slots.first().unwrap().start, midnight + 10 * HOUR);
        assert_eq!(slots.last().unwrap().start, midnight + DAY + 10 * HOUR);
        assert!(db.outbox(None).unwrap().is_empty());
    }
}

#[test]
fn an_android_offset_zone_labels_both_overnight_dates_without_claiming_the_local_clock_is_utc() {
    for (offset, hours, london) in [
        ("+05:30", "18:15-18:45", "Tuesday, Jan 1, 2030, 6:15 PM"),
        ("-03:30", "03:15-03:45", "Wednesday, Jan 2, 2030, 3:15 AM"),
    ] {
        let dir = tempdir().unwrap();
        offer_calendar(dir.path(), false);
        let cfg = config(dir.path(), 1200.0, 800.0, &format!("GMT{offset}"));
        let mut app = offering_times(cfg, true);
        press_option(&mut app, "role:switch[Compare working hours]");
        app.clear("label:Your hours").unwrap();
        app.type_text("label:Your hours", "00:00-02:00,22:00-24:00")
            .unwrap();
        app.clear("label:Their hours").unwrap();
        app.type_text("label:Their hours", hours).unwrap();
        app.wait_for("role:button[/^Use .*Europe.London/]").unwrap();
        let screen = app.screen().texts().join(" ");
        assert!(
            screen.contains(&format!("Your time zone is UTC{offset}.")),
            "{screen}"
        );
        assert!(
            screen.contains(&format!("Times are in UTC{offset}.")),
            "{screen}"
        );
        let local = format!(
            "UTC{offset} · Tuesday, Jan 1, 2030, 11:45 PM (UTC{offset}) – Wednesday, Jan 2, 2030, 12:15 AM (UTC{offset})"
        );
        assert!(screen.contains(&local), "{screen}");
        press_option(
            &mut app,
            "role:button[/^Use UTC.*Tuesday, Jan 1, 2030, 11:45 PM.*Wednesday, Jan 2, 2030, 12:15 AM.*Europe.London/]",
        );
        press_option(
            &mut app,
            "role:button[/^Use UTC.*Wednesday, Jan 2, 2030, 11:45 PM.*Thursday, Jan 3, 2030, 12:15 AM.*Europe.London/]",
        );
        press_option(&mut app, "role:button[Review (2/5)]");
        let draft = save_times(app, dir.path(), true, "ada@example.org").replace(" \r\n", " ");
        let first = format!(
            "1. UTC{offset} · Tuesday, Jan 1, 2030, 11:45 PM – Wednesday, Jan 2, 2030, 12:15 AM (UTC{offset})"
        );
        assert!(draft.contains(&first), "{draft}");
        assert!(
            draft.contains(&format!("Europe/London · {london} (UTC+00:00)")),
            "{draft}"
        );
    }
}

#[test]
fn two_offices_on_a_phone_share_both_local_times_but_no_calendar_details() {
    let dir = tempdir().unwrap();
    offer_calendar(dir.path(), false);
    let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "Asia/Shanghai"), true);
    press_option(&mut app, "role:switch[Compare working hours]");
    app.clear("label:Other time zone").unwrap();
    app.type_text("label:Other time zone", "Nowhere/Zone")
        .unwrap();
    app.wait_for("text:/^Enter a different time zone/").unwrap();
    assert!(!has(&app, "role:button[/^Use Tuesday/]"));
    app.clear("label:Other time zone").unwrap();
    app.type_text("label:Other time zone", "Europe/London")
        .unwrap();
    press_option(
        &mut app,
        "role:button[/^Use Tuesday, Jan 1, 2030, 5:00 PM.*Europe.London.*9:00 AM/]",
    );
    press_option(
        &mut app,
        "role:button[/^Use Wednesday, Jan 2, 2030, 5:00 PM.*Europe.London.*9:00 AM/]",
    );
    press_option(&mut app, "role:button[Review (2/5)]");
    let text = save_times(app, dir.path(), true, "ada@example.org");
    assert_eq!(text.matches("Asia/Shanghai").count(), 2);
    assert_eq!(text.matches("Europe/London").count(), 2);
    assert!(text.contains("5:00 PM") && text.contains("UTC+08:00"));
    assert!(text.contains("9:00 AM") && text.contains("UTC+00:00"));
    assert!(text.contains("haven’t checked your calendar"));
    assert!(stored(dir.path()).is_empty());
}

#[test]
fn time_options_cross_weeks_and_share_only_the_reviewed_times_from_the_chosen_sender() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let calendar = offer_calendar(dir.path(), !phone);
        let original = database(dir.path())
            .insert_calendar_event(&CalendarEvent {
                description: Some("Private budget".into()),
                location: Some("https://meeting.example.org/internal".into()),
                attendees: vec![person("ceo@example.org", ParticipationStatus::Accepted)],
                ..hour_long(calendar, "Confidential", 9)
            })
            .unwrap();
        let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "UTC"), phone);
        assert!(!app.screen().enabled("role:button[Review (0/5)]").unwrap());
        press_option(
            &mut app,
            "role:button[Use Tuesday, Jan 1, 2030, 10:00 AM – 10:30 AM]",
        );
        press_option(&mut app, "role:button[Review (1/5)]");
        app.wait_for(DRAFT_TIMES).unwrap();
        assert!(!app.screen().enabled(DRAFT_TIMES).unwrap());
        press_option(&mut app, "role:button[Choose times]");
        press_option(
            &mut app,
            "role:button[Use Tuesday, Jan 1, 2030, 10:30 AM – 11:00 AM]",
        );
        press_option(&mut app, "role:button[Check next week]");
        press_option(
            &mut app,
            "role:button[Use Tuesday, Jan 8, 2030, 9:00 AM – 9:30 AM]",
        );
        press_option(&mut app, "role:button[Review (3/5)]");
        press_option(
            &mut app,
            "role:button[Remove Tuesday, Jan 1, 2030, 10:30 AM – 11:00 AM (UTC+00:00)]",
        );
        let from = if phone {
            "ada@example.org"
        } else {
            assert!(!app.screen().enabled(DRAFT_TIMES).unwrap());
            press_option(&mut app, "role:button[From: Choose a sender]");
            app.press("role:menuitemradio[support@example.org · ada@example.org]")
                .unwrap();
            app.wait_for("role:button[From: support@example.org · ada@example.org]")
                .unwrap();
            "support@example.org"
        };
        let text = save_times(app, dir.path(), phone, from);
        assert_eq!(stored(dir.path()), [original]);
        assert!(
            text.contains("1. Tuesday, Jan 1, 2030, 10:00 AM – 10:30 AM (UTC+00:00)"),
            "{text}"
        );
        assert!(
            text.contains("2. Tuesday, Jan 8, 2030, 9:00 AM – 9:30 AM (UTC+00:00)"),
            "{text}"
        );
        for private in [
            "11:00 AM",
            "Confidential",
            "Private budget",
            "https://meeting",
            "ceo@example.org",
        ] {
            assert!(!text.contains(private), "{text}");
        }
    }
}

#[test]
fn time_options_recheck_before_drafting_and_a_phone_can_replace_a_taken_slot() {
    let dir = tempdir().unwrap();
    let calendar = offer_calendar(dir.path(), false);
    let mut app = offering_times(config(dir.path(), 1200.0, 800.0, "UTC"), true);
    press_option(
        &mut app,
        "role:button[Use Wednesday, Jan 2, 2030, 9:00 AM – 9:30 AM]",
    );
    press_option(
        &mut app,
        "role:button[Use Tuesday, Jan 1, 2030, 9:00 AM – 9:30 AM]",
    );
    press_option(&mut app, "role:button[Review (2/5)]");
    app.wait_for("1. Tuesday, Jan 1, 2030, 9:00 AM – 9:30 AM (UTC+00:00)")
        .unwrap();
    let late = database(dir.path())
        .insert_calendar_event(&hour_long(calendar, "Urgent", 9))
        .unwrap();
    press_option(&mut app, DRAFT_TIMES);
    app.wait_for(
        "This option or its gaps may no longer be free. Remove it and choose another time.",
    )
    .unwrap();
    assert!(!app.screen().enabled(DRAFT_TIMES).unwrap());
    assert!(!has(&app, "label:Subject"));
    press_option(
        &mut app,
        "role:button[Remove Tuesday, Jan 1, 2030, 9:00 AM – 9:30 AM (UTC+00:00)]",
    );
    press_option(
        &mut app,
        "role:button[Use Tuesday, Jan 1, 2030, 10:00 AM – 10:30 AM]",
    );
    press_option(&mut app, "role:button[Review (2/5)]");
    app.wait_for("1. Tuesday, Jan 1, 2030, 10:00 AM – 10:30 AM (UTC+00:00)")
        .unwrap();
    assert!(app.screen().enabled(DRAFT_TIMES).unwrap());
    press_option(&mut app, "role:button[Choose times]");
    press_option(&mut app, "role:button[Cancel]");
    app.wait_for_gone("role:button[Review (2/5)]", TIMEOUT)
        .unwrap();
    drop(app);
    assert_eq!(stored(dir.path()), [late]);
    assert!(database(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn time_options_display_and_write_both_offsets_across_both_clock_changes() {
    for (day, hour, date, range) in [
        (
            68,
            5,
            "Sunday, Mar 10, 2030",
            "1:45 AM (UTC-05:00) – 3:15 AM (UTC-04:00)",
        ),
        (
            306,
            4,
            "Sunday, Nov 3, 2030",
            "1:45 AM (UTC-04:00) – 1:15 AM (UTC-05:00)",
        ),
    ] {
        let dir = tempdir().unwrap();
        let calendar = offer_calendar(dir.path(), false);
        let midnight = NEW_YEAR + day * DAY + hour * HOUR;
        let start = EventTime {
            seconds: midnight,
            ..at(0)
        };
        database(dir.path())
            .insert_calendar_event(&CalendarEvent {
                end: EventTime {
                    seconds: midnight + 105 * 60,
                    ..start.clone()
                },
                start,
                ..hour_long(calendar, "Night shift", 0)
            })
            .unwrap();
        let mut cfg = config(dir.path(), 1200.0, 800.0, "America/New_York");
        cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(midnight.unsigned_abs()));
        let mut app = offering_times(cfg, false);
        press_option(&mut app, "role:button[Hours: 9:00 AM – 6:00 PM]");
        app.press("role:menuitemradio[Any time]").unwrap();
        app.wait_for_gone("role:menuitemradio[Any time]", TIMEOUT)
            .unwrap();
        press_option(&mut app, &format!("role:button[Use {date}, {range}]"));
        press_option(&mut app, "role:button[/^Use Monday,/]");
        press_option(&mut app, "role:button[Review (2/5)]");
        let first = format!("1. {date}, {range}");
        app.wait_for(&first).unwrap();
        let text = save_times(app, dir.path(), false, "ada@example.org");
        assert!(text.contains(&first), "{text}");
    }
}

#[test]
fn day_plan_follows_the_second_local_hour_and_midnight_but_keeps_a_chosen_date() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    let calendar = personal(&mut db);
    // November 3 in New York has two 01:30s. It lasts 25 hours.
    let midnight = NEW_YEAR + 306 * DAY + 4 * HOUR;
    let tomorrow = midnight + 25 * HOUR;
    daily_mail(
        &mut db,
        "ada@example.org",
        &[
            ("First shipment", midnight + 105 * 60, Open),
            ("Second shipment", midnight + 165 * 60, Open),
            ("Next delivery", tomorrow + 60 * 60, Open),
        ],
    );
    let start = EventTime {
        seconds: tomorrow - HOUR,
        ..at(0)
    };
    db.insert_calendar_event(&CalendarEvent {
        end: EventTime {
            seconds: tomorrow + HOUR,
            ..start.clone()
        },
        start,
        ..hour_long(calendar, "Night shift", 0)
    })
    .unwrap();
    drop(db);
    let mut cfg = config(dir.path(), 1200.0, 800.0, "America/New_York");
    cfg.clock =
        Clock::manual(UNIX_EPOCH + Duration::from_secs((midnight + 90 * 60).unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("role:header[Sunday, Nov 3, 2030]").unwrap();
    app.wait_for("Mail due later today · 2").unwrap();
    app.wait_for("Overdue mail tasks · 0").unwrap();
    let shift = "role:button[/, Night shift, /]";
    app.wait_for(shift).unwrap();
    app.wait_for("text:/1:45 AM .*UTC-04:00/").unwrap();
    app.wait_for("text:/1:45 AM .*UTC-05:00/").unwrap();
    assert!(!has(&app, "text:Next delivery"));
    app.fast_forward(Duration::from_secs(3600)).unwrap();
    app.wait_for("Mail due later today · 1").unwrap();
    app.wait_for("Overdue mail tasks · 1").unwrap();
    app.fast_forward(Duration::from_secs(22 * 3600 + 30 * 60 + 5))
        .unwrap();
    app.wait_for("role:header[Monday, Nov 4, 2030]").unwrap();
    app.wait_for("text:Next delivery").unwrap();
    app.wait_for("Overdue mail tasks · 2").unwrap();
    app.wait_for(shift).unwrap();
    app.wait_for("text:Until 1:00 AM").unwrap();
    app.wait_for("role:button[/, Night shift, .*continues on Monday, Nov 4, 2030 until 1:00 AM/]")
        .unwrap();
    app.press_key("left").unwrap();
    app.wait_for("Mail due this day · 2").unwrap();
    app.fast_forward(Duration::from_secs(86400)).unwrap();
    app.wait_for("role:header[Sunday, Nov 3, 2030]").unwrap();
    assert!(has(&app, "text:First shipment"));
    assert!(!has(&app, "text:Next delivery"));
}

#[test]
fn a_day_plan_keeps_its_task_controls_while_the_clock_moves_on() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    daily_mail(
        &mut db,
        "ada@example.org",
        &[
            ("Soon due", NEW_YEAR + 12 * HOUR + 90, Open),
            ("Review quote", NEW_YEAR + 15 * HOUR, Open),
        ],
    );
    drop(db);
    let mut cfg = config(dir.path(), 1200.0, 800.0, "UTC");
    cfg.clock =
        Clock::manual(UNIX_EPOCH + Duration::from_secs((NEW_YEAR + 12 * HOUR).unsigned_abs()));
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("Mail due later today · 2").unwrap();
    let edit = "role:button[/^Edit follow-up for Review quote /]";
    app.wait_for(edit).unwrap();
    let control = app.screen().press_target(edit).unwrap();
    // A minute on the first deadline has passed, the second task is as before.
    app.fast_forward(Duration::from_secs(120)).unwrap();
    app.wait_for("Overdue mail tasks · 1").unwrap();
    app.wait_for("Mail due later today · 1").unwrap();
    assert_eq!(app.screen().press_target(edit).unwrap(), control);
}

#[test]
fn phone_day_plan_pages_real_tasks_and_never_reuses_a_cursor_in_another_mailbox() {
    use fluxmail_proto::TaskStatus::Open;
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    let titles: Vec<_> = (1..=27).map(|n| format!("Shipment {n:02}")).collect();
    let tasks: Vec<_> = titles
        .iter()
        .zip(1_i64..)
        .map(|(title, n)| {
            let minutes = if n == 1 { n } else { n + 10 };
            (title.as_str(), NEW_YEAR + 60 * minutes, Open)
        })
        .collect();
    let ids = daily_mail(&mut db, "ada@example.org", &tasks);
    daily_mail(
        &mut db,
        "sam@example.org",
        &[("Separate account", NEW_YEAR + 2 * HOUR, Open)],
    );
    drop(db);
    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Date and calendars]");
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("Mail due later today · 28").unwrap();
    app.wait_for("text:Shipment 01").unwrap();
    app.scroll("text:Shipment 01", px(10_000.0)).unwrap();
    app.wait_for("text:Shipment 25").unwrap();
    assert!(!has(&app, "text:Shipment 26"));
    // The first delivery becomes overdue. The next one moves onto this
    // page, and the person reading its end must not jump back to the top.
    app.fast_forward(Duration::from_secs(60)).unwrap();
    app.wait_for("text:Shipment 26").unwrap();
    app.wait_for("Overdue mail tasks · 1").unwrap();
    assert!(!has(&app, "text:Shipment 27"));
    press_option(&mut app, "role:button[Next page]");
    app.wait_for("text:Shipment 27").unwrap();
    app.wait_for("text:Separate account").unwrap();
    assert!(!has(&app, "text:Shipment 25"));
    press_option(
        &mut app,
        "role:button[Mail tasks · All local mail accounts]",
    );
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.wait_for("Mail due later today · 26").unwrap();
    app.wait_for("text:Shipment 02").unwrap();
    app.scroll("text:Shipment 02", px(10_000.0)).unwrap();
    press_option(&mut app, "role:button[Next page]");
    app.wait_for("text:Shipment 27").unwrap();
    assert!(!has(&app, "text:Separate account"));
    press_option(&mut app, "role:button[Previous page]");
    app.wait_for("text:Shipment 02").unwrap();
    app.scroll("text:Shipment 02", px(10_000.0)).unwrap();
    press_option(&mut app, "role:button[Next page]");
    app.wait_for("text:Shipment 27").unwrap();
    // Deleting the only message on page two must return to the real first
    // page after a refresh, not claim this mailbox has no more tasks.
    database(dir.path())
        .delete_messages(&[*ids.last().unwrap()])
        .unwrap();
    app.fast_forward(Duration::from_secs(60)).unwrap();
    app.wait_for("Mail due later today · 25").unwrap();
    app.wait_for("text:Shipment 02").unwrap();
    assert!(!has(&app, "text:Shipment 27"));
    press_option(&mut app, "role:button[Close day plan]");
    press_option(&mut app, "role:button[Date and calendars]");
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("Mail due later today · 26").unwrap();
    app.wait_for("role:button[Mail tasks · All local mail accounts]")
        .unwrap();
}

#[test]
fn day_plan_distinguishes_reply_and_server_deadlines_from_the_saved_local_date() {
    use fluxmail_engine::{MailboxRecord, NewMessage};
    use fluxmail_proto::{FollowUp, MailboxRole, MessageRecord, ReplyReminder, TaskStatus};
    let dir = tempdir().unwrap();
    let mut db = database(dir.path());
    personal(&mut db);
    let ids = daily_mail(
        &mut db,
        "ada@example.org",
        &[
            ("Proposal", NEW_YEAR + 11 * HOUR, TaskStatus::Open),
            ("Travel", NEW_YEAR + HOUR, TaskStatus::Open),
        ],
    );
    let &[local, server] = ids.as_slice() else {
        panic!("Expected two deliveries");
    };
    assert!(
        db.set_message_record(server, &MessageRecord::default())
            .unwrap()
    );
    let account = db.accounts().unwrap().first().unwrap().id;
    let sent = db
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "Sent".into(),
                path: vec!["Sent".into()],
                role: MailboxRole::Sent,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox;
    let reply = db.insert_messages(sent.id, vec![NewMessage {
        uid: 1,
        subject: "Quote".into(),
        date: NEW_YEAR - DAY,
        raw: Some(b"From: ada@example.org\r\nTo: team@example.org\r\nSubject: Quote\r\n\r\nPlease reply.\r\n".to_vec()),
        ..NewMessage::default()
    }]).unwrap().added.first().unwrap().id;
    let flag = Some(FollowUp {
        due: Some(NEW_YEAR + 9 * HOUR),
        completed: None,
    });
    let stored_flags = db
        .set_follow_ups(&[(local, flag), (server, flag), (reply, flag)])
        .unwrap();
    assert_eq!(stored_flags.len(), 3);
    let alarm = ReplyReminder {
        message: reply,
        account,
        due: NEW_YEAR + 10 * HOUR,
        fired: false,
    };
    db.put_reply_reminder(&alarm).unwrap();
    drop(db);

    let mut app = start(dir.path(), 1200.0, 800.0);
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Day plan]");
    app.wait_for("Mail due later today · 3").unwrap();
    app.wait_for("text:Server follow-up · 9:00 AM · To do")
        .unwrap();
    app.wait_for("text:Reply reminder · 10:00 AM · Waiting for reply")
        .unwrap();
    app.wait_for("text:To do · Due 11:00 AM").unwrap();
    app.press("role:button[/^Edit local follow-up for Travel .*Server follow-up/]")
        .unwrap();
    app.wait_for(SAVE_FOLLOW_UP).unwrap();
    // No deadline yet: the field asks for a day.
    let due = "label:Due date";
    app.press(due).unwrap();
    app.press("role:button[2030-01-02]").unwrap();
    app.press(SAVE_FOLLOW_UP).unwrap();
    app.wait_for_gone(SAVE_FOLLOW_UP, TIMEOUT).unwrap();
    app.wait_for("Mail due later today · 2").unwrap();
    assert!(!has(&app, "text:Travel"));
    drop(app);

    let db = database(dir.path());
    assert_eq!(db.reply_reminders().unwrap(), [alarm]);
    let messages = db.summaries(&[local, server, reply]).unwrap();
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|m| m.follow_up == flag));
    let record = db.message_record(server).unwrap().unwrap();
    assert_eq!(record.task.unwrap().due, Some(NEW_YEAR + 2 * DAY - 1));
}

fn phone_agenda(dir: &Path, zone: &str, now: i64) -> Headless {
    let mut cfg = config(dir, 360.0, 640.0, zone);
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(now.unsigned_abs()));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app
}

#[test]
fn phone_agenda_opens_the_ongoing_shift_but_skips_a_midnight_end_and_duplicates() {
    let dir = tempdir().unwrap();
    let calendar = offer_calendar(dir.path(), false);
    let mut db = database(dir.path());
    db.insert_calendar_event(&hour_long(calendar, "Old shift", -1))
        .unwrap();
    for (name, start) in [("Night shift", -1), ("Next shift", 23)] {
        db.insert_calendar_event(&CalendarEvent {
            end: at(start + 2),
            ..hour_long(calendar, name, start)
        })
        .unwrap();
    }
    drop(db);
    let mut app = phone_agenda(dir.path(), "UTC", NEW_YEAR + HOUR / 2);
    let shift = "role:button[/, Night shift, .*continues on Tuesday, Jan 1, 2030 until 1:00 AM/]";
    app.wait_for(shift).unwrap();
    app.wait_for("text:Until 1:00 AM").unwrap();
    app.wait_for("role:button[/, Next shift, /]").unwrap();
    assert_eq!(app.screen().count("role:button[/, Next shift, /]"), Ok(1));
    assert!(!has(&app, "role:button[/, Old shift, /]"));
    app.press(shift).unwrap();
    app.wait_for(EDIT).unwrap();
}

#[test]
fn the_agenda_names_the_actual_end_after_a_short_spring_day() {
    let dir = tempdir().unwrap();
    let calendar = offer_calendar(dir.path(), false);
    let mut db = database(dir.path());
    // Sat 23:45 EST to Mon 00:15 EDT takes only 23.5 hours.
    let midnight = NEW_YEAR + 68 * DAY + 5 * HOUR;
    db.insert_calendar_event(&CalendarEvent {
        start: EventTime {
            seconds: midnight - 15 * 60,
            ..at(0)
        },
        end: EventTime {
            seconds: midnight + 23 * HOUR + 15 * 60,
            ..at(0)
        },
        ..hour_long(calendar, "Spring shift", 0)
    })
    .unwrap();
    drop(db);
    let mut app = phone_agenda(dir.path(), "America/New_York", midnight);
    app.wait_for("role:button[/, Spring shift, .*ends on Monday, Mar 11, 2030 at 12:15 AM/]")
        .unwrap();
    app.wait_for("text:Until Mon, 12:15 AM").unwrap();
    assert!(!has(&app, "text:Until 12:15 AM"));
}

fn review_reissued_schedule(dir: &Path, original: &str, revised: &str) -> Headless {
    let path = dir.join("weekly.ics");
    let mut app = open(dir);
    let import = |app: &mut Headless, raw: &str| {
        std::fs::write(&path, raw).unwrap();
        app.on_open_dialog(vec![path.to_owned()]).unwrap();
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Import .ics file…").unwrap();
    };
    app.answer_dialogs_myself();
    import(&mut app, original);
    app.wait_until("schedule review", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import new events".to_owned()))
        .unwrap();
    app.wait_for("Imported 1 event").unwrap();
    import(&mut app, revised);
    app.wait_for("role:switch[Apply this change]").unwrap();
    app
}

#[test]
fn a_reissued_shift_exposes_a_subminute_exclusion_in_its_own_zone() {
    let dir = tempdir().unwrap();
    let file = |second: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:desk-shift@office\r\n\
             SUMMARY:Reception\r\nDTSTART;TZID=Asia/Kolkata:20300102T090000\r\n\
             DTEND;TZID=Asia/Kolkata:20300102T100000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n\
             EXDATE;TZID=Asia/Kolkata:20300109T0900{second}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let mut app = review_reissued_schedule(dir.path(), &file("00"), &file("30"));
    let before = stored(dir.path()).pop().unwrap();
    let shown = app.screen().texts().join(" ");
    // The first exclusion removes the actual shift. The new one does not.
    assert_eq!(
        before.exdates.first().unwrap().seconds,
        before.start.seconds + 7 * DAY
    );
    assert!(
        shown.contains(
            "No longer excluded · Wednesday, Jan 9, 2030, 9:00 AM (UTC+05:30) · Asia/Kolkata"
        ),
        "{shown}"
    );
    assert!(
        shown.contains("Excluded · Wednesday, Jan 9, 2030, 9:00:30 AM (UTC+05:30) · Asia/Kolkata"),
        "{shown}"
    );
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.id, before.id);
    assert_eq!(after.start, before.start);
    assert_eq!(
        after.exdates.first().unwrap().seconds,
        after.start.seconds + 7 * DAY + 30
    );
}

#[test]
fn a_reissued_shift_displays_both_changed_seconds_without_turning_floating_times_into_utc() {
    let dir = tempdir().unwrap();
    let file = |start: &str, end: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:desk-shift@office\r\n\
             SUMMARY:Reception\r\nDTSTART:20300102T1305{start}\r\nDTEND:20300102T1405{end}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let mut app = review_reissued_schedule(dir.path(), &file("00", "00"), &file("56", "07"));
    let shown = app.screen().texts().join(" ");
    for clock in ["1:05 PM", "2:05 PM", "1:05:56 PM", "2:05:07 PM"] {
        assert!(
            shown.contains(&format!("{clock} · Local time wherever you are")),
            "{shown}"
        );
    }
    assert!(!app.screen().enabled("role:button[Apply (0)]").unwrap());
    press_option(&mut app, "role:button[Cancel]");
    app.set_environment("setHourCycle(h23)", |environment| {
        environment.locale_settings.hour_cycle = nsh_core::platform::HourCycle::H23;
    })
    .unwrap();
    app.on_open_dialog(vec![dir.path().join("weekly.ics")])
        .unwrap();
    app.press("role:button[Actions for Personal]").unwrap();
    app.press("Import .ics file…").unwrap();
    app.wait_for("role:switch[Apply this change]").unwrap();
    let shown = app.screen().texts().join(" ");
    for clock in ["13:05", "14:05", "13:05:56", "14:05:07"] {
        assert!(
            shown.contains(&format!("{clock} · Local time wherever you are")),
            "{shown}"
        );
    }
    let original = stored(dir.path()).pop().unwrap();
    assert_eq!(original.start.seconds.rem_euclid(60), 0);
    assert_eq!(original.end.seconds.rem_euclid(60), 0);
}

#[test]
fn reissued_shifts_distinguish_a_tentative_schedule_from_a_confirmed_one() {
    let dir = tempdir().unwrap();
    let file = |status: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:on-call@office\r\n\
             SUMMARY:On call\r\nDTSTART:20300102T090000Z\r\nDTEND:20300102T100000Z\r\n\
             STATUS:{status}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let mut app = review_reissued_schedule(dir.path(), &file("TENTATIVE"), &file("CONFIRMED"));
    let before = stored(dir.path()).pop().unwrap();
    assert_eq!(before.status, EventStatus::Tentative);
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("In the file").unwrap();
    assert!(old.contains("Shift status: Tentative"), "{shown}");
    assert!(incoming.contains("Shift status: Confirmed"), "{shown}");
    assert!(!app.screen().enabled("role:button[Apply (0)]").unwrap());
    press_option(&mut app, "role:button[Cancel]");
    app.set_environment("setLocale(zh-Hans-CN)", |environment| {
        environment.locale = Locale::parse("zh-Hans-CN").unwrap();
        environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    })
    .unwrap();
    app.on_open_dialog(vec![dir.path().join("weekly.ics")])
        .unwrap();
    app.wait_for("role:button[Personal 的操作]").unwrap();
    app.press("role:button[Personal 的操作]").unwrap();
    app.press("导入 .ics 文件…").unwrap();
    app.wait_for("role:switch[应用这项变更]").unwrap();
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("文件中的日程").unwrap();
    assert!(old.contains("排班状态：暂定"), "{shown}");
    assert!(incoming.contains("排班状态：已确认"), "{shown}");
    press_option(&mut app, "role:switch[应用这项变更]");
    press_option(&mut app, "role:button[应用（1）]");
    app.wait_for("排班表已更新，已应用 1 项").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.id, before.id);
    assert_eq!(after.status, EventStatus::Confirmed);
}

#[test]
fn reissued_shifts_distinguish_the_same_words_in_a_location_and_a_description() {
    let dir = tempdir().unwrap();
    let file = |field: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:on-call@office\r\n\
             SUMMARY:On call\r\nDTSTART:20300102T090000Z\r\nDTEND:20300102T100000Z\r\n\
             {field}:Floor 2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let mut app = review_reissued_schedule(dir.path(), &file("LOCATION"), &file("DESCRIPTION"));
    let before = stored(dir.path()).pop().unwrap();
    assert_eq!(before.location.as_deref(), Some("Floor 2"));
    assert!(before.description.is_none());
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("In the file").unwrap();
    assert!(old.contains("Location: Floor 2"), "{shown}");
    assert!(incoming.contains("Description: Floor 2"), "{shown}");
    assert!(!incoming.contains("Location: Floor 2"));
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.id, before.id);
    assert!(after.location.is_none());
    assert_eq!(after.description.as_deref(), Some("Floor 2"));
}

fn review_shift_fields(dir: &Path, old: &str, new: &str) -> Headless {
    let file = |fields: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:desk@office\r\n\
             SUMMARY:Reception\r\nDTSTART:20300102T090000Z\r\nDTEND:20300102T100000Z\r\n\
             {fields}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    review_reissued_schedule(dir, &file(old), &file(new))
}

#[test]
fn reissued_shift_text_cannot_create_a_second_field() {
    let dir = tempdir().unwrap();
    let mut app = review_shift_fields(
        dir.path(),
        "LOCATION:Floor 2\\nDescription: Bring ID",
        "LOCATION:Floor 2\r\nDESCRIPTION:Bring ID",
    );
    let before = stored(dir.path()).pop().unwrap();
    assert_eq!(
        before.location.as_deref(),
        Some("Floor 2\nDescription: Bring ID")
    );
    assert!(before.description.is_none());
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("In the file").unwrap();
    assert!(
        old.contains("Location: Floor 2[U+000A]Description: Bring ID"),
        "{shown}"
    );
    assert!(!old.contains("\nDescription: Bring ID"));
    assert!(
        incoming.contains("Location: Floor 2\nDescription: Bring ID"),
        "{shown}"
    );
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.id, before.id);
    assert_eq!(after.location.as_deref(), Some("Floor 2"));
    assert_eq!(after.description.as_deref(), Some("Bring ID"));
}

#[test]
fn reissued_shift_escapes_only_in_preview_and_saves_the_exact_description() {
    let dir = tempdir().unwrap();
    let mut app = review_shift_fields(
        dir.path(),
        "DESCRIPTION:Desk[U+000A]Room [U+202E]12",
        "DESCRIPTION:Desk\\nRoom \u{202E}12",
    );
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("In the file").unwrap();
    assert!(
        old.contains("Description: Desk[U+005B]U+000A]Room [U+005B]U+202E]12"),
        "{shown}"
    );
    assert!(
        incoming.contains("Description: Desk[U+000A]Room [U+202E]12"),
        "{shown}"
    );
    assert!(!shown.contains('\u{202E}'));
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.description.as_deref(), Some("Desk\nRoom \u{202E}12"));
}

#[test]
fn reissued_shift_distinguishes_clearing_one_occurrence_from_a_literal_value() {
    let dir = tempdir().unwrap();
    let fields = |room: &str, notes: &str| {
        format!(
            "RRULE:FREQ=WEEKLY;COUNT=3\r\nLOCATION:Main hall\r\nDESCRIPTION:Sign in\r\n\
             END:VEVENT\r\nBEGIN:VEVENT\r\nUID:desk@office\r\nRECURRENCE-ID:20300109T090000Z\r\n\
             LOCATION:{room}\r\nDESCRIPTION:{notes}"
        )
    };
    let mut app = review_shift_fields(dir.path(), &fields("", "Cleared"), &fields("Cleared", ""));
    let before = stored(dir.path()).pop().unwrap();
    let prior = before.overrides.first().unwrap();
    assert_eq!(prior.location.as_deref(), Some(""));
    assert_eq!(prior.description.as_deref(), Some("Cleared"));
    let shown = app.screen().texts().join(" ");
    let (old, incoming) = shown.split_once("In the file · ").unwrap();
    assert!(
        old.contains("Location cleared\nDescription: Cleared"),
        "{shown}"
    );
    assert!(
        incoming.contains("Location: Cleared\nDescription cleared"),
        "{shown}"
    );
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.id, before.id);
    assert_eq!(after.location, before.location);
    assert_eq!(after.description, before.description);
    let occurrence = after.overrides.first().unwrap();
    assert_eq!(occurrence.location.as_deref(), Some("Cleared"));
    assert_eq!(occurrence.description.as_deref(), Some(""));
}

#[test]
fn reissued_weekly_shifts_distinguish_the_time_zone_even_when_the_first_offsets_match() {
    let file = |zone: &str, suffix: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:shifts@office\r\n\
         SUMMARY:Reception\r\nDTSTART{zone}:20300102T090000{suffix}\r\nDTEND{zone}:20300102T100000{suffix}\r\n\
         RRULE:FREQ=WEEKLY;COUNT=32\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    for (suffix, label, zone) in [
        ("Z", "9:00 AM (UTC+00:00) · UTC", EventZone::Utc),
        (
            "",
            "9:00 AM · Local time wherever you are",
            EventZone::Floating,
        ),
    ] {
        let dir = tempdir().unwrap();
        let mut app = review_reissued_schedule(
            dir.path(),
            &file(";TZID=Europe/London", ""),
            &file("", suffix),
        );
        let shown = app.screen().texts().join(" ");
        assert!(
            shown.contains("9:00 AM (UTC+00:00) · Europe/London"),
            "{shown}"
        );
        assert!(shown.contains(label), "{shown}");
        let before = stored(dir.path()).pop().unwrap();
        assert_eq!(
            before.start.zone,
            EventZone::Named("Europe/London".to_owned())
        );
        press_option(&mut app, "role:switch[Apply this change]");
        press_option(&mut app, "role:button[Apply (1)]");
        app.wait_for("Schedule updated · 1 applied").unwrap();
        drop(app);
        let after = stored(dir.path()).pop().unwrap();
        assert_eq!(after.id, before.id);
        assert_eq!(after.start.seconds, before.start.seconds);
        assert_eq!(after.start.zone, zone);
        assert_eq!(after.end.zone, zone);
    }
}

#[test]
fn reissued_shift_lists_show_changed_roles_answers_and_the_scope_of_replacements() {
    let dir = tempdir().unwrap();
    let file = |revised: bool| {
        let (source, guest, clear) = if revised {
            // An external calendar lists all participants on this occurrence.
            (
                "Other calendar",
                "ROLE=OPT-PARTICIPANT;PARTSTAT=DECLINED",
                "X-FLUXMAIL-REPLACE-ATTENDEES:TRUE\r\n",
            )
        } else {
            // An exported status-only update keeps unlisted participants.
            (
                "-//FluxMail//Calendar//EN",
                "ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE",
                "",
            )
        };
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{source}\r\nBEGIN:VEVENT\r\nUID:staff@office\r\n\
             SUMMARY:Reception\r\nDTSTART:20300102T090000Z\r\nDTEND:20300102T100000Z\r\n\
             RRULE:FREQ=WEEKLY;COUNT=4\r\nORGANIZER:mailto:lead@example.org\r\n\
             ATTENDEE:mailto:lee@example.org\r\nATTENDEE:mailto:kai@example.org\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:staff@office\r\nRECURRENCE-ID:20300109T090000Z\r\n\
             ATTENDEE;{guest}:mailto:lee@example.org\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:staff@office\r\nRECURRENCE-ID:20300116T090000Z\r\n\
             LOCATION:Hall\r\n{clear}END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let mut app = review_reissued_schedule(dir.path(), &file(false), &file(true));
    let shown = app.screen().texts().join(" ");
    for detail in [
        "Organizer: lead@example.org",
        "Changes only · other series participants stay",
        "lee@example.org · Required · Accepted · Reply requested",
        "lee@example.org · Optional · Declined",
        "Same participants as the series",
        "Full participant list for this occurrence\nCleared",
    ] {
        assert!(shown.contains(detail), "{detail} missing in {shown}");
    }
    let before = stored(dir.path()).pop().unwrap();
    assert!(before.overrides.iter().all(|item| !item.replace_attendees));
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    drop(app);
    let after = stored(dir.path()).pop().unwrap();
    assert_eq!(after.attendees, before.attendees);
    assert_eq!(after.overrides.len(), 2);
    assert!(after.overrides.iter().all(|item| item.replace_attendees));
    let guest = after.overrides.first().unwrap().attendees.first().unwrap();
    assert_eq!(guest.address, "lee@example.org");
    assert_eq!(guest.role, ParticipantRole::Optional);
    assert_eq!(guest.status, ParticipationStatus::Declined);
    assert!(!guest.rsvp);
    assert!(after.overrides.last().unwrap().attendees.is_empty());
}

#[test]
fn review_probe_schedule_change_identifies_the_excluded_shift() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("roster.ics");
    let write = |day: &str| {
        let file = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review@office\r\n\
             SUMMARY:Weekly desk shift\r\nDTSTART:20300102T090000Z\r\nDTEND:20300102T100000Z\r\n\
             RRULE:FREQ=WEEKLY;COUNT=6\r\nEXDATE:203001{day}T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        std::fs::write(&path, file).unwrap();
    };
    write("09");
    let mut app = open(dir.path());
    let import = |app: &mut Headless| {
        app.on_open_dialog(vec![path.to_owned()]).unwrap();
        app.press("role:button[Actions for Personal]").unwrap();
        app.press("Import .ics file…").unwrap();
    };
    app.answer_dialogs_myself();
    import(&mut app);
    app.wait_until("schedule review", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import new events".to_owned()))
        .unwrap();
    app.wait_for("Imported 1 event").unwrap();
    let before = stored(dir.path()).first().unwrap().clone();
    assert_eq!(before.exdates.len(), 1);
    write("16");
    import(&mut app);
    app.wait_for("role:switch[Apply this change]").unwrap();
    let shown = app.screen().texts().join(" ");
    press_option(&mut app, "role:switch[Apply this change]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for("Schedule updated · 1 applied").unwrap();
    let after = stored(dir.path()).first().unwrap().clone();
    assert_ne!(before.exdates, after.exdates);
    assert!(
        shown.contains("Jan 9") && shown.contains("Jan 16"),
        "Skip dates updated but hidden in the preview: {shown}"
    );
    assert!(shown.contains("No longer excluded · Wednesday, Jan 9"));
    assert!(shown.contains("Excluded · Wednesday, Jan 16"));
}

#[test]
fn a_phone_can_compare_changed_shift_details_beyond_the_eighth_exception() {
    use std::fmt::Write as _;

    let dir = tempdir().unwrap();
    offer_calendar(dir.path(), false);
    let path = dir.path().join("desk.ics");
    let write = |updated| {
        let mut data = String::from(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:desk@office\r\n\
             SUMMARY:Desk shifts\r\nDTSTART:20300101T090000Z\r\nDTEND:20300101T100000Z\r\n\
             RRULE:FREQ=DAILY;COUNT=12\r\nEND:VEVENT\r\n",
        );
        for day in 2..=10 {
            let start = format!("203001{day:02}T090000Z");
            write!(
                data,
                "BEGIN:VEVENT\r\nUID:desk@office\r\nRECURRENCE-ID:{start}\r\n"
            )
            .unwrap();
            if updated && day == 2 {
                data.push_str("STATUS:CANCELLED\r\n");
            } else {
                let room = if updated { "East" } else { "West" };
                let hour = if updated && day == 10 { 11 } else { 10 };
                write!(data, "DTSTART:{start}\r\nDTEND:203001{day:02}T{hour}0000Z\r\nLOCATION:{room} {day}\r\n").unwrap();
            }
            data.push_str("END:VEVENT\r\n");
        }
        data.push_str("END:VCALENDAR\r\n");
        std::fs::write(&path, data).unwrap();
    };

    let mut cfg = config(dir.path(), 360.0, 640.0, "UTC");
    cfg.environment.idiom = Idiom::Phone;
    cfg.environment.os = Os::Android;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Calendar]").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    press_option(&mut app, "role:button[Date and calendars]");
    let import = |app: &mut Headless| {
        app.on_open_dialog(vec![path.clone()]).unwrap();
        press_option(app, "role:button[Actions for Personal]");
        app.press("Import or update a schedule…").unwrap();
        app.wait_for("label:Schedule name").unwrap();
        app.type_text("label:Schedule name", "Reception").unwrap();
        press_option(app, "role:button[Choose file]");
    };
    write(false);
    import(&mut app);
    press_option(&mut app, "role:switch[Add this event]");
    press_option(&mut app, "role:button[Apply (1)]");
    app.wait_for_gone("role:button[Apply (1)]", TIMEOUT)
        .unwrap();
    let original = stored(dir.path());
    assert_eq!(original.first().unwrap().overrides.len(), 9);

    write(true);
    import(&mut app);
    app.wait_for("Exceptions · 1 of 3").unwrap();
    assert!(
        app.screen()
            .texts()
            .join(" ")
            .contains("In the file · Cancelled")
    );
    let next = "role:button[Next page of exceptions]";
    press_option(&mut app, next);
    press_option(&mut app, next);
    app.wait_for("Exceptions · 3 of 3").unwrap();
    let shown = app.screen().texts().join(" ");
    for detail in ["West 10", "East 10", "10:00 AM", "11:00 AM"] {
        assert!(shown.contains(detail), "{detail} missing in {shown}");
    }
    press_option(&mut app, "role:button[Previous page of exceptions]");
    app.wait_for("Exceptions · 2 of 3").unwrap();
    assert!(!app.screen().texts().join(" ").contains("East 10"));
    press_option(&mut app, "role:button[Cancel]");
    assert_eq!(stored(dir.path()), original);
}
