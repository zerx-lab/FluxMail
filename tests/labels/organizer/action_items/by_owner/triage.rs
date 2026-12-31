//! Review individual open actions across the selected mail without treating
//! the parent follow-ups, prior versions or other owners as selected.

use super::*;

#[path = "recurring.rs"]
mod recurring;

const FILTER: &str = "role:button[Filter messages]";
const OPEN_ACTIONS: &str = "role:menuitemradio[Open actions]";
const UNASSIGNED_ACTIONS: &str = "role:menuitemradio[Unassigned actions]";
const REVIEW: &str = "role:button[Review actions…]";
const LIST: &str = "id:triage-actions";
const ALL_MATCHES: &str = "id:triage-select-all";
const SEARCH: &str = "label:Find actions";
const PREVIEW: &str = "role:button[Review changes]";
const PERSON: &str = "label:Action owner";
const ASSIGN: &str = "role:button[Assign actions]";
const MARK: &str = "role:switch[Mark chosen actions complete]";
const FINISH: &str = "role:button[Mark actions done]";
const ROOM: &str = "label:/Select action .*Book a room/";
const TRAIN_TICKET: &str = "label:/Select action .*Collect tickets/";

fn press(app: &mut Headless, target: &str) {
    app.wait_for(target).unwrap();
    app.press(target).unwrap();
}

fn open_tasks(app: &mut Headless, filter: &str) {
    press(app, OPEN);
    press(app, FILTER);
    press(app, filter);
    app.wait_for(HOTEL).unwrap();
    app.wait_for(TRAIN).unwrap();
}

fn review_page(app: &mut Headless, filter: &str) {
    open_tasks(app, filter);
    press(app, "id:organizer-page");
    press(app, REVIEW);
    app.wait_for(LIST).unwrap();
    assert!(!app.screen().enabled(PREVIEW).unwrap());
}

#[test]
fn assigning_matches_across_mail_remembers_other_searches_and_undo_restores_both() {
    let dir = tempdir().unwrap();
    let db = seed_owners(dir.path(), true);
    let before = saved(&db);
    let mut app = desktop(dir.path());
    review_page(&mut app, OPEN_ACTIONS);
    app.wait_for(ROOM).unwrap();
    app.wait_for(TRAIN_TICKET).unwrap();
    for title in ["Paid invoice", "Retired request", "Returned keys"] {
        assert!(
            !app.screen()
                .matches(&format!("label:/Select action .*{title}/"))
                .unwrap()
        );
    }

    // Select just one match, then add a second one using the mail subject.
    app.type_text(SEARCH, "Book a room").unwrap();
    app.wait_for_gone(TRAIN_TICKET, GONE).unwrap();
    press(&mut app, ALL_MATCHES);
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "Train receipt").unwrap();
    app.wait_for_gone(ROOM, GONE).unwrap();
    press(&mut app, TRAIN_TICKET);
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "Robin").unwrap();
    app.wait_for("label:/Select action .*Check budget/")
        .unwrap();
    app.wait_for_gone(TRAIN_TICKET, GONE).unwrap();
    app.clear(SEARCH).unwrap();
    press(&mut app, PREVIEW);
    app.wait_for("text:/Book a room/").unwrap();
    app.wait_for("text:/Collect tickets/").unwrap();
    assert!(!app.screen().matches("text:/Check budget/").unwrap());
    press(&mut app, "role:button[Back]");
    app.wait_for(LIST).unwrap();
    assert_eq!(saved(&db), before);

    press(&mut app, PREVIEW);
    app.wait_for(PERSON).unwrap();
    app.type_text(PERSON, "  Jamie  ").unwrap();
    press(&mut app, ASSIGN);
    app.wait_for(UNDO_TWO).unwrap();
    let mut expected = before.clone();
    for (_, record, _) in &mut expected {
        let task = record.task.as_mut().unwrap();
        for action in &mut task.steps {
            if matches!(action.title.as_str(), "Book a room" | "Collect tickets") {
                action.person = "Jamie".into();
            }
        }
    }
    assert_eq!(saved(&db), expected);
    press(&mut app, UNDO_TWO);
    app.wait_for("Follow-ups restored · 2.").unwrap();
    assert_eq!(saved(&db), before);
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn finding_an_action_by_its_deadline_and_marking_it_done_only_clears_that_alarm() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|item| item.message.subject == "Hotel receipt")
        .unwrap();
    let task = row.record.task.as_mut().unwrap();
    task.remind_at = Some(1_893_500_000);
    let item = task.steps.first_mut().unwrap();
    item.due = Some(1_893_540_000);
    item.remind_at = Some(1_893_400_000);
    db.set_message_record(row.message.id, &row.record).unwrap();
    let before = saved(&db);
    let mut app = desktop(dir.path());
    review_page(&mut app, OPEN_ACTIONS);
    app.wait_for("text:/Action due .*Action reminder/").unwrap();
    app.type_text(SEARCH, "Action due").unwrap();
    app.wait_for_gone(TRAIN_TICKET, GONE).unwrap();
    press(&mut app, ROOM);
    press(&mut app, PREVIEW);
    press(&mut app, MARK);
    app.wait_for("text:/clears only their action reminders/")
        .unwrap();
    press(&mut app, FINISH);
    let undo = "role:button[Undo changes (1)]";
    app.wait_for(undo).unwrap();
    let changed = db
        .message_record(row.message.id)
        .unwrap()
        .unwrap()
        .task
        .unwrap();
    assert_eq!(changed.remind_at, Some(1_893_500_000));
    let item = changed.steps.first().unwrap();
    assert!(item.done);
    assert_eq!(item.remind_at, None);
    assert_eq!(item.due, Some(1_893_540_000));
    press(&mut app, undo);
    app.wait_for("text:/Follow-ups restored/").unwrap();
    assert_eq!(saved(&db), before);
}

#[test]
fn phone_completes_only_unassigned_actions_and_keeps_parent_tasks_and_reminders() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    for mut row in waiting_tasks(&db) {
        let task = row.record.task.as_mut().unwrap();
        if row.message.subject == "Hotel receipt" {
            // These keys are the last open item. Finishing it should not
            // silently complete the parent or cancel its follow-up alarm.
            for action in &mut task.steps {
                action.done = !action.person.is_empty() || action.done;
            }
            task.remind_at = Some(1_893_500_000);
        } else {
            task.steps.push(step("Print timetable", "", false));
        }
        db.set_message_record(row.message.id, &row.record).unwrap();
    }
    let alarm = db.next_task_reminder().unwrap().unwrap();
    let mut expected = saved(&db);
    for (_, record, _) in &mut expected {
        let task = record.task.as_mut().unwrap();
        for action in &mut task.steps {
            if action.person.is_empty() {
                action.done = true;
            }
        }
    }

    let mut app = phone(dir.path());
    review_page(&mut app, UNASSIGNED_ACTIONS);
    app.wait_for("label:/Select action .*Pick up keys/")
        .unwrap();
    app.wait_for("label:/Select action .*Print timetable/")
        .unwrap();
    assert!(!app.screen().matches(TRAIN_TICKET).unwrap());
    assert!(
        !app.screen()
            .matches("label:/Select action .*Returned keys/")
            .unwrap()
    );
    press(&mut app, ALL_MATCHES);
    press(&mut app, PREVIEW);
    press(&mut app, MARK);
    app.wait_for(FINISH).unwrap();
    let layout = app.screen().layout(FINISH).unwrap().unwrap();
    assert!(!layout.hidden && !layout.clipped);
    assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    app.press(FINISH).unwrap();
    app.wait_for(UNDO_TWO).unwrap();
    app.wait_for("No local mail matches. Try another account or filter.")
        .unwrap();
    assert_eq!(saved(&db), expected);
    assert_eq!(db.next_task_reminder().unwrap(), Some(alarm));
    press(&mut app, FILTER);
    press(&mut app, "role:menuitemradio[Waiting for reply]");
    app.wait_for(HOTEL).unwrap();
    app.wait_for(TRAIN).unwrap();
}

#[test]
fn changing_one_reviewed_action_blocks_all_assignments_without_erasing_the_edit() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let mut app = desktop(dir.path());
    review_page(&mut app, OPEN_ACTIONS);
    press(&mut app, ALL_MATCHES);
    press(&mut app, PREVIEW);
    app.wait_for(PERSON).unwrap();
    app.type_text(PERSON, "Morgan").unwrap();

    // The later mail still matches the active list. A stale writer that
    // only rechecks membership would overwrite this specific assignment.
    let mut row = waiting_tasks(&db).pop().unwrap();
    let task = row.record.task.as_mut().unwrap();
    task.steps.first_mut().unwrap().person = "New reviewer".into();
    db.set_message_record(row.message.id, &row.record).unwrap();
    let changed = saved(&db);
    press(&mut app, ASSIGN);
    app.wait_for("text:/The selected mail changed/").unwrap();
    assert_eq!(saved(&db), changed);
    assert!(!app.screen().matches(UNDO_TWO).unwrap());
    assert!(
        !app.screen()
            .matches("role:button[Undo changes (1)]")
            .unwrap()
    );
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn owner_filter_keeps_global_action_numbers_across_scroll_and_search_until_cancel() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let mut hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let task = hotel.record.task.as_mut().unwrap();
    task.steps = (1..=48)
        .map(|n| {
            let person = if n % 2 == 0 {
                "lee@example.org"
            } else {
                "LEE@example.org"
            };
            step(&format!("Review request {n:02}"), person, false)
        })
        .collect();
    task.steps.push(step("Check budget", "Robin", false));
    task.steps
        .push(step("Paid invoice", "lee@example.org", true));
    db.set_message_record(hotel.message.id, &hotel.record)
        .unwrap();
    let before = saved(&db);
    let mut app = desktop(dir.path());
    open_tasks(&mut app, OPEN_ACTIONS);
    press(&mut app, "role:button[Project, contact, action owner]");
    app.wait_for(PERSON).unwrap();
    app.type_text(PERSON, "LeE@example.org").unwrap();
    press(&mut app, APPLY_FILTER);
    press(&mut app, HOTEL_PICK);
    press(&mut app, REVIEW);
    let first = "label:Select action 1, Review request 01";
    let last = "label:Select action 48, Review request 48";
    press(&mut app, first);
    assert!(!app.screen().matches(last).unwrap());
    app.scroll(LIST, px(10_000.0)).unwrap();
    app.wait_for_gone(first, GONE).unwrap();
    press(&mut app, last);
    for excluded in ["Check budget", "Paid invoice", "Collect tickets"] {
        assert!(
            !app.screen()
                .matches(&format!("label:/Select action .*{excluded}/"))
                .unwrap()
        );
    }
    app.type_text(SEARCH, "request 23").unwrap();
    app.wait_for("label:Select action 23, Review request 23")
        .unwrap();
    press(&mut app, ALL_MATCHES);
    app.clear(SEARCH).unwrap();
    press(&mut app, PREVIEW);
    for n in [1, 23, 48] {
        app.wait_for(&format!("text:/Review request {n:02}/"))
            .unwrap();
    }
    assert!(!app.screen().matches("text:/Review request 24/").unwrap());
    app.type_text(PERSON, "Discarded").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(LIST).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(LIST, GONE).unwrap();
    assert_eq!(saved(&db), before);
}

#[test]
fn same_named_actions_are_reviewed_by_project_and_effective_due_date_before_assigning() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let mut hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    hotel.record.task.as_mut().unwrap().project = "Orion launch".into();
    db.set_message_record(hotel.message.id, &hotel.record)
        .unwrap();
    let mut expected = saved(&db);
    let flags = || {
        waiting_tasks(&db)
            .into_iter()
            .map(|row| (row.message.id, row.message.follow_up))
            .collect::<Vec<_>>()
    };
    let original_flags = flags();

    let mut app = desktop(dir.path());
    review_page(&mut app, OPEN_ACTIONS);
    let budget = "label:/Select action .*Check budget/";
    app.type_text(SEARCH, "Check budget").unwrap();
    app.wait_until("both budget checks", GONE, |s| s.count(budget) == Ok(2))
        .unwrap();
    let inspect = |app: &mut Headless, project: &str, subject: &str, date: &str| {
        app.clear(SEARCH).unwrap();
        app.type_text(SEARCH, &format!("Check budget {project}"))
            .unwrap();
        app.wait_until("one budget check in this project", GONE, |s| {
            s.count(budget) == Ok(1) && s.count("label:/Select action /") == Ok(1)
        })
        .unwrap();
        press(app, budget);
        press(app, PREVIEW);
        for detail in ["Check budget", project, subject, date] {
            app.wait_for(&format!("id:triage-preview >> text:/{detail}/"))
                .unwrap();
        }
    };

    // The desktop fixture uses UTC. Train inherits its flag. Hotel has a
    // local date two days before its flag. Only Hotel changes hands.
    inspect(&mut app, "Private travel", "Train receipt", "2030-01-03");
    press(&mut app, "role:button[Back]");
    press(&mut app, budget);
    assert!(!app.screen().enabled(PREVIEW).unwrap());
    inspect(&mut app, "Orion launch", "Hotel receipt", "2030-01-02");
    for excluded in [
        "Train receipt",
        "Private travel",
        "2030-01-03",
        "2030-01-04",
    ] {
        assert!(
            !app.screen()
                .matches(&format!("id:triage-preview >> text:/{excluded}/"))
                .unwrap()
        );
    }
    app.type_text(PERSON, "Morgan").unwrap();
    press(&mut app, ASSIGN);
    app.wait_for("role:button[Undo changes (1)]").unwrap();
    let (_, record, _) = expected
        .iter_mut()
        .find(|(id, _, _)| *id == hotel.message.id)
        .unwrap();
    let task = record.task.as_mut().unwrap();
    task.steps
        .iter_mut()
        .find(|step| step.title == "Check budget")
        .unwrap()
        .person = "Morgan".into();
    assert_eq!(saved(&db), expected);
    assert_eq!(flags(), original_flags);
}

#[test]
fn an_unreadable_legacy_owner_is_neither_unassigned_nor_an_assignment_suggestion() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let hidden = "\u{200b}";
    for mut row in waiting_tasks(&db) {
        let task = row.record.task.as_mut().unwrap();
        task.steps = if row.message.subject == "Hotel receipt" {
            vec![step("\u{200d}", hidden, false)]
        } else {
            vec![step("Check rates", "Robin", false)]
        };
        db.set_message_record(row.message.id, &row.record).unwrap();
    }
    let original = saved(&db);
    let mut app = desktop(dir.path());
    review_page(&mut app, OPEN_ACTIONS);
    app.wait_for("label:/Select action .*Untitled action/")
        .unwrap();
    app.wait_for("id:triage-actions >> text:/Unreadable owner label/")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:triage-actions >> text:/Unassigned/")
            .unwrap()
    );
    press(&mut app, ALL_MATCHES);
    press(&mut app, PREVIEW);
    let suggest = "role:button[Choose an existing action owner]";
    app.wait_until("load only readable suggestions", GONE, |s| {
        s.enabled(suggest) == Ok(true)
    })
    .unwrap();
    press(&mut app, suggest);
    app.wait_for("role:menuitem[Robin]").unwrap();
    assert!(
        !app.screen()
            .matches(&format!("role:menuitem[{hidden}]"))
            .unwrap()
    );
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitem[Robin]", GONE).unwrap();
    app.type_text(PERSON, hidden).unwrap();
    press(&mut app, ASSIGN);
    app.wait_for("text:Unreadable owner label").unwrap();
    assert!(app.screen().matches(PERSON).unwrap());
    assert_eq!(saved(&db), original);

    app.clear(PERSON).unwrap();
    app.type_text(PERSON, "Kai").unwrap();
    press(&mut app, ASSIGN);
    app.wait_for(UNDO_TWO).unwrap();
    let mut assigned = original.clone();
    for (_, record, _) in &mut assigned {
        for action in &mut record.task.as_mut().unwrap().steps {
            action.person = "Kai".into();
        }
    }
    assert_eq!(saved(&db), assigned);
    press(&mut app, UNDO_TWO);
    app.wait_for("Follow-ups restored · 2.").unwrap();
    assert_eq!(saved(&db), original);
}
