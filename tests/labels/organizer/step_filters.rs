//! Action owners are independent of the follow-up's owner or contact.

use super::*;
use fluxmail_proto::TaskStep;

#[path = "step_filters/owner.rs"]
mod owner;

const FILTER: &str = "role:button[Filter messages]";
const OPEN_ACTIONS: &str = "role:menuitemradio[Open actions]";
const UNASSIGNED: &str = "role:menuitemradio[Unassigned actions]";
const OTHER: &str = "id:organizer-rows >> text:Other follow-up";
const EMPTY: &str = "No local mail matches. Try another account or filter.";

fn seed_actions(data: &Path, multiple_accounts: bool) {
    if multiple_accounts {
        seed_another_team(data);
    } else {
        seed_project(data);
    }
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    for mut row in waiting_tasks(&db) {
        let task = row.record.task.as_mut().unwrap();
        // The hotel has a follow-up contact, but nobody owns its open
        // action. The train is the reverse. Both have an unowned done item.
        let train = row.message.subject == "Train receipt";
        assert_eq!(task.person.is_empty(), train);
        task.steps = vec![
            TaskStep {
                title: "Confirm rates".to_owned(),
                person: if train { "Lee" } else { "" }.to_owned(),
                done: false,
                ..Default::default()
            },
            TaskStep {
                title: "Reserve seat".to_owned(),
                done: true,
                ..Default::default()
            },
        ];
        db.set_message_record(row.message.id, &row.record).unwrap();
    }
}

fn press(app: &mut Headless, selector: &str) {
    app.wait_for(selector).unwrap();
    app.press(selector).unwrap();
}

#[test]
fn completing_the_last_open_action_removes_the_row_without_closing_the_follow_up() {
    let dir = tempdir().unwrap();
    seed_actions(dir.path(), false);
    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    press(&mut app, HOTEL_PICK);
    press(&mut app, FILTER);
    press(&mut app, UNASSIGNED);
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    assert!(!app.screen().matches("text:1 selected on page").unwrap());
    press(&mut app, HOTEL);
    press(&mut app, "id:record-actions");
    press(&mut app, "label:Complete action 1, Confirm rates");
    press(&mut app, "role:button[Apply actions]");
    app.wait_for("2/2 done").unwrap();
    save(&mut app).unwrap();
    app.wait_for(EMPTY).unwrap();
    press(&mut app, FILTER);
    press(&mut app, OPEN_ACTIONS);
    app.wait_for(TRAIN).unwrap();
    assert!(!app.screen().matches(HOTEL).unwrap());
    press(&mut app, FILTER);
    press(&mut app, "role:menuitemradio[Waiting for reply]");
    app.wait_for(HOTEL).unwrap();
    app.wait_for("id:organizer-rows >> text:/Actions done · 2.2/")
        .unwrap();
}

#[test]
fn unassigned_actions_restore_with_the_account_project_contact_and_applied_search() {
    let dir = tempdir().unwrap();
    seed_actions(dir.path(), true);
    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    app.wait_for(OTHER).unwrap();
    press(&mut app, FILTER);
    press(&mut app, UNASSIGNED);
    app.wait_for(HOTEL).unwrap();
    app.wait_for(OTHER).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    press(&mut app, TEAM_FILTER);
    let choose = "role:button[Choose an account]";
    let ada = "role:menuitemradio[ada@example.org]";
    press(&mut app, choose);
    press(&mut app, ada);
    app.type_text("label:Project", "Travel %_2026").unwrap();
    app.type_text("label:Owner or contact", "@Tanya").unwrap();
    press(&mut app, APPLY_FILTER);
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(OTHER, GONE).unwrap();
    app.type_text(ORGANIZER_TERM, "Confirm rates").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(HOTEL).unwrap();
    save_daily_view(&mut app);
    app.wait_for("id:task-views >> text:/Unassigned actions · Project/")
        .unwrap();
    drop(app);

    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    app.wait_for(OTHER).unwrap();
    press(&mut app, VIEWS);
    press(&mut app, choose);
    press(&mut app, "role:menuitemradio[ben@example.org]");
    app.wait_for("No saved views for this account.").unwrap();
    assert!(!app.screen().matches(VIEW_DAILY).unwrap());
    press(&mut app, choose);
    press(&mut app, ada);
    press(&mut app, VIEW_DAILY);
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(OTHER, GONE).unwrap();
    assert!(!app.screen().matches(TRAIN).unwrap());
    app.wait_for("text:Unassigned actions").unwrap();
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("Confirm rates")
    );
    press(&mut app, TEAM_FILTER);
    app.wait_for(APPLY_FILTER).unwrap();
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Travel %_2026")
    );
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("@Tanya")
    );
}

#[test]
fn phone_unassigned_actions_refresh_after_assigning_and_open_actions_stay_in_saved_view() {
    let dir = tempdir().unwrap();
    seed_actions(dir.path(), false);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    press(&mut app, OPEN);
    app.wait_for(HOTEL).unwrap();
    press(&mut app, FILTER);
    app.wait_for(UNASSIGNED).unwrap();
    for selector in [OPEN_ACTIONS, UNASSIGNED] {
        let layout = app.screen().layout(selector).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "{selector}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    press(&mut app, OPEN_ACTIONS);
    app.wait_for(TRAIN).unwrap();
    save_daily_view(&mut app);
    app.wait_for("id:task-views >> text:Open actions").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(VIEW_DAILY, GONE).unwrap();
    press(&mut app, FILTER);
    press(&mut app, UNASSIGNED);
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    press(&mut app, HOTEL);
    press(&mut app, "id:record-actions");
    press(&mut app, "role:button[Edit action 1, Confirm rates]");
    let owner = "id:record-action-editor >> label:Action owner";
    app.wait_for(owner).unwrap();
    app.type_text(owner, "Alex").unwrap();
    press(&mut app, "role:button[Keep changes]");
    press(&mut app, "role:button[Apply actions]");
    app.wait_for(SAVE).unwrap();
    save(&mut app).unwrap();
    app.wait_for(EMPTY).unwrap();
    press(&mut app, VIEWS);
    press(&mut app, VIEW_DAILY);
    app.wait_for("text:Open actions").unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for(TRAIN).unwrap();
}
