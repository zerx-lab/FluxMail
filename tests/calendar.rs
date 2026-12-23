#![cfg(test)]

//! The calendar's tab in the real workbench over a temporary local database.
//! The clock starts on Tuesday, January 1, 2030, 00:00 UTC.

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use fluxmail_engine::Storage;
use fluxmail_proto::{
    CalendarEvent, CalendarEventId, CalendarKind, EventStatus, EventTime, EventZone, KeywordHue,
    Participant, ParticipantRole, ParticipationStatus,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os, TimeZone},
    prelude::{Bounds, Points, point, px},
    time::Clock,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const TIMEOUT: Duration = Duration::from_secs(5);
/// 2030-01-01T00:00:00Z.
const NEW_YEAR: i64 = 1_893_456_000;
const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

const NEW: &str = "role:button[New event]";
const SAVE: &str = "role:button[Save event]";
const REVIEW: &str = "role:button[9:00 AM – 10:00 AM, Review, Personal]";

fn open(dir: &Path) -> Headless {
    open_sized(dir, 1200.0, 800.0)
}

fn open_sized(dir: &Path, width: f32, height: f32) -> Headless {
    let mut cfg = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(NEW_YEAR.unsigned_abs())),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    cfg.data_dir = Some(dir.to_owned());
    cfg.environment.os = Os::MacOs;
    cfg.environment.idiom = Idiom::Desktop;
    cfg.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:tab[Calendar]").unwrap();
    app.wait_for("Jan 2030").unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    app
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
    app.wait_for("Feb 2030").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    app.press("role:button[Previous]").unwrap();
    app.wait_for("Jan 2030").unwrap();
    app.wait_for(REVIEW).unwrap();

    app.press("role:radio[Agenda]").unwrap();
    app.wait_for("Tuesday, Jan 1, 2030").unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("text:Edit event").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Retrospective").unwrap();
    app.type_text("label:Location", "Room 4").unwrap();
    save(&mut app);
    let edited = "role:button[9:00 AM – 10:00 AM, Retrospective, Room 4, Personal]";
    app.wait_for(edited).unwrap();

    app.press("role:switch[Personal]").unwrap();
    app.wait_for("Nothing planned").unwrap();
    app.press("role:switch[Personal]").unwrap();
    app.wait_for(edited).unwrap();

    app.press("role:radio[Week]").unwrap();
    app.wait_for(edited).unwrap();
    app.press(edited).unwrap();
    app.wait_for("role:button[Delete]").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete".to_owned()));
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
    assert!(!app.shows("Overlaps"));
    save(&mut app);
    app.wait_for(REVIEW).unwrap();

    app.press(day).unwrap();
    app.wait_for("Overlaps “Review” (9:00 AM – 10:00 AM).")
        .unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    app.wait_for("Overlaps “Review” (9:00 AM – 10:00 AM).")
        .unwrap();
    save(&mut app);
    app.wait_for("role:button[All day, Holiday, Personal]")
        .unwrap();

    // An event does not conflict with itself.
    app.press("role:button[All day, Holiday, Personal]")
        .unwrap();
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
    let standup = "role:button[9:00 AM – 10:00 AM, Standup, Personal]";
    // The five Tuesdays of January; the grid ends on Sunday, February 3.
    app.wait_until("five occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 5)
    })
    .unwrap();

    app.press(&format!("{standup} >> nth=1")).unwrap();
    app.wait_for("role:button[Delete]").unwrap();
    app.press("role:button[Delete]").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete".to_owned()));
    app.press("Delete this occurrence…").unwrap();
    app.wait_until("four occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 4)
    })
    .unwrap();

    app.press(&format!("{standup} >> nth=0")).unwrap();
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
    let standup = "role:button[9:00 AM – 10:00 AM, Standup, Personal]";
    app.wait_until("five occurrences", TIMEOUT, |screen| {
        screen.count(standup).is_ok_and(|count| count == 5)
    })
    .unwrap();

    app.press(&format!("{standup} >> nth=1")).unwrap();
    app.wait_for("role:button[Edit: This event]").unwrap();
    app.clear("label:Title").unwrap();
    app.type_text("label:Title", "Moved").unwrap();
    save(&mut app);
    app.wait_until("one moved week", TIMEOUT, |screen| {
        screen
            .count("role:button[9:00 AM – 10:00 AM, Moved, Personal]")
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
    app.wait_for("Feb 2030").unwrap();
    app.press_key("left").unwrap();
    app.press_key("left").unwrap();
    app.wait_for("Dec 2029").unwrap();
    app.press_key("t").unwrap();
    app.wait_for("Jan 2030").unwrap();
    app.press_key("w").unwrap();
    app.wait_for("Dec 31, 2029 – Jan 6, 2030").unwrap();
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
    app.wait_for("Jan 2030").unwrap();

    app.press_key("n").unwrap();
    app.wait_for("label:Title").unwrap();
    app.type_text("label:Title", "want").unwrap();
    app.press_key("w").unwrap();
    app.press_key("d").unwrap();
    app.press_key("y").unwrap();
    app.press_key("right").unwrap();
    assert!(app.shows("Jan 2030"));
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
    app.press_key("n").unwrap();
    app.wait_for(SAVE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, TIMEOUT).unwrap();
}

/// Where the one view `selector` names is on the screen.
fn bounds(app: &Headless, selector: &str) -> Bounds<Points> {
    app.screen().layout(selector).unwrap().unwrap().bounds
}

#[test]
fn the_hour_grid_places_what_is_pressed_into_it() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:radio[Week]").unwrap();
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
    let review = "role:button[2:30 PM – 3:30 PM, Review, Personal]";
    app.wait_for(review).unwrap();
    let alone = bounds(&app, review);
    let column = bounds(&app, wednesday);
    assert!((alone.origin.y - column.origin.y - px(14.5 * 48.0)).0.abs() < 2.0);
    assert!(alone.size.width.0 > column.size.width.0 * 0.9);

    add(&mut app, 15.0 * 48.0 + 40.0, "Late");
    add(&mut app, 15.0 * 48.0 + 5.0, "Call");
    let call = "role:button[3:00 PM – 4:00 PM, Call, Personal]";
    app.wait_for(call).unwrap();
    let (left, right) = (bounds(&app, review), bounds(&app, call));
    assert!(left.origin.x + left.size.width <= right.origin.x);
    assert!(right.size.width.0 < column.size.width.0 * 0.55);

    // An event over midnight goes on at the top of the next day.
    add(&mut app, 23.0 * 48.0 + 40.0, "Release");
    let release = "role:button[11:30 PM – 12:30 AM, Release, Personal]";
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
    app.press(review).unwrap();
    app.wait_for("text:Edit event").unwrap();
}

#[test]
fn the_smallest_window_fits_the_toolbar_and_opens_on_the_working_day() {
    let dir = tempdir().unwrap();
    let mut app = open_sized(dir.path(), 900.0, 560.0);
    let new = bounds(&app, NEW);
    assert!(new.origin.x + new.size.width <= px(900.0), "{new:?}");
    let today = bounds(&app, "role:button[Today]");
    let title = bounds(&app, "text:Jan 2030");
    assert!(title.origin.x + title.size.width <= today.origin.x);

    app.press("role:button[Next]").unwrap();
    app.wait_for("text:Feb 2030").unwrap();
    app.press("role:radio[Day]").unwrap();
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
fn a_whole_day_event_sits_over_the_hours() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press("role:radio[Day]").unwrap();
    app.wait_for("text:Tuesday, Jan 1, 2030").unwrap();
    app.press(NEW).unwrap();
    app.type_text("label:Title", "Holiday").unwrap();
    app.press("role:switch[All day]").unwrap();
    save(&mut app);
    let holiday = "role:button[All day, Holiday, Personal]";
    app.wait_for(holiday).unwrap();
    let event = bounds(&app, holiday);
    let hours = bounds(&app, "id:calendar-hours");
    assert!(event.origin.y + event.size.height <= hours.origin.y);
}

#[test]
fn the_year_marks_days_and_opens_months_and_days() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    create(&mut app, "Review");
    app.wait_for(REVIEW).unwrap();

    app.press("role:radio[Year]").unwrap();
    app.wait_for("text:2030").unwrap();
    for month in [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ] {
        let title = format!("role:button[{month} 2030]");
        assert_eq!(app.screen().count(&title), Ok(1), "{month}");
    }
    let marked = "role:button[Tuesday, Jan 1, 2030, events: 1]";
    app.wait_for(marked).unwrap();
    assert_eq!(app.screen().count("id:calendar-dot"), Ok(1));
    // Months stand side by side.
    let (jan, feb) = (
        bounds(&app, "role:button[Jan 2030]"),
        bounds(&app, "role:button[Feb 2030]"),
    );
    assert_eq!(jan.origin.y, feb.origin.y);

    app.press("role:button[Mar 2030]").unwrap();
    app.wait_for("role:button[New event on Friday, Mar 15, 2030]")
        .unwrap();
    app.press("role:radio[Year]").unwrap();
    app.press("role:button[Friday, Mar 15, 2030]").unwrap();
    app.wait_for("id:calendar-day-2030-03-15").unwrap();
    assert!(app.shows("Friday, Mar 15, 2030"));

    app.press("role:radio[Year]").unwrap();
    app.press(marked).unwrap();
    app.wait_for(REVIEW).unwrap();
}

#[test]
fn an_event_from_mail_is_shown_but_never_edited() {
    let dir = tempdir().unwrap();
    let person = |name: &str, address: &str, status| Participant {
        address: address.to_owned(),
        name: Some(name.to_owned()),
        role: ParticipantRole::Required,
        status,
        rsvp: true,
    };
    let at = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let calendar = db
        .insert_calendar(
            "Work mail",
            KeywordHue::Teal,
            CalendarKind::Invitations,
            None,
            true,
        )
        .unwrap();
    db.insert_calendar_event(&CalendarEvent {
        id: CalendarEventId::new(0),
        calendar: calendar.id,
        uid: "kickoff@example.org".to_owned(),
        summary: "Kickoff".to_owned(),
        description: None,
        location: Some("Hall".to_owned()),
        start: at(NEW_YEAR + 9 * HOUR),
        end: at(NEW_YEAR + 10 * HOUR),
        recurrence: None,
        exdates: Vec::new(),
        overrides: Vec::new(),
        status: EventStatus::Confirmed,
        organizer: Some(person(
            "Ada",
            "ada@example.org",
            ParticipationStatus::Accepted,
        )),
        attendees: vec![person(
            "Bo",
            "bo@example.org",
            ParticipationStatus::Declined,
        )],
        reminders: Vec::new(),
        message: None,
        created: NEW_YEAR,
        updated: NEW_YEAR,
    })
    .unwrap();
    drop(db);

    let mut app = open(dir.path());
    app.wait_for("role:switch[Work mail]").unwrap();
    app.press("role:button[9:00 AM – 10:00 AM, Kickoff, Hall, Work mail]")
        .unwrap();
    app.wait_for("Ada <ada@example.org>").unwrap();
    app.wait_for("Bo <bo@example.org>: Declined").unwrap();
    app.wait_for("This event follows your mail and cannot be edited.")
        .unwrap();
    assert!(!app.shows(SAVE));
    assert!(!app.shows("role:button[Delete]"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("Ada <ada@example.org>", TIMEOUT).unwrap();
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
    let planning = "role:button[9:00 AM – 10:00 AM, Planning, Team]";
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
