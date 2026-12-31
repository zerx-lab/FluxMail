//! The checklist stages private actions in the record editor. Only the
//! final save can modify the record, even after a reply arrives.
use super::*;
use fluxmail_proto::{Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus, TaskStep};

const EDIT: &str = "role:button[Review checklist…]";
const PICK: &str = "id:reply-checklist";
const FIND: &str = "id:reply-checklist >> label:Find recipient address";
const TITLE: &str = "label:Action for each person";
const CC: &str = "role:switch[Include Cc recipients]";
const LIN: &str = "label:lin@example.org, To";
const KIM: &str = "label:kim@example.org, To";
const JULES: &str = "label:jules@example.org, Cc";
const ZERO: &str = "role:button[Add to follow-up (0)]";
const ONE: &str = "role:button[Add to follow-up (1)]";
const TWO: &str = "role:button[Add to follow-up (2)]";
const SAVE: &str = "role:button[Save record]";

fn open(app: &mut Headless) {
    app.wait_for(EDIT).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(PICK).unwrap();
    app.wait_for(ZERO).unwrap();
    assert!(!app.screen().enabled(ZERO).unwrap());
}

fn current() -> MessageRecord {
    MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            note: "Internal".into(),
            person: "Chair".into(),
            project: "Board".into(),
            remind_at: Some(1_900_000_000),
            steps: vec![TaskStep {
                title: "Send minutes".into(),
                person: "Office".into(),
                done: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        expense: Some(Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(4550),
            currency: "USD".into(),
            number: "Q4".into(),
            note: "Venue".into(),
            ..Expense::default()
        }),
        ..Default::default()
    }
}

#[test]
fn staging_reviewers_preserves_private_work_and_a_reply_never_completes_an_action() {
    let dir = tempdir().unwrap();
    let (inbox, id) = fixture_with(dir.path(), true, |_| {});
    let mut expected = current();
    db(dir.path()).set_message_record(id, &expected).unwrap();
    let mut app = desktop(dir.path());
    review(&mut app, false);
    open(&mut app);
    app.wait_for(LIN).unwrap();
    assert!(!app.screen().matches(JULES).unwrap());
    app.press(CC).unwrap();
    app.wait_for(JULES).unwrap();
    for address in [
        "blind@example.org",
        "ada@example.org",
        ALIAS,
        "LIN@EXAMPLE.ORG",
    ] {
        assert!(
            !app.screen()
                .matches(&format!("{PICK} >> text:{address}"))
                .unwrap()
        );
    }
    // A row not yet picked still shows its box.
    assert!(
        app.screen()
            .matches(&format!("{PICK} >> id:check-mark"))
            .unwrap()
    );
    app.press(KIM).unwrap();
    app.press(JULES).unwrap();
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Review Q4").unwrap();
    db(dir.path())
        .insert_messages(
            inbox,
            vec![answer(10, "kim@example.org", "Just replied", SENT_ID)],
        )
        .unwrap();
    app.press(TWO).unwrap();
    app.wait_for("1/3 done").unwrap();
    assert!(!app.screen().matches("role:button[Remove record]").unwrap());
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Internal")
    );
    assert_eq!(
        db(dir.path()).message_record(id).unwrap().as_ref(),
        Some(&expected)
    );
    app.press(SAVE).unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    expected
        .task
        .as_mut()
        .unwrap()
        .steps
        .extend(
            ["kim@example.org", "jules@example.org"].map(|email| TaskStep {
                title: "Review Q4".into(),
                person: email.into(),
                done: false,
                ..Default::default()
            }),
        );
    let db = db(dir.path());
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn cancelling_either_review_never_creates_a_task_or_sends_anything() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut app = desktop(dir.path());
    review(&mut app, false);
    open(&mut app);
    app.press(LIN).unwrap();
    app.wait_for(ONE).unwrap();
    app.press("id:reply-checklist >> role:button[Cancel]")
        .unwrap();
    app.wait_for_gone(PICK, GONE).unwrap();
    open(&mut app);
    app.press(KIM).unwrap();
    app.press(ONE).unwrap();
    app.wait_for("0/1 done").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    let db = db(dir.path());
    assert_eq!(
        db.message_record(id).unwrap(),
        Some(MessageRecord::default())
    );
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn conflicting_follow_up_stops_reviewers_before_the_form_or_the_final_save() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut app = desktop(dir.path());
    review(&mut app, false);
    open(&mut app);
    app.press(KIM).unwrap();
    let mut changed = current();
    db(dir.path()).set_message_record(id, &changed).unwrap();
    app.press(ONE).unwrap();
    app.wait_for("text:/This record changed elsewhere/")
        .unwrap();
    assert!(!app.screen().matches(SAVE).unwrap());
    app.press("id:reply-checklist >> role:button[Cancel]")
        .unwrap();
    app.wait_for_gone(PICK, GONE).unwrap();
    open(&mut app);
    app.press(KIM).unwrap();
    app.press(ONE).unwrap();
    app.wait_for(SAVE).unwrap();
    changed.task.as_mut().unwrap().note = "Edited while reviewing".into();
    db(dir.path()).set_message_record(id, &changed).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/This record changed elsewhere/")
        .unwrap();
    assert_eq!(db(dir.path()).message_record(id).unwrap(), Some(changed));
}

#[test]
fn reviewers_respect_completed_actions_remaining_capacity_and_closed_follow_ups() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut record = current();
    let task = record.task.as_mut().unwrap();
    task.steps
        .extend((2..MailTask::MAX_STEPS).map(|index| TaskStep {
            title: format!("Prior {index}"),
            done: true,
            ..Default::default()
        }));
    task.steps.first_mut().unwrap().title = "Confirm the review".into();
    task.steps.first_mut().unwrap().person = "LIN@EXAMPLE.ORG".into();
    db(dir.path()).set_message_record(id, &record).unwrap();
    let mut app = desktop(dir.path());
    review(&mut app, false);
    open(&mut app);
    let repeated = "label:lin@example.org, Already on this checklist";
    app.wait_for(repeated).unwrap();
    assert!(!app.screen().enabled(repeated).unwrap());
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Confirm the review again").unwrap();
    app.wait_for(LIN).unwrap();
    app.press(LIN).unwrap();
    app.wait_for(ONE).unwrap();
    assert!(!app.screen().enabled(KIM).unwrap());
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Confirm the review").unwrap();
    app.wait_for(repeated).unwrap();
    assert!(!app.screen().enabled(ONE).unwrap());
    app.press(repeated).unwrap();
    app.press(KIM).unwrap();
    app.press(ONE).unwrap();
    app.wait_for("49/50 done").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    let mut full = db(dir.path()).message_record(id).unwrap().unwrap();
    let task = full.task.as_mut().unwrap();
    assert_eq!(task.steps.len(), MailTask::MAX_STEPS);
    let last = task.steps.last_mut().unwrap();
    assert_eq!(last.person, "kim@example.org");
    assert!(!last.done);
    app.press(OPTIONS).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(FOLLOW).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for("text:/This follow-up already has 50 actions/")
        .unwrap();
    assert!(!app.screen().matches(ZERO).unwrap());
    app.press("id:reply-checklist >> role:button[Cancel]")
        .unwrap();
    app.wait_for_gone(PICK, GONE).unwrap();
    task.steps.pop();
    task.status = TaskStatus::Done;
    task.remind_at = None;
    db(dir.path()).set_message_record(id, &full).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for("text:/This follow-up is complete/").unwrap();
    assert!(!app.screen().matches(ZERO).unwrap());
    assert_eq!(db(dir.path()).message_record(id).unwrap(), Some(full));
}

#[test]
fn reviewers_omit_other_local_identities_and_recheck_the_original_sender_on_save() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut storage = db(dir.path());
    account(&mut storage, "kim@example.org", false);
    let sender = storage
        .identities(None)
        .unwrap()
        .into_iter()
        .find(|identity| identity.address.as_str() == ALIAS)
        .unwrap();
    let mut app = desktop(dir.path());
    open_review(&mut app, false);
    app.wait_for("No mail found 0 · Linked 1 · Check 1")
        .unwrap();
    open(&mut app);
    app.wait_for(LIN).unwrap();
    assert!(!app.screen().matches(KIM).unwrap());
    app.press(LIN).unwrap();
    app.press(ONE).unwrap();
    app.wait_for(SAVE).unwrap();
    storage.delete_identity(sender.id).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/The original message, sender or selected recipients changed/")
        .unwrap();
    assert_eq!(
        storage.message_record(id).unwrap(),
        Some(MessageRecord::default())
    );
    assert!(storage.outbox(None).unwrap().is_empty());
}

#[test]
fn phone_reviewers_keep_their_addresses_across_scrolling_search_and_hiding_cc() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |sent| {
        sent.to
            .extend((1..=80).map(|index| person(&format!("reviewer{index}@example.org"))));
    });
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    open_review(&mut app, true);
    app.wait_for("No mail found 81 · Linked 1 · Check 1")
        .unwrap();
    let search = "label:Find recipient address";
    app.wait_for(READ).unwrap();
    check_phone_result(&app, READ);
    app.type_text(search, "kim@").unwrap();
    app.wait_for_gone(READ, GONE).unwrap();
    app.wait_for(FOLLOW).unwrap();
    check_phone_result(&app, FOLLOW);
    assert!(app.screen().enabled(FOLLOW).unwrap());
    app.clear(search).unwrap();
    app.wait_for(READ).unwrap();
    open(&mut app);
    app.wait_for(LIN).unwrap();
    app.scroll("id:review-action-people", px(10_000.0)).unwrap();
    let last = "label:reviewer80@example.org, To";
    app.wait_for(last).unwrap();
    app.press(last).unwrap();
    app.wait_for(ONE).unwrap();
    app.type_text(FIND, "jules@").unwrap();
    app.press(CC).unwrap();
    app.wait_for(JULES).unwrap();
    app.press(JULES).unwrap();
    app.wait_for(TWO).unwrap();
    app.clear(FIND).unwrap();
    app.type_text(FIND, "lin@").unwrap();
    app.wait_for(LIN).unwrap();
    app.press(CC).unwrap();
    app.wait_for(ONE).unwrap();
    for control in [ONE, LIN] {
        let bounds = app.screen().layout(control).unwrap().unwrap();
        assert!(!bounds.hidden && !bounds.clipped, "{control} {bounds:?}");
    }
    app.press(ONE).unwrap();
    app.wait_for(SAVE).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    let stored = db(dir.path()).message_record(id).unwrap().unwrap();
    assert_eq!(
        stored.task.unwrap().steps,
        [TaskStep {
            title: "Confirm the review".into(),
            person: "reviewer80@example.org".into(),
            done: false,
            ..Default::default()
        }]
    );
}
