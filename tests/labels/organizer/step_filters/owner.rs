//! Follow one person's remaining work, independently of the parent contact.

use super::*;

const DETAILS: &str = "role:button[Project, contact, action owner]";
const OWNER: &str = "label:Action owner";
const SUGGEST: &str = "role:button[Choose an existing action owner]";
const ACCOUNT: &str = "role:button[Choose an account]";
const ADA: &str = "role:menuitemradio[ada@example.org]";
const BEN: &str = "role:menuitemradio[ben@example.org]";
const PROJECT: &str = "Travel %_2026";

fn seed_owners(data: &Path, multiple_accounts: bool) -> SqliteStorage {
    seed_actions(data, multiple_accounts);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    for mut row in waiting_tasks(&db) {
        let task = row.record.task.as_mut().unwrap();
        task.project = PROJECT.into();
        task.person = if multiple_accounts { "@Tanya" } else { "Lee" }.into();
        let open = task.steps.first_mut().unwrap();
        open.person = "Lee".into();
        if row.message.subject == "Train receipt" {
            // Lee finished this work. A superseded copy still has Lee's
            // action open, and Lee Chen has other work on the current copy.
            row.record.other_tasks.push(task.clone());
            task.steps.first_mut().unwrap().person = "Lee Chen".into();
            task.steps.last_mut().unwrap().person = "Lee".into();
        } else if row.message.subject == "Other follow-up" {
            task.steps.push(TaskStep {
                title: "Review budget".into(),
                person: "Ben only".into(),
                done: false,
                ..Default::default()
            });
        }
        db.set_message_record(row.message.id, &row.record).unwrap();
    }
    db
}

fn add_near_matches(db: &mut SqliteStorage) {
    let hotel = waiting_tasks(db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    // Each of these has work for Lee and differs in just one other filter.
    for (uid, subject, project, person, title) in [
        (3, "Budget request", PROJECT, "@Tanya", "Send invoice"),
        (4, "Other project", "Travel 2027", "@Tanya", "Confirm rates"),
        (5, "Other contact", PROJECT, "Ari", "Confirm rates"),
    ] {
        let mut record = hotel.record.clone();
        let task = record.task.as_mut().unwrap();
        task.project = project.into();
        task.person = person.into();
        task.steps.first_mut().unwrap().title = title.into();
        let id = db
            .insert_messages(hotel.message.mailbox, vec![message(uid, subject)])
            .unwrap()
            .added
            .first()
            .unwrap()
            .id;
        db.set_message_record(id, &record).unwrap();
    }
}

fn open_filter(app: &mut Headless) {
    press(app, OPEN);
    app.wait_for(HOTEL).unwrap();
    press(app, FILTER);
    press(app, OPEN_ACTIONS);
    press(app, DETAILS);
}

fn suggestions(app: &mut Headless) {
    app.wait_until("action owners for the chosen account", GONE, |s| {
        s.enabled(SUGGEST) == Ok(true)
    })
    .unwrap();
    app.press(SUGGEST).unwrap();
    app.wait_for("role:menuitem[Lee]").unwrap();
}

#[test]
fn saved_owner_view_restores_the_applied_project_contact_and_search_for_one_account() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), true);
    add_near_matches(&mut db);
    drop(db);
    let mut app = desktop(dir.path());
    open_filter(&mut app);
    press(&mut app, ACCOUNT);
    press(&mut app, ADA);
    app.type_text("label:Project", PROJECT).unwrap();
    app.type_text("label:Owner or contact", "@Tanya").unwrap();
    suggestions(&mut app);
    press(&mut app, "role:menuitem[Lee]");
    press(&mut app, APPLY_FILTER);
    let budget = "id:organizer-rows >> text:Budget request";
    app.wait_for(budget).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    press(&mut app, "id:organizer-page");
    app.wait_for("2 selected on page").unwrap();
    press(&mut app, "id:organizer-page");
    app.type_text(ORGANIZER_TERM, "Confirm rates").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for_gone(budget, GONE).unwrap();
    app.wait_for(HOTEL).unwrap();
    save_daily_view(&mut app);
    app.wait_for("id:task-views >> text:/Action owner · Lee/")
        .unwrap();
    drop(app);

    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    app.wait_for(OTHER).unwrap();
    press(&mut app, VIEWS);
    press(&mut app, ACCOUNT);
    press(&mut app, ADA);
    press(&mut app, VIEW_DAILY);
    app.wait_for("text:Open actions").unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(OTHER, GONE).unwrap();
    press(&mut app, "id:organizer-page");
    app.wait_for("1 selected on page").unwrap();
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("Confirm rates")
    );
    press(&mut app, DETAILS);
    app.wait_for(OWNER).unwrap();
    for (input, value) in [
        ("label:Project", PROJECT),
        ("label:Owner or contact", "@Tanya"),
        (OWNER, "Lee"),
    ] {
        assert_eq!(app.screen().input_text(input).unwrap(), Some(value));
    }
}

#[test]
fn account_changes_clear_owner_input_suggestions_and_the_applied_condition() {
    let dir = tempdir().unwrap();
    seed_owners(dir.path(), true);
    let mut app = desktop(dir.path());
    open_filter(&mut app);
    app.wait_for(ACCOUNT).unwrap();
    assert!(!app.screen().matches(SUGGEST).unwrap());
    press(&mut app, ACCOUNT);
    press(&mut app, ADA);
    suggestions(&mut app);
    assert!(!app.screen().matches("role:menuitem[Ben only]").unwrap());
    press(&mut app, "role:menuitem[Lee Chen]");
    assert_eq!(app.screen().input_text(OWNER).unwrap(), Some("Lee Chen"));
    press(&mut app, ACCOUNT);
    press(&mut app, BEN);
    assert_eq!(app.screen().input_text(OWNER).unwrap(), Some(""));
    assert!(!app.screen().enabled(APPLY_FILTER).unwrap());
    suggestions(&mut app);
    assert!(!app.screen().matches("role:menuitem[Lee Chen]").unwrap());
    press(&mut app, "role:menuitem[Ben only]");
    press(&mut app, APPLY_FILTER);
    app.wait_for(OTHER).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    press(&mut app, "role:button[Account]");
    press(&mut app, "role:menuitemradio[All accounts]");
    // The applied values belong to the mailbox even for an unsaved view.
    app.wait_for("text:Open and waiting").unwrap();
    app.wait_for(TRAIN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for(OTHER).unwrap();
    press(&mut app, FILTER);
    press(&mut app, OPEN_ACTIONS);
    press(&mut app, DETAILS);
    press(&mut app, ACCOUNT);
    press(&mut app, BEN);
    assert_eq!(app.screen().input_text(OWNER).unwrap(), Some(""));
}

#[test]
fn phone_open_actions_match_an_unfinished_owner_exactly_and_reset_on_leaving() {
    let dir = tempdir().unwrap();
    seed_owners(dir.path(), false);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    open_filter(&mut app);
    app.wait_for(OWNER).unwrap();
    app.type_text("label:Project", PROJECT).unwrap();
    for control in [OWNER, SUGGEST, APPLY_FILTER] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        if layout.clipped {
            app.scroll(control, layout.bounds.origin.y - px(280.0))
                .unwrap();
        }
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.type_text(OWNER, "  lEe  ").unwrap();
    press(&mut app, APPLY_FILTER);
    app.wait_for_gone(TRAIN, GONE).unwrap();
    app.wait_for(HOTEL).unwrap();
    press(&mut app, HOTEL_PICK);
    app.wait_for("1 selected").unwrap();
    press(&mut app, FILTER);
    press(&mut app, "role:menuitemradio[Waiting for reply]");
    app.wait_for(TRAIN).unwrap();
    assert!(!app.screen().matches("text:1 selected").unwrap());
    press(&mut app, TEAM_FILTER);
    app.wait_for(APPLY_FILTER).unwrap();
    assert!(!app.screen().matches(OWNER).unwrap());
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some(PROJECT)
    );
    app.press_key("escape").unwrap();
    app.wait_for_gone(APPLY_FILTER, GONE).unwrap();
    press(&mut app, FILTER);
    press(&mut app, OPEN_ACTIONS);
    app.wait_for(TRAIN).unwrap();
    press(&mut app, DETAILS);
    app.wait_for(OWNER).unwrap();
    assert_eq!(app.screen().input_text(OWNER).unwrap(), Some(""));
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some(PROJECT)
    );
}

#[test]
fn switching_owner_accounts_then_reviewing_the_project_week_uses_its_own_scope() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), true);
    // Ben has the same project and contact and a deadline this week.
    // Only the account boundary keeps this task out of Ada's report.
    let mut other = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Other follow-up")
        .unwrap();
    let task = other.record.task.as_mut().unwrap();
    task.due = Some(i64::try_from(MORNING).unwrap());
    task.remind_at = None;
    db.set_message_record(other.message.id, &other.record)
        .unwrap();
    drop(db);

    let mut app = desktop(dir.path());
    open_filter(&mut app);
    press(&mut app, ACCOUNT);
    press(&mut app, BEN);
    app.type_text(OWNER, "Ben only").unwrap();
    press(&mut app, APPLY_FILTER);
    app.wait_for_gone(HOTEL, GONE).unwrap();
    app.type_text(ORGANIZER_TERM, "Review budget").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(OTHER).unwrap();
    press(&mut app, DETAILS);
    press(&mut app, ACCOUNT);
    press(&mut app, ADA);
    assert_eq!(app.screen().input_text(OWNER).unwrap(), Some(""));
    app.type_text(OWNER, "Lee Chen").unwrap();
    app.type_text("label:Project", PROJECT).unwrap();
    app.type_text("label:Owner or contact", "@Tanya").unwrap();
    press(&mut app, APPLY_FILTER);
    app.wait_for("text:Open actions").unwrap();
    app.wait_for(TRAIN).unwrap();
    app.wait_for_gone(OTHER, GONE).unwrap();
    assert_eq!(app.screen().input_text(ORGANIZER_TERM).unwrap(), Some(""));
    assert!(!app.screen().matches(HOTEL).unwrap());

    // Train is Lee Chen's only action and outside the week. Hotel is in
    // the week, assigned to Lee, and not in the current search results.
    app.type_text(ORGANIZER_TERM, "Train receipt").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(TRAIN).unwrap();
    press(&mut app, PROGRESS);
    app.wait_for("text:/Action owner, search and status filters don’t apply/")
        .unwrap();
    assert!(!app.screen().matches(OWNER).unwrap());
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some(PROJECT)
    );
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("@Tanya")
    );
    press(&mut app, REVIEW_WEEK);
    app.wait_for("id:weekly-review >> text:/Local follow-ups · 1/")
        .unwrap();
    app.answer_dialogs_myself();
    press(&mut app, REVIEW_COPY);
    app.wait_until("copy project report", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy report".into()))
        .unwrap();
    app.wait_for("Project report copied.").unwrap();
    let report = app.screen().clipboard().unwrap();
    assert!(report.contains("Hotel receipt") && report.contains("@Tanya"));
    for private in [
        "Train receipt",
        "Lee Chen",
        "Other follow-up",
        "Ben only",
        "Review budget",
        "Check the booking",
    ] {
        assert!(
            !report.contains(private),
            "unexpected {private} in {report}"
        );
    }
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("Train receipt")
    );
    app.wait_for(TRAIN).unwrap();
    assert!(!app.screen().matches(HOTEL).unwrap());
}
