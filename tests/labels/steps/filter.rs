//! Search and status narrow the displayed rows, never the saved checklist.

use super::*;

const SEARCH: &str = "label:Action or owner";
const STATUS: &str = "role:button[Action status]";
const CLEAR: &str = "role:button[Clear filters]";
const EMPTY: &str = "No matching actions. Change the search or status.";

fn owned(title: &str, person: &str, done: bool) -> TaskStep {
    TaskStep {
        person: person.to_owned(),
        ..action(title, done)
    }
}

fn status(app: &mut Headless, choice: &str) {
    press(app, STATUS);
    press(app, &format!("role:menuitemradio[{choice}]"));
}

fn named<'a>(steps: &'a mut [TaskStep], title: &str) -> &'a mut TaskStep {
    steps.iter_mut().find(|step| step.title == title).unwrap()
}

#[test]
fn filtered_edits_undo_and_paste_preserve_hidden_actions_and_original_order() {
    let dir = tempdir().unwrap();
    let mut expected = vec![
        action("Send minutes", true),
        owned("Book meeting", "Lee", false),
        action("Check rates", false),
        owned("Book hotel", "Jo", false),
        owned("Send rates", "北区 Lee", true),
        owned("Reconcile rates", "北区 Lee", false),
        owned("Other booking", "Lee Chen", false),
        action("Notify team", true),
    ];
    let id = setup(dir.path(), expected.clone());
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    app.type_text(SEARCH, " 北区  RATes ").unwrap();
    app.wait_for("Showing 2").unwrap();
    status(&mut app, "Open");
    app.wait_for("Showing 1").unwrap();
    let edit = "role:button[Edit action 6, Reconcile rates]";
    press(&mut app, edit);
    press(&mut app, REMOVE);
    app.wait_for(EMPTY).unwrap();
    app.wait_for("Actions done · 3/7").unwrap();
    press(&mut app, "role:button[Undo removal]");
    app.wait_for("Actions done · 3/8").unwrap();
    press(&mut app, edit);
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Ask finance").unwrap();
    press(&mut app, KEEP);
    app.wait_for(EMPTY).unwrap();
    named(&mut expected, "Reconcile rates").title = "Ask finance".into();
    add(&mut app, "Archive quotes");
    expected.push(action("Archive quotes", false));
    app.wait_for("Actions done · 3/9").unwrap();
    app.wait_for("Showing 0").unwrap();

    // The duplicate belongs to a row hidden by both filters.
    let paste = "role:button[Paste from clipboard]";
    let append = "role:button[Add to list]";
    press(&mut app, "role:button[Add list…]");
    app.set_clipboard(Some("Book meeting\tLee".into()));
    press(&mut app, paste);
    app.wait_for("text:/Line 1 repeats an action/").unwrap();
    assert_eq!(app.screen().enabled(append), Ok(false));
    app.clear("label:Action list").unwrap();
    app.set_clipboard(Some("Publish rates\t北区\n[x] Private notes\tJo".into()));
    press(&mut app, paste);
    app.wait_for("text:/2 actions, 1 completed/").unwrap();
    press(&mut app, append);
    expected.extend([
        owned("Publish rates", "北区", false),
        owned("Private notes", "Jo", true),
    ]);
    app.wait_for("Actions done · 4/11").unwrap();
    app.wait_for("Showing 1").unwrap();
    app.wait_for("label:Complete action 10, Publish rates")
        .unwrap();
    press(&mut app, APPLY);
    app.wait_for("Action items · 4/11 done…").unwrap();
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    assert_eq!(stored(dir.path(), id).steps, expected);
}

#[test]
fn phone_filters_a_scrolled_full_list_and_toggles_only_the_matching_source_rows() {
    let dir = tempdir().unwrap();
    let review = "Review the revised budget with the procurement team";
    let mut expected: Vec<_> = (1..=MailTask::MAX_STEPS)
        .map(|n| match n {
            2 => action("Action 2", true),
            49 => owned(review, "Mia", false),
            50 => action("Action 50", false),
            _ => owned(&format!("Action {n}"), "Jo", false),
        })
        .collect();
    let id = setup(dir.path(), expected.clone());
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.clock = Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(MORNING));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(cfg).unwrap();
    edit_task(&mut app);
    app.scroll(LIST, px(10000.0)).unwrap();
    app.wait_for("label:Complete action 50, Action 50").unwrap();
    status(&mut app, "Open, no owner");
    app.wait_for("Showing 1").unwrap();
    assert_eq!(app.screen().enabled(ADD), Ok(false));
    assert_eq!(app.screen().enabled("role:button[Add list…]"), Ok(false));
    for control in [SEARCH, STATUS, CLEAR, APPLY, DISCARD] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    press(&mut app, "label:Complete action 50, Action 50");
    named(&mut expected, "Action 50").done = true;
    app.wait_for(EMPTY).unwrap();
    app.wait_for("Actions done · 2/50").unwrap();
    press(&mut app, CLEAR);
    app.wait_for("label:Complete action 1, Action 1").unwrap();
    app.type_text(SEARCH, "mia").unwrap();
    app.wait_for("Showing 1").unwrap();
    press(
        &mut app,
        "role:button[Edit action 49, Review the revised budget with the procurement team]",
    );
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Check revision").unwrap();
    press(&mut app, KEEP);
    named(&mut expected, review).title = "Check revision".into();
    app.wait_for("label:Complete action 49, Check revision")
        .unwrap();
    press(&mut app, CLEAR);
    status(&mut app, "Completed");
    app.wait_for("Showing 2").unwrap();
    press(&mut app, "label:Complete action 2, Action 2");
    named(&mut expected, "Action 2").done = false;
    app.wait_for("Showing 1").unwrap();
    app.wait_for("label:Complete action 50, Action 50").unwrap();
    press(&mut app, APPLY);
    app.wait_for("Action items · 1/50 done…").unwrap();
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let task = stored(dir.path(), id);
    assert_eq!(task.steps, expected);
    assert_eq!(task.person, "Chair");
    assert_eq!(task.remind_at, Some(1_900_000_000));
}

#[test]
fn short_lists_keep_filters_optional_and_discard_does_not_keep_a_partial_draft() {
    let dir = tempdir().unwrap();
    let original = vec![action("Confirm dates", false), owned("Review", "Lee", true)];
    let id = setup(dir.path(), original.clone());
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    assert!(!app.screen().matches(SEARCH).unwrap());
    press(&mut app, "role:button[Find and filter actions]");
    app.type_text(SEARCH, "Chair").unwrap();
    app.wait_for(EMPTY).unwrap();
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "dates").unwrap();
    app.submit(SEARCH).unwrap();
    press(&mut app, CHECK);
    app.wait_for("Actions done · 2/2").unwrap();
    press(&mut app, "role:button[Clear and hide action filters]");
    app.wait_for_gone(SEARCH, GONE).unwrap();
    app.wait_for("label:Complete action 2, Review").unwrap();
    press(&mut app, DISCARD);
    press(&mut app, MANAGE);
    app.wait_for("Actions done · 1/2").unwrap();
    assert!(!app.screen().matches(SEARCH).unwrap());
    assert_eq!(stored(dir.path(), id).steps, original);
}

#[test]
fn invisible_action_text_cannot_replace_a_title_or_owner_or_partially_append_a_table() {
    let dir = tempdir().unwrap();
    let original = owned("Confirm dates", "Alice", false);
    let id = setup(dir.path(), vec![original.clone()]);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    press(&mut app, CHANGE);
    let owner = "id:record-action-editor >> label:Action owner";
    app.wait_for(owner).unwrap();
    app.clear(owner).unwrap();
    app.type_text(owner, "\u{200b}").unwrap();
    press(&mut app, KEEP);
    app.wait_for("Unreadable owner label").unwrap();
    app.clear(owner).unwrap();
    let name = "علی\u{200c}رضا";
    app.type_text(owner, name).unwrap();
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "\u{200b}").unwrap();
    press(&mut app, KEEP);
    app.wait_for("Enter the action on one line, up to 240 characters.")
        .unwrap();
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "核对会议日期").unwrap();
    press(&mut app, KEEP);
    app.wait_for("核对会议日期").unwrap();
    let paste = "role:button[Paste from clipboard]";
    let append = "role:button[Add to list]";
    press(&mut app, "role:button[Add list…]");
    app.set_clipboard(Some("Book room\t李\nSend minutes\t\u{200b}".into()));
    press(&mut app, paste);
    app.wait_for("text:/Check line 2/").unwrap();
    assert_eq!(app.screen().enabled(append), Ok(false));
    app.press_key("escape").unwrap();
    app.wait_for("Actions done · 0/1").unwrap();
    press(&mut app, APPLY);
    assert_eq!(stored(dir.path(), id).steps, [original]);
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    assert_eq!(
        stored(dir.path(), id).steps,
        [owned("核对会议日期", name, false)]
    );
}

#[test]
fn old_unreadable_action_fields_stay_distinct_from_unassigned_and_allow_other_edits() {
    let dir = tempdir().unwrap();
    let hidden = "\u{200b}";
    let id = setup(
        dir.path(),
        vec![
            owned("Confirm dates", hidden, false),
            owned(hidden, "Lee", false),
        ],
    );
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    app.wait_for("Unreadable owner label").unwrap();
    app.wait_for("Untitled action").unwrap();
    press(&mut app, "role:button[Find and filter actions]");
    status(&mut app, "Open, no owner");
    app.wait_for(EMPTY).unwrap();
    press(&mut app, CLEAR);
    press(&mut app, CHANGE);
    app.type_text(TITLE, " again").unwrap();
    press(&mut app, KEEP);
    app.wait_for("Confirm dates again").unwrap();
    press(&mut app, "role:button[Edit action 2, Untitled action]");
    app.clear("id:record-action-editor >> label:Action owner")
        .unwrap();
    press(&mut app, KEEP);
    app.wait_for("Untitled action").unwrap();
    press(&mut app, APPLY);
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    assert_eq!(
        stored(dir.path(), id).steps,
        [
            owned("Confirm dates again", hidden, false),
            action(hidden, false),
        ]
    );
}
