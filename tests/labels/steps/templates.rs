use super::*;

const TEMPLATES: &str = "role:button[Templates…]";
const PREVIEW: &str = "role:button[Preview changes]";
const APPLY_PLAN: &str = "role:button[Add to draft]";
const NAME: &str = "label:Template name";
const PHRASE: &str = "label:Subject phrase or project ID";

fn add_mail(dir: &Path, id: MessageId, uid: u32, topic: &str, task: &MailTask) -> MessageId {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let inbox = db.summaries(&[id]).unwrap().first().unwrap().mailbox;
    let id = db
        .insert_messages(inbox, vec![message(uid, topic)])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    db.set_message_record(
        id,
        &MessageRecord {
            task: Some(task.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    id
}

fn open(app: &mut Headless, row: &str) {
    press(app, row);
    app.wait_for(SAVE).unwrap();
    app.scroll("id:record-editor", px(4000.0)).unwrap();
    press(app, TEMPLATES);
    app.wait_for(PREVIEW).unwrap();
}

fn save(app: &mut Headless, phrase: &str) {
    press(app, "role:button[Save as template…]");
    app.wait_for(NAME).unwrap();
    app.type_text(NAME, "Quotes").unwrap();
    app.type_text(PHRASE, phrase).unwrap();
    app.settle();
    let layout = app
        .screen()
        .layout("role:button[Save template]")
        .unwrap()
        .unwrap();
    assert!(!layout.hidden && !layout.clipped, "{layout:?}");
    press(app, "role:button[Save template]");
    app.wait_for(PREVIEW).unwrap();
}

fn cancel(app: &mut Headless) {
    press(app, "role:button[Cancel]");
    app.wait_for_gone(SAVE, GONE).unwrap();
}

#[test]
fn supplier_checklists_survive_a_restart_but_changes_require_explicit_preview_and_save() {
    let dir = tempdir().unwrap();
    let mut compare = action("Compare quotes", false);
    compare.person = "Old owner".into();
    compare.remind_at = Some(1_900_100_000);
    compare.due = Some(1_900_200_000);
    let first = setup(
        dir.path(),
        vec![
            action("Check tax", true),
            compare,
            action("Confirm dates", true),
        ],
    );
    let before = MailTask {
        project: "Current project".into(),
        steps: vec![TaskStep {
            person: "Current owner".into(),
            ..action("Check TAX", true)
        }],
        note: "Keep the supplier code".into(),
        person: "Procurement".into(),
        due: Some(1_900_300_000),
        remind_at: Some(1_900_000_000),
        ..Default::default()
    };
    let second = add_mail(dir.path(), first, 2, "RFQ-12 quotes", &before);
    let wrong = add_mail(dir.path(), first, 3, "RFQ-120 quotes", &before);
    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    open(&mut app, ROW);
    save(&mut app, "RFQ-12");
    assert!(!app.screen().enabled(PREVIEW).unwrap());
    press(&mut app, "id:templates-close");
    cancel(&mut app);
    drop(app);

    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    open(&mut app, "id:organizer-rows >> text:RFQ-120 quotes");
    assert!(!app.screen().enabled(PREVIEW).unwrap());
    press(&mut app, "id:templates-close");
    cancel(&mut app);
    for keep in [false, true] {
        open(&mut app, "id:organizer-rows >> text:RFQ-12 quotes");
        press(&mut app, PREVIEW);
        app.wait_for("Keep current project · Current project")
            .unwrap();
        app.wait_for("Keep existing · Check tax").unwrap();
        app.wait_for("Add · Compare quotes").unwrap();
        assert!(!app.screen().matches("text:/Old owner/").unwrap());
        press(&mut app, APPLY_PLAN);
        app.wait_for("Added to this draft. Save the record to keep it.")
            .unwrap();
        if !keep {
            cancel(&mut app);
            assert_eq!(stored(dir.path(), second), before);
            continue;
        }
        press(&mut app, TEMPLATES);
        press(&mut app, PREVIEW);
        app.wait_for(APPLY_PLAN).unwrap();
        assert!(!app.screen().enabled(APPLY_PLAN).unwrap());
        press(&mut app, "id:templates-back");
        press(&mut app, "id:templates-close");
        press(&mut app, SAVE);
        app.wait_for_gone(SAVE, GONE).unwrap();
    }
    drop(app);
    assert_eq!(stored(dir.path(), wrong), before);
    let mut expected = before;
    expected.steps.push(action("Compare quotes", false));
    expected.steps.push(action("Confirm dates", false));
    assert_eq!(stored(dir.path(), second), expected);
}

#[test]
fn editing_or_deleting_a_condition_does_not_overwrite_existing_follow_ups() {
    let dir = tempdir().unwrap();
    let id = setup(dir.path(), vec![action("Check quote", false)]);
    let before = stored(dir.path(), id);
    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    open(&mut app, ROW);
    save(&mut app, "minutes");
    assert!(app.screen().enabled(PREVIEW).unwrap());
    press(&mut app, "role:button[Edit conditions…]");
    app.wait_for(PHRASE).unwrap();
    app.clear(PHRASE).unwrap();
    app.type_text(PHRASE, "Other subject").unwrap();
    press(&mut app, "role:button[Save template]");
    app.wait_for(PREVIEW).unwrap();
    assert!(!app.screen().enabled(PREVIEW).unwrap());
    app.answer_dialogs_myself();
    for (n, choice) in [(1, "Cancel"), (2, "Delete template")] {
        press(&mut app, "role:button[Delete template]");
        app.wait_until("confirm deleting the template", GONE, |s| {
            s.dialogs().len() == n
        })
        .unwrap();
        app.answer_dialog(DialogAnswer::Press(choice.into()))
            .unwrap();
    }
    app.wait_for("text:/No templates for this mailbox/")
        .unwrap();
    press(&mut app, "id:templates-close");
    cancel(&mut app);
    drop(app);
    assert_eq!(stored(dir.path(), id), before);
}

#[test]
fn phone_templates_show_the_limit_without_partially_applying_a_long_checklist() {
    let dir = tempdir().unwrap();
    let id = setup(
        dir.path(),
        vec![action("Confirm dates", false), action("Review bids", false)],
    );
    let before = MailTask {
        steps: (1..MailTask::MAX_STEPS)
            .map(|n| action(&format!("Old {n}"), false))
            .collect(),
        ..Default::default()
    };
    let next = add_mail(dir.path(), id, 2, "Other minutes", &before);
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.clock = Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(MORNING));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(cfg).unwrap();
    press(&mut app, OPEN);
    open(&mut app, ROW);
    save(&mut app, "minutes");
    press(&mut app, "id:templates-close");
    cancel(&mut app);
    open(&mut app, "id:organizer-rows >> text:Other minutes");
    press(&mut app, PREVIEW);
    app.wait_for("text:/The whole checklist/").unwrap();
    let layout = app.screen().layout(APPLY_PLAN).unwrap().unwrap();
    assert!(!layout.hidden && !layout.clipped);
    assert!(!app.screen().enabled(APPLY_PLAN).unwrap());
    press(&mut app, "id:templates-back");
    press(&mut app, "id:templates-close");
    cancel(&mut app);
    drop(app);
    assert_eq!(stored(dir.path(), next), before);
}
