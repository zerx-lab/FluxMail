use super::*;

#[path = "organizer/action_items.rs"]
mod action_items;
#[path = "organizer/inherited.rs"]
mod inherited;
#[path = "organizer/step_filters.rs"]
mod step_filters;

const OPEN: &str = "role:button[Mail organizer]";
const SAVE: &str = "role:button[Save record]";
const ROWS: &str = "id:organizer-rows";

fn save(app: &mut Headless) -> Result<(), String> {
    app.press(SAVE)?;
    app.wait_for_gone(SAVE, GONE)
}

#[test]
fn add_complete_and_reopen_a_task_from_the_reader() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Alpha report").unwrap();
    app.press("role:menuitem[Edit follow-up…]").unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Note", "Confirm shipment").unwrap();
    app.press("label:Due date").unwrap();
    app.press("role:button[2027-01-15]").unwrap();
    save(&mut app).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ROWS).unwrap();
    app.wait_for("id:organizer-rows >> text:/Confirm shipment/")
        .unwrap();
    app.press("label:Select Alpha report").unwrap();
    app.press("role:button[Mark complete]").unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Completed]").unwrap();
    app.wait_for("id:organizer-rows >> text:Alpha report")
        .unwrap();
    app.press("id:organizer-page").unwrap();
    app.press("role:button[Reopen]").unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    app.press_key("escape").unwrap();
    drop(app);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("id:organizer-rows >> text:/Confirm shipment/")
        .unwrap();
    app.press("id:organizer-rows >> text:Alpha report").unwrap();
    app.wait_for(SAVE).unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Confirm shipment")
    );
    assert!(app.screen().matches("text:Jan 15").unwrap());
}

#[test]
fn expense_register_checks_the_amount_and_exports_only_selected_rows() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Beta report").unwrap();
    app.press("role:menuitem[Record expense…]").unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Receipt number", "AB-10").unwrap();
    app.type_text("label:Amount", "0.123").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/Enter a nonnegative amount/").unwrap();
    app.clear("label:Amount").unwrap();
    app.type_text("label:Amount", "15.1").unwrap();
    app.type_text("label:Currency (e.g. USD)", "cny").unwrap();
    app.type_text("label:Note", "=1+1").unwrap();
    save(&mut app).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:/CNY 15.10/")
        .unwrap();
    app.press("label:Select Beta report").unwrap();
    let report = dir.path().join("expenses.csv");
    app.on_save_dialog(Some(report.clone())).unwrap();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_for("Exported 1 receipt row.").unwrap();
    let content = std::fs::read_to_string(report).unwrap();
    assert!(content.contains("Beta report") && content.contains("CNY,15.10"));
    assert!(content.contains("'=1+1"));
    assert!(!content.contains("Alpha report"));
}

#[test]
fn review_a_list_and_skip_unverified_methods_without_sending() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let mut db = SqliteStorage::open(&path).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        let mut first = message(1, "Monday issue");
        let mut second = message(2, "Friday issue");
        first.list_id = Some("news.example.org".to_owned());
        second.list_id = first.list_id.clone();
        db.insert_messages(inbox, vec![first, second]).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Subscriptions]").unwrap();
    app.wait_for("id:organizer-rows >> text:news.example.org")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:/2 messages/")
        .unwrap();
    app.press("label:Select news.example.org").unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Unsubscribe…]").unwrap();
    app.wait_until("one subscription, two issues", GONE, |s| {
        !s.dialogs().is_empty()
    })
    .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Check and unsubscribe from 1 selected list?")
    );
    app.answer_dialog(DialogAnswer::Press("Verify and unsubscribe".to_owned()))
        .unwrap();
    app.wait_for("text:/0 requested · 1 skipped/").unwrap();
    app.press("id:organizer-rows >> text:news.example.org")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:Friday issue")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:Monday issue")
        .unwrap();
    assert!(
        SqliteStorage::open(&path)
            .unwrap()
            .outbox(None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn previous_one_click_requests_are_skipped_on_restart_but_can_still_be_reviewed() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        let issue = |uid, subject, list: &str| NewMessage {
            list_id: Some(list.to_owned()),
            ..message(uid, subject)
        };
        let original = db
            .insert_messages(inbox, vec![issue(1, "First issue", "news.example.org")])
            .unwrap()
            .added[0]
            .id;
        db.record_unsubscribe(original, 1_700_000_002).unwrap();
        db.insert_messages(
            inbox,
            vec![
                issue(3, "More news", "news.example.org"),
                issue(4, "Today in science", "science.example.org"),
            ],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Subscriptions]").unwrap();
    app.wait_for("id:organizer-rows >> text:/Unsubscribe requested on/")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:/New mail since request/")
        .unwrap();
    assert!(
        !app.screen()
            .enabled("label:Select news.example.org")
            .unwrap()
    );
    assert!(
        app.screen()
            .enabled("label:Select science.example.org")
            .unwrap()
    );
    app.press("id:organizer-page").unwrap();
    app.wait_for("1 selected on page").unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for("0 selected on page").unwrap();
    app.press("id:organizer-rows >> text:news.example.org")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:First issue")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:/Unsubscribe requested on/")
        .unwrap();
    assert!(app.screen().enabled("label:Select First issue").unwrap());
    app.press("id:organizer-page").unwrap();
    app.wait_for("2 selected on page").unwrap();
    app.wait_for("role:button[Mark as read]").unwrap();
}

#[test]
fn clearing_one_accounts_cache_rechecks_usage_without_touching_another_mailbox() {
    const CLEAR: &str = "role:button[Clear cache…]";
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (work, personal, item) = {
        let mut db = SqliteStorage::open(&path).unwrap();
        let mut add = |address, subject, amount| {
            let owner = account(&mut db, address, false);
            let inbox = mailbox(&mut db, owner, "INBOX", MailboxRole::Inbox);
            let id = db
                .insert_messages(inbox, vec![message(1, subject)])
                .unwrap()
                .added
                .first()
                .unwrap()
                .id;
            db.set_message_part(id, &fluxmail_proto::PartId("1".into()), vec![1; amount])
                .unwrap();
            (owner, id)
        };
        let (work, item) = add("work@example.org", "Quarterly totals", 45);
        let (personal, _) = add("home@example.org", "Travel plans", 160);
        (work, personal, item)
    };
    let mut app = desktop(dir.path());
    app.wait_for("role:button[work@example.org]").unwrap();
    app.press("role:button[work@example.org]").unwrap();
    expect_message(&mut app, "Quarterly totals").unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Storage]").unwrap();
    app.wait_for("text:/work@example.org · 45 B temporary/")
        .unwrap();
    app.answer_dialogs_myself();
    app.press(CLEAR).unwrap();
    app.wait_until("review account cache", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.clone().unwrap();
    assert!(detail.contains("work@example.org") && !detail.contains("home@example.org"));
    let mut db = SqliteStorage::open(&path).unwrap();
    db.set_message_part(item, &fluxmail_proto::PartId("2".into()), vec![2; 15])
        .unwrap();
    let confirm = || DialogAnswer::Press("Clear temporary cache".into());
    app.answer_dialog(confirm()).unwrap();
    app.wait_for("text:/Cache usage changed/").unwrap();
    app.wait_for("text:/work@example.org · 60 B temporary/")
        .unwrap();
    assert_eq!(db.attachment_cache().unwrap().evictable, 220);
    app.press(CLEAR).unwrap();
    app.wait_until("second review", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    app.answer_dialog(confirm()).unwrap();
    app.wait_for("text:/work@example.org · 0 B temporary/")
        .unwrap();
    assert_eq!(db.attachment_cache_for(Some(work)).unwrap().evictable, 0);
    assert_eq!(
        db.attachment_cache_for(Some(personal)).unwrap().evictable,
        160
    );
    app.press("role:button[Account]").unwrap();
    app.wait_for("role:menuitemradio[home@example.org]")
        .unwrap();
    app.wait_for("role:menuitemradio[work@example.org]")
        .unwrap();
    app.press("role:menuitemradio[All accounts]").unwrap();
    app.wait_for("text:/All accounts · 160 B temporary/")
        .unwrap();
    app.press(CLEAR).unwrap();
    app.wait_until("review all accounts", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.clone().unwrap();
    assert!(detail.contains("across all accounts"));
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    assert_eq!(db.attachment_cache().unwrap().evictable, 160);
}

#[test]
fn a_combined_cleanup_review_keeps_only_old_large_subscriptions_with_files() {
    const EDIT: &str = "role:menuitemradio[Custom filters…]";
    const FILTER: &str = "role:button[Filter messages]";
    const APPLY: &str = "role:button[Apply filters]";
    const SIZE: &str = "label:Minimum size (MB)";
    const DAYS: &str = "label:Older than (days)";
    const TARGET: &str = "id:organizer-rows >> text:Old issue";
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let owner = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, owner, "INBOX", MailboxRole::Inbox);
    let mut mail = vec![
        message(1, "Old issue"),
        message(2, "Recent issue"),
        message(3, "No file"),
        message(4, "Private mail"),
        message(5, "Small issue"),
        message(6, "Starred issue"),
    ];
    for m in &mut mail {
        m.list_id = (m.uid != 4).then(|| "daily.example".into());
        m.has_attachments = Some(m.uid != 3);
        m.size = if m.uid == 5 { 100 } else { 10 * 1024 * 1024 };
        m.flags.flagged = m.uid == 6;
        if m.uid == 2 {
            m.date = i64::try_from(MORNING).unwrap() - 3600;
        }
    }
    let saved = db.insert_messages(inbox, mail).unwrap();
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Storage]").unwrap();
    app.wait_for(TARGET).unwrap();
    app.press("label:Select Old issue").unwrap();
    app.press(FILTER).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(APPLY).unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("text:/Enter a limit/").unwrap();
    app.type_text(SIZE, "4096").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("text:/4095 MB/").unwrap();
    app.clear(SIZE).unwrap();
    app.type_text(SIZE, "10").unwrap();
    app.type_text(DAYS, "90").unwrap();
    app.press("role:switch[Only mail with attachments]")
        .unwrap();
    app.press("role:switch[Only subscription mail]").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for_gone(APPLY, GONE).unwrap();
    app.wait_for(TARGET).unwrap();
    app.wait_for("text:/At least 10 MB · Older than 90 days/")
        .unwrap();
    app.wait_for("text:/1 message · .* · Page 1/").unwrap();
    for other in [
        "Recent issue",
        "No file",
        "Private mail",
        "Small issue",
        "Starred issue",
    ] {
        assert!(
            !app.screen()
                .matches(&format!("id:organizer-rows >> text:{other}"))
                .unwrap()
        );
    }
    assert!(!app.screen().matches("1 selected on page").unwrap());
    app.press(FILTER).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(APPLY).unwrap();
    app.clear(SIZE).unwrap();
    app.type_text(SIZE, "15").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(APPLY, GONE).unwrap();
    app.wait_for(TARGET).unwrap();
    app.wait_for("text:/At least 10 MB · Older than 90 days/")
        .unwrap();
    assert_eq!(
        db.summaries(&saved.added.iter().map(|s| s.id).collect::<Vec<_>>())
            .unwrap()
            .len(),
        6
    );
}

#[test]
fn a_phone_can_refine_a_storage_preset_and_go_back_without_changing_it() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Storage]").unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[At least 5 MB]").unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Custom filters…]").unwrap();
    app.wait_for("role:button[Apply filters]").unwrap();
    app.type_text("label:Older than (days)", "30").unwrap();
    app.press("role:button[Apply filters]").unwrap();
    app.wait_for("text:/At least 5 MB · Older than 30 days/")
        .unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Custom filters…]").unwrap();
    app.wait_for("role:button[Apply filters]").unwrap();
    app.back().unwrap();
    app.wait_for_gone("role:button[Apply filters]", GONE)
        .unwrap();
    app.wait_for("text:/At least 5 MB · Older than 30 days/")
        .unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Custom filters…]").unwrap();
    app.wait_for("role:button[Apply filters]").unwrap();
    app.clear("label:Older than (days)").unwrap();
    app.type_text("label:Older than (days)", "1").unwrap();
    app.press("role:button[Apply filters]").unwrap();
    app.wait_for("text:/At least 5 MB · Older than 1 day$/")
        .unwrap();
}

#[test]
fn clearing_cache_preserves_the_mail_and_a_cancelled_move_keeps_selection() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let id = {
        let mut db = SqliteStorage::open(&path).unwrap();
        let who = account(&mut db, "ada@example.org", true);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        mailbox(&mut db, who, "Trash", MailboxRole::Trash);
        let mut kept = message(2, "Keep me");
        kept.flags.flagged = true;
        let id = db
            .insert_messages(inbox, vec![message(1, "Old newsletter"), kept])
            .unwrap()
            .added[0]
            .id;
        db.set_message_part(id, &fluxmail_proto::PartId("1".to_owned()), vec![2; 512])
            .unwrap();
        id
    };
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Storage]").unwrap();
    app.wait_for("id:organizer-rows >> text:Old newsletter")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:organizer-rows >> text:Keep me")
            .unwrap()
    );
    app.on_dialog(|_| DialogAnswer::Press("Clear temporary cache".to_owned()));
    app.press("role:button[Clear cache…]").unwrap();
    app.wait_for("text:/Temporary cache cleared/").unwrap();
    let db = SqliteStorage::open(&path).unwrap();
    assert_eq!(db.attachment_cache().unwrap().evictable, 0);
    assert_eq!(db.summaries(&[id]).unwrap().len(), 1);
    app.press("label:Select Old newsletter").unwrap();
    let trash = "role:button[Move to Trash…]";
    app.answer_dialogs_myself();
    let confirm = |app: &mut Headless, choice: &str| {
        let before = app.screen().dialogs().len();
        app.press(trash).unwrap();
        app.wait_until("review the trash selection", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let review = app.pending_dialog().unwrap();
        assert_eq!(
            review.title.as_deref(),
            Some("Move 1 selected message to Trash?")
        );
        let preview = review.message.as_deref().unwrap();
        assert!(preview.contains("Old newsletter") && !preview.contains("Keep me"));
        app.answer_dialog(DialogAnswer::Press(choice.to_owned()))
            .unwrap();
    };
    confirm(&mut app, "Cancel");
    app.wait_until("review ended with selection intact", GONE, |s| {
        s.enabled(trash) == Ok(true)
    })
    .unwrap();
    app.wait_for("1 selected on page").unwrap();
    assert_eq!(db.summaries(&[id]).unwrap().len(), 1);
    confirm(&mut app, "Move to Trash");
    app.wait_for_gone("id:organizer-rows >> text:Old newsletter", GONE)
        .unwrap();
    app.wait_for("role:button[Undo]").unwrap();
    app.press("role:button[Undo]").unwrap();
    expect_message(&mut app, "Old newsletter").unwrap();
}

#[test]
fn workflow_undo_only_changes_steps_that_were_not_already_set() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_configured(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Pin]")?;
    app.wait_for("role:button[Undo]")?;
    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Quick actions]")?;
    app.press("role:menuitem[Star and pin]")?;
    app.wait_for("text:/Star and pin · 1 changed/")?;
    app.press("role:button[Undo]")?;
    open_reader(&mut app, "Alpha report")?;
    app.wait_for("role:menuitem[Unpin]")?;
    app.press_key("escape")?;
    app.press("role:tab[Starred]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Alpha report", GONE)?;
    Ok(())
}

#[test]
fn a_quick_action_that_fails_on_one_message_counts_it_in_the_singular() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Quick actions]")?;
    app.press("role:menuitem[Read and archive]")?;
    app.wait_for("text:/Steps failed on 1 message\\b/")?;
    Ok(())
}

#[test]
fn a_custom_workflow_survives_restart_and_can_be_edited_and_run() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Beta report")?;
    app.press("role:menuitem[Quick actions]")?;
    app.press("role:menuitem[New quick action…]")?;
    app.wait_for("role:button[Save action]")?;
    // An option is a form's row: its label at the start, not over it.
    let end = "role:button[Final step]";
    let label = app.screen().layout("text:Final step")?.unwrap().bounds;
    let control = app.screen().layout(end)?.unwrap().bounds;
    if label.right() > control.origin.x {
        return Err(format!("{label:?} {control:?}"));
    }
    app.type_text("label:Action name", "Next shift")?;
    app.press("role:button[Save action]")?;
    app.wait_for("Choose at least one step.")?;
    app.press("role:button[Final step]")?;
    app.press("role:menuitemradio[Set aside]")?;
    app.press("role:button[Save action]")?;
    app.wait_for_gone("role:button[Save action]", GONE)?;
    drop(app);
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Beta report")?;
    app.press("role:menuitem[Quick actions]")?;
    app.press("role:menuitem[Edit quick action]")?;
    app.press("role:menuitem[Next shift] >> nth=1")?;
    app.wait_for("role:button[Save action]")?;
    app.clear("label:Action name")?;
    app.type_text("label:Action name", "Read on Monday")?;
    app.press("role:button[Save action]")?;
    open_reader(&mut app, "Beta report")?;
    app.press("role:menuitem[Quick actions]")?;
    app.press("role:menuitem[Read on Monday]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)?;
    app.wait_for("role:button[Undo]")?;
    app.press("role:button[Undo]")?;
    expect_message(&mut app, "Beta report")?;
    Ok(())
}

#[test]
fn a_message_becomes_a_private_local_event_with_a_link_back() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Alpha report").unwrap();
    app.press("role:menuitem[Create event from message…]")
        .unwrap();
    app.wait_for("label:Title").unwrap();
    app.press("role:button[Save event]").unwrap();
    app.wait_for_gone("role:button[Save event]", GONE).unwrap();
    app.press("role:tab[Agenda]").unwrap();
    app.wait_for("role:button[/, Alpha report, Personal, /]")
        .unwrap();
    app.press("role:button[/, Alpha report, Personal, /]")
        .unwrap();
    app.press("role:button[Open message]").unwrap();
    app.wait_for("text:Body of Alpha report.").unwrap();
    app.wait_for("role:tab[Alpha report]").unwrap();
    drop(app);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let events = db.calendar_events(i64::MIN, i64::MAX).unwrap();
    let event = events.first().unwrap();
    assert_eq!(event.summary, "Alpha report");
    assert!(event.description.is_none() && event.attendees.is_empty());
    db.delete_messages(&[event.message.unwrap()]).unwrap();
    let detached = db.calendar_event(event.id).unwrap().unwrap();
    assert_eq!(detached.message, None);
    assert_eq!(detached.summary, "Alpha report");
}

#[test]
fn missed_reply_reminder_opens_the_sent_message_and_does_not_repeat_after_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let id = {
        let mut db = SqliteStorage::open(&path).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        let sent = mailbox(&mut db, who, "Sent", MailboxRole::Sent);
        let id = db
            .insert_messages(sent, vec![message(1, "Proposal")])
            .unwrap()
            .added
            .first()
            .unwrap()
            .id;
        db.put_reply_reminder(&fluxmail_proto::ReplyReminder {
            message: id,
            account: who,
            due: 1000,
            fired: false,
        })
        .unwrap();
        id
    };
    let body = "Your sent message is still waiting for a reply.";
    let mut app = desktop(dir.path());
    app.wait_for(body).unwrap();
    app.press("role:button[Open message]").unwrap();
    app.wait_for("text:Body of Proposal.").unwrap();
    drop(app);
    let reminders = SqliteStorage::open(&path)
        .unwrap()
        .reply_reminders()
        .unwrap();
    assert_eq!(reminders.len(), 1);
    let reminder = reminders.first().unwrap();
    assert_eq!(reminder.message, id);
    assert!(reminder.fired);
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    assert!(!app.shows(body));
}

#[test]
fn missed_task_reminder_opens_the_message_and_does_not_repeat_after_restart() {
    use fluxmail_proto::{MailTask, MessageRecord, TaskStatus};
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let id = {
        let mut db = SqliteStorage::open(&path).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        let id = db
            .insert_messages(inbox, vec![message(1, "Timesheet")])
            .unwrap()
            .added[0]
            .id;
        let record = MessageRecord {
            task: Some(MailTask {
                status: TaskStatus::Waiting,
                due: None,
                remind_at: Some(1000),
                note: "Private note".to_owned(),
                ..Default::default()
            }),
            expense: None,
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        assert_eq!(db.next_task_reminder().unwrap(), Some((id, 1000)));
        id
    };
    let mut app = desktop(dir.path());
    app.wait_for("You have an email to follow up on.").unwrap();
    assert!(!app.shows("Private note"));
    app.press("role:button[Open message]").unwrap();
    app.wait_for("text:Body of Timesheet.").unwrap();
    drop(app);
    {
        let db = SqliteStorage::open(&path).unwrap();
        assert_eq!(db.next_task_reminder().unwrap(), None);
        assert_eq!(
            db.message_record(id).unwrap().unwrap().task.unwrap().note,
            "Private note"
        );
    }
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    assert!(!app.shows("You have an email to follow up on."));
}

#[test]
fn removing_an_account_names_only_its_private_records_and_cancel_preserves_them() {
    use fluxmail_proto::{Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus};
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let record = MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            due: None,
            remind_at: None,
            note: "Private supplier".to_owned(),
            ..Default::default()
        }),
        expense: Some(Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(2500),
            currency: "USD".to_owned(),
            number: "X123".to_owned(),
            note: String::new(),
            ..Expense::default()
        }),
        ..Default::default()
    };
    let mut ids = Vec::new();
    {
        let mut db = SqliteStorage::open(&path).unwrap();
        for address in ["ada@example.org", "bob@example.org"] {
            let who = account(&mut db, address, false);
            let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
            let id = db
                .insert_messages(inbox, vec![message(1, "Expense")])
                .unwrap()
                .added[0]
                .id;
            db.set_message_record(id, &record).unwrap();
            ids.push(id);
        }
    }
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.press("role:button[Accounts]").unwrap();
    let remove = "role:button[Remove ada@example.org]";
    app.wait_for(remove).unwrap();
    app.answer_dialogs_myself();
    app.press(remove).unwrap();
    app.wait_until("removal preview", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let notice = app.pending_dialog().unwrap().message.clone().unwrap();
    assert!(notice.contains("Local follow-up records (1) and receipt records (1)"));
    assert!(!notice.contains("Private supplier"));
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_for(remove).unwrap();
    drop(app);
    let db = SqliteStorage::open(&path).unwrap();
    for id in ids {
        assert_eq!(db.message_record(id).unwrap(), Some(record.clone()));
    }
}

fn seed_receipt(dir: &Path) {
    use fluxmail_proto::{Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus};
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let mut previous = message(1, "Train receipt");
    previous.date = 1_700_000_000;
    let mut current = message(2, "Hotel receipt");
    current.date = 1_800_000_000;
    let ids = db
        .insert_messages(inbox, vec![previous, current])
        .unwrap()
        .added;
    for id in ids {
        db.set_message_record(
            id.id,
            &MessageRecord {
                task: Some(MailTask {
                    status: TaskStatus::Waiting,
                    due: Some(1_900_000_000),
                    remind_at: Some(1_899_990_000),
                    note: "=Check the booking".to_owned(),
                    ..Default::default()
                }),
                expense: Some(Expense {
                    status: ExpenseStatus::Pending,
                    hundredths: Some(2250),
                    currency: "USD".to_owned(),
                    number: "TX-12".to_owned(),
                    note: "Trip".to_owned(),
                    ..Expense::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    }
}

#[test]
fn month_and_totals_are_scoped_to_the_selection_and_repeated_numbers_prompt_before_export() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> label:Select Hotel receipt")
        .unwrap();
    app.press("id:organizer-rows >> label:Select Hotel receipt")
        .unwrap();
    app.press("id:organizer-rows >> label:Select Train receipt")
        .unwrap();
    app.wait_for("text:/Repeated numbers: 1 included in totals/")
        .unwrap();
    app.wait_for("text:/USD 45.00/").unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_until("review similar references", GONE, |s| {
        s.dialogs().len() == 1
    })
    .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Export rows with repeated receipt numbers?")
    );
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.press("label:Filter by message month").unwrap();
    app.press("text:January 2027").unwrap();
    app.wait_for_gone("id:organizer-rows >> label:Select Train receipt", GONE)
        .unwrap();
    app.wait_for("id:organizer-rows >> label:Select Hotel receipt")
        .unwrap();
    app.press("id:organizer-rows >> label:Select Hotel receipt")
        .unwrap();
    app.press("label:Update selected receipt status").unwrap();
    app.press("role:menuitem[Submitted]").unwrap();
    app.wait_until("review update", GONE, |s| s.dialogs().len() == 2)
        .unwrap();
    let dialog = app.pending_dialog().unwrap();
    assert_eq!(
        dialog.title.as_deref(),
        Some("Mark 1 receipt as “Submitted”?")
    );
    assert!(dialog.message.as_deref().unwrap().contains("USD 22.50"));
    app.answer_dialog(DialogAnswer::Press("Update status".to_owned()))
        .unwrap();
    app.wait_for("Receipt records updated: 1.").unwrap();
    app.wait_for("id:organizer-rows >> text:/Submitted/")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:/TX-12/").unwrap();
}

#[test]
fn phone_receipt_copy_asks_before_sharing_and_fits_the_screen() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    let select = "id:organizer-rows >> label:Select Hotel receipt";
    let copy = "role:button[Copy CSV…]";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    let amount = "text:USD 22.50";
    let warning = "text:/Same number outside selection/";
    app.wait_for(amount).unwrap();
    let bounds = |target| app.screen().layout(target).unwrap().unwrap().bounds;
    assert!(bounds(amount).bottom() <= bounds(warning).top());
    for target in [
        select,
        copy,
        amount,
        warning,
        "label:Update selected receipt status",
        "role:button[Receipts]",
    ] {
        let layout = app.screen().layout(target).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {target}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.answer_dialogs_myself();
    app.press(copy).unwrap();
    app.wait_until("clipboard warning", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Copy 1 receipt to the clipboard?")
    );
    assert!(
        app.pending_dialog()
            .unwrap()
            .message
            .as_deref()
            .unwrap()
            .contains("Same number outside selection")
    );
    assert!(
        app.pending_dialog()
            .unwrap()
            .message
            .as_deref()
            .unwrap()
            .contains("Other apps may read")
    );
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    assert_eq!(app.screen().clipboard(), None);
    app.press(copy).unwrap();
    app.wait_until("copy these rows", GONE, |s| s.dialogs().len() == 2)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy CSV".to_owned()))
        .unwrap();
    app.wait_for("Receipt rows copied: 1.").unwrap();
    let csv = app.screen().clipboard().unwrap();
    assert!(csv.contains("Hotel receipt") && csv.contains("TX-12"));
    assert!(!csv.contains("Train receipt"));
    assert!(!csv.contains("Check the booking"));
}

fn seed_project(data: &Path) {
    seed_receipt(data);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let mut hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let task = hotel.record.task.as_mut().unwrap();
    task.project = "Travel %_2026".to_owned();
    task.person = "@Tanya".to_owned();
    db.set_message_record(hotel.message.id, &hotel.record)
        .unwrap();
}

const TEAM_FILTER: &str = "role:button[Project and person]";
const EDIT_TEAM: &str = "role:button[Edit project and person]";
const APPLY_FILTER: &str = "role:button[Apply filters]";
const HOTEL: &str = "id:organizer-rows >> text:Hotel receipt";
const TRAIN: &str = "id:organizer-rows >> text:Train receipt";
const HANDOFF: &str = "role:button[Handoff]";
const COPY_LIST: &str = "role:button[Copy checklist]";
const OPEN_DRAFT: &str = "role:button[Open draft]";
const HOTEL_PICK: &str = "id:organizer-rows >> label:Select Hotel receipt";
const INTAKE: &str = "role:menuitem[Create project follow-ups…]";
const INTAKE_REVIEW: &str = "role:button[Review messages]";
const REPLACE: &str = "role:switch[Replace existing project and person labels]";
const WAIT: &str = "role:switch[Mark new tasks without a status as waiting]";

const VIEWS: &str = "role:button[Saved follow-up views]";
const VIEW_SAVE_CURRENT: &str = "role:button[Save current filters]";
const VIEW_SAVE: &str = "role:button[Save view]";
const VIEW_NAME: &str = "label:View name";
const VIEW_DAILY: &str = "label:Open view Daily";
const ORGANIZER_TERM: &str = "label:Search this list";

fn save_daily_view(app: &mut Headless) {
    app.press(VIEWS).unwrap();
    app.wait_for(VIEW_SAVE_CURRENT).unwrap();
    app.press(VIEW_SAVE_CURRENT).unwrap();
    app.wait_for(VIEW_NAME).unwrap();
    app.type_text(VIEW_NAME, "Daily").unwrap();
    app.submit(VIEW_NAME).unwrap();
    app.wait_for(VIEW_DAILY).unwrap();
}

#[test]
fn replacing_a_follow_up_view_keeps_literal_project_text_separate_from_a_contact() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.wait_for(APPLY_FILTER).unwrap();
    app.type_text("label:Project", "Orbit · Owner or contact · Robin")
        .unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for_gone(APPLY_FILTER, GONE).unwrap();
    save_daily_view(&mut app);
    app.press(VIEW_DAILY).unwrap();
    app.wait_for_gone(VIEW_DAILY, GONE).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.wait_for(APPLY_FILTER).unwrap();
    app.clear("label:Project").unwrap();
    app.type_text("label:Project", "Orbit").unwrap();
    app.type_text("label:Owner or contact", "Robin").unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for_gone(APPLY_FILTER, GONE).unwrap();
    app.press(VIEWS).unwrap();
    app.wait_for(VIEW_SAVE_CURRENT).unwrap();
    app.press(VIEW_SAVE_CURRENT).unwrap();
    app.wait_for(VIEW_NAME).unwrap();
    app.type_text(VIEW_NAME, "Daily").unwrap();
    app.on_dialog(|prompt| {
        let (before, after) = prompt
            .message
            .as_deref()
            .unwrap()
            .strip_prefix("Saved · ")
            .unwrap()
            .split_once("\nNew · ")
            .unwrap();
        assert_ne!(before.trim_end(), after);
        assert!(before.contains("\nProject · Orbit · Owner or contact · Robin"));
        assert!(after.contains("\nProject · Orbit\nOwner or contact · Robin"));
        DialogAnswer::Press("Cancel".into())
    });
    app.submit(VIEW_NAME).unwrap();
    app.wait_until("keep the original view", GONE, |s| {
        s.enabled(VIEW_NAME) == Ok(true)
    })
    .unwrap();
    assert_eq!(app.screen().input_text(VIEW_NAME).unwrap(), Some("Daily"));
}

#[test]
fn saved_follow_up_views_distinguish_the_exact_name_and_restore_unescaped_search_terms() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    let name = "Da\u{200B}ily";
    let term = "rece\u{200B}ipt";
    let open = "label:Open view Da[U+200B]ily";
    let save = |app: &mut Headless| {
        app.press(VIEWS).unwrap();
        app.wait_for(VIEW_SAVE_CURRENT).unwrap();
        app.press(VIEW_SAVE_CURRENT).unwrap();
        app.wait_for(VIEW_NAME).unwrap();
        app.type_text(VIEW_NAME, name).unwrap();
        app.submit(VIEW_NAME).unwrap();
    };
    app.type_text(ORGANIZER_TERM, term).unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    save(&mut app);
    app.wait_for(open).unwrap();
    app.wait_for(r"id:task-views >> text:/Search · rece\[U\+200B\]ipt/")
        .unwrap();
    app.press(open).unwrap();
    app.wait_for_gone(open, GONE).unwrap();
    assert_eq!(app.screen().input_text(ORGANIZER_TERM).unwrap(), Some(term));
    app.clear(ORGANIZER_TERM).unwrap();
    app.type_text(ORGANIZER_TERM, "receipt").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.on_dialog(|prompt| {
        assert!(prompt.title.as_deref().unwrap().contains("Da[U+200B]ily"));
        let message = prompt.message.as_deref().unwrap();
        assert!(message.contains("rece[U+200B]ipt") && message.contains("Search · receipt"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    save(&mut app);
    app.wait_until("leave comparison", GONE, |s| {
        s.enabled(VIEW_NAME) == Ok(true)
    })
    .unwrap();
    assert_eq!(app.screen().input_text(VIEW_NAME).unwrap(), Some(name));
}

#[test]
fn desktop_follow_up_views_keep_sync_notices_until_the_organizer_closes() {
    let dir = tempdir().unwrap();
    seed_configured(dir.path());
    let mut app = desktop(dir.path());
    app.set_viewport(Size::new(px(1200.0), px(640.0))).unwrap();
    let notice = "Couldn’t sync mail";
    app.wait_for(notice).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(VIEWS).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.press(VIEWS).unwrap();
    app.wait_for(VIEW_SAVE_CURRENT).unwrap();
    app.press(VIEW_SAVE_CURRENT).unwrap();
    app.wait_for(VIEW_NAME).unwrap();
    app.type_text(VIEW_NAME, "Daily").unwrap();
    assert!(!app.screen().shows(notice));
    app.press(VIEW_SAVE).unwrap();
    app.wait_for(VIEW_DAILY).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(VIEW_DAILY, GONE).unwrap();
    assert!(!app.screen().shows(notice));
    app.press_key("escape").unwrap();
    app.wait_for_gone(VIEWS, GONE).unwrap();
    app.wait_for(notice).unwrap();
    app.wait_for("role:button[Reauthorize]").unwrap();
}

#[test]
fn many_saved_follow_up_views_scroll_and_leave_saving_in_reach() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(VIEWS).unwrap();
    app.press(VIEWS).unwrap();
    // `clipped` also counts the mail list behind the dialog. The dialog is
    // centered in the 800 pt window and at most 520 pt tall.
    let bottom = |app: &Headless, control: &str| {
        let layout = app.screen().layout(control).unwrap().unwrap();
        layout.bounds.bottom()
    };
    for number in 1..=12 {
        app.wait_for(VIEW_SAVE_CURRENT).unwrap();
        assert!(
            bottom(&app, VIEW_SAVE_CURRENT) <= px(660.0),
            "{number} rows push the footer out of the dialog"
        );
        app.press(VIEW_SAVE_CURRENT).unwrap();
        app.wait_for(VIEW_NAME).unwrap();
        app.type_text(VIEW_NAME, &format!("View {number}")).unwrap();
        app.submit(VIEW_NAME).unwrap();
        app.wait_for_gone(VIEW_NAME, GONE).unwrap();
    }
    app.wait_for("id:task-views").unwrap();
    app.scroll("id:task-views", px(5000.0)).unwrap();
    let last = "label:Open view View 12";
    app.wait_for(last).unwrap();
    assert!(bottom(&app, last) <= bottom(&app, "id:task-views"));
}

#[test]
fn saved_follow_up_views_recompute_relative_dates_and_use_only_applied_text_after_restart() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        for mut row in waiting_tasks(&db) {
            let task = row.record.task.as_mut().unwrap();
            task.remind_at = None;
            task.due = Some(if row.message.subject == "Hotel receipt" {
                1_800_057_599
            } else {
                1_800_100_800
            });
            db.set_message_record(row.message.id, &row.record).unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    deadline_filter(&mut app, "Due later today", "Hotel receipt").unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    app.type_text(ORGANIZER_TERM, "receipt").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.type_text(ORGANIZER_TERM, " unsubmitted").unwrap();
    save_daily_view(&mut app);
    app.wait_for("id:task-views >> text:Due later today · Search · receipt")
        .unwrap();
    drop(app);
    let mut app = desktop_at(dir.path(), MORNING + 86_400);
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.press(VIEWS).unwrap();
    app.wait_for(VIEW_DAILY).unwrap();
    app.press(VIEW_DAILY).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    app.wait_for(TRAIN).unwrap();
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("receipt")
    );
    assert!(!app.screen().matches("text:1 selected on page").unwrap());
}

#[test]
fn saved_follow_up_views_keep_project_and_person_with_the_chosen_same_named_account() {
    let dir = tempdir().unwrap();
    seed_another_team(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.press("role:button[Choose an account]").unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.type_text("label:Project", "Travel %_2026").unwrap();
    app.type_text("label:Owner or contact", "@Tanya").unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    app.type_text(ORGANIZER_TERM, "Hotel").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(HOTEL).unwrap();
    save_daily_view(&mut app);
    app.press_key("escape").unwrap();
    app.wait_for_gone(VIEW_DAILY, GONE).unwrap();
    app.press("role:button[Account]").unwrap();
    app.press("role:menuitemradio[All accounts]").unwrap();
    app.wait_for(TRAIN).unwrap();
    assert_eq!(app.screen().input_text(ORGANIZER_TERM).unwrap(), Some(""));
    app.press(VIEWS).unwrap();
    let choose = "role:button[Choose an account]";
    app.wait_for(choose).unwrap();
    assert!(!app.screen().matches(VIEW_DAILY).unwrap());
    assert!(!app.screen().matches(VIEW_SAVE_CURRENT).unwrap());
    app.press(choose).unwrap();
    app.press("role:menuitemradio[ben@example.org]").unwrap();
    app.wait_for("No saved views for this account.").unwrap();
    assert!(!app.screen().matches(VIEW_DAILY).unwrap());
    app.press(choose).unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.wait_for(VIEW_DAILY).unwrap();
    app.press(VIEW_DAILY).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("Hotel")
    );
    app.press(TEAM_FILTER).unwrap();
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
fn phone_saved_views_review_same_name_replacement_rename_and_confirm_deletion() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    for control in [TEAM_FILTER, VIEWS, ORGANIZER_TERM] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
    }
    save_daily_view(&mut app);
    app.press(VIEW_DAILY).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.type_text(ORGANIZER_TERM, "Train").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    app.answer_dialogs_myself();
    app.press(VIEWS).unwrap();
    app.press(VIEW_SAVE_CURRENT).unwrap();
    app.type_text(VIEW_NAME, "Daily").unwrap();
    app.press(VIEW_SAVE).unwrap();
    app.wait_until("replace?", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.clone().unwrap();
    assert_eq!(
        detail,
        "Saved · Open and waiting\n\nNew · Open and waiting\nSearch · Train"
    );
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_for(VIEW_SAVE).unwrap();
    app.press(VIEW_SAVE).unwrap();
    app.wait_until("confirm replacement", GONE, |s| s.dialogs().len() == 2)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Replace view".to_owned()))
        .unwrap();
    app.wait_for(VIEW_DAILY).unwrap();
    assert_eq!(app.screen().count(VIEW_DAILY).unwrap(), 1);
    for control in [
        VIEW_DAILY,
        "label:Rename view Daily",
        "label:Delete view Daily",
    ] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.press("label:Rename view Daily").unwrap();
    app.wait_for(VIEW_NAME).unwrap();
    app.clear(VIEW_NAME).unwrap();
    app.type_text(VIEW_NAME, "Travel").unwrap();
    app.press("role:button[Rename view]").unwrap();
    app.wait_for("label:Open view Travel").unwrap();
    app.wait_for_gone(VIEW_DAILY, GONE).unwrap();
    app.wait_for("id:task-views >> text:/Search · Train/")
        .unwrap();
    app.press("label:Delete view Travel").unwrap();
    app.wait_until("confirm deletion", GONE, |s| s.dialogs().len() == 3)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Delete view".to_owned()))
        .unwrap();
    app.wait_for("No saved views for this account.").unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(waiting_tasks(&db).len(), 2);
}

fn open_intake(app: &mut Headless) {
    app.wait_for("role:button[Select messages]").unwrap();
    app.press("role:button[Select messages]").unwrap();
    app.press("role:button[Select all]").unwrap();
    app.wait_for("label:Actions for selected messages").unwrap();
    app.press("label:Actions for selected messages").unwrap();
    app.wait_for(INTAKE).unwrap();
    app.press(INTAKE).unwrap();
}

#[test]
fn create_project_follow_ups_from_the_inbox_and_undo_only_unchanged_rows() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut entries = waiting_tasks(&db);
    let hotel = entries
        .iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let new_id = db
        .insert_messages(hotel.message.mailbox, vec![message(3, "Project plan")])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    let mut app = desktop(dir.path());
    expect_message(&mut app, "Project plan").unwrap();
    open_intake(&mut app);
    app.wait_for("text:/New local follow-ups · 1.*Existing · 2/")
        .unwrap();
    assert!(!app.screen().enabled(APPLY_DATES).unwrap());
    app.type_text("label:Project", "Launch").unwrap();
    app.type_text("label:Owner or contact", "Elle").unwrap();
    app.press(WAIT).unwrap();
    app.press(INTAKE_REVIEW).unwrap();
    app.wait_for("id:intake-preview >> text:Project plan")
        .unwrap();
    app.wait_for("id:intake-preview >> text:No change").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(INTAKE_REVIEW).unwrap();
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Launch")
    );
    assert_eq!(
        db.message_record(new_id).unwrap().unwrap(),
        fluxmail_proto::MessageRecord::default()
    );
    app.press(APPLY_DATES).unwrap();
    let undo = "role:button[Undo changes (2)]";
    app.wait_for(undo).unwrap();
    assert_eq!(
        db.message_record(hotel.message.id).unwrap(),
        Some(hotel.record.clone())
    );
    let added = db.message_record(new_id).unwrap().unwrap().task.unwrap();
    assert_eq!(added.status, fluxmail_proto::TaskStatus::Waiting);
    assert_eq!(added.project, "Launch");
    assert_eq!(added.person, "Elle");
    let train = entries
        .iter_mut()
        .find(|row| row.message.subject == "Train receipt")
        .unwrap();
    let before = train.record.clone();
    let task = train.record.task.as_mut().unwrap();
    task.project = "Launch".to_owned();
    task.person = "Elle".to_owned();
    assert_eq!(
        db.message_record(train.message.id).unwrap(),
        Some(train.record.clone())
    );
    train.record.expense.as_mut().unwrap().note = "Changed elsewhere".to_owned();
    db.set_message_record(train.message.id, &train.record)
        .unwrap();
    app.press(undo).unwrap();
    app.wait_for("text:/Follow-ups restored · 1.*Skipped · 1/")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:button[Close]", GONE).unwrap();
    app.wait_for("text:3 selected").unwrap();
    assert_eq!(
        db.message_record(new_id).unwrap().unwrap(),
        fluxmail_proto::MessageRecord::default()
    );
    assert_eq!(
        db.message_record(train.message.id).unwrap(),
        Some(train.record.clone())
    );
    assert_eq!(
        train.record.task.as_ref().unwrap().remind_at,
        before.task.unwrap().remind_at
    );
}

#[test]
fn explicit_intake_replacement_keeps_completed_status_and_skips_a_moved_message() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let entries = waiting_tasks(&db);
    let hotel = entries
        .iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let train = entries
        .iter()
        .find(|row| row.message.subject == "Train receipt")
        .unwrap();
    let archive = mailbox(
        &mut db,
        hotel.message.account,
        "Archive",
        MailboxRole::Archive,
    );
    let mut completed = hotel.record.clone();
    let task = completed.task.as_mut().unwrap();
    task.status = fluxmail_proto::TaskStatus::Done;
    task.remind_at = None;
    completed
        .other_tasks
        .push(hotel.record.task.clone().unwrap());
    db.set_message_record(hotel.message.id, &completed).unwrap();
    let mut app = desktop(dir.path());
    expect_message(&mut app, "Train receipt").unwrap();
    open_intake(&mut app);
    app.wait_for(REPLACE).unwrap();
    app.type_text("label:Project", "Approved").unwrap();
    app.press(REPLACE).unwrap();
    db.move_messages(&[train.message.id], archive, false)
        .unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for("text:/Updated 1 follow-up.*Skipped · 1/")
        .unwrap();
    assert_eq!(
        db.message_record(train.message.id).unwrap(),
        Some(train.record.clone())
    );
    let mut expected = completed.clone();
    expected.task.as_mut().unwrap().project = "Approved".to_owned();
    assert_eq!(db.message_record(hotel.message.id).unwrap(), Some(expected));
    app.press("role:button[Undo changes (1)]").unwrap();
    app.wait_for("text:/Follow-ups restored · 1/").unwrap();
    assert_eq!(
        db.message_record(hotel.message.id).unwrap(),
        Some(completed)
    );
}

#[test]
fn mixed_account_intake_never_opens_the_project_or_person_choices() {
    let dir = tempdir().unwrap();
    seed_another_team(dir.path());
    let mut app = desktop(dir.path());
    expect_message(&mut app, "Other follow-up").unwrap();
    expect_message(&mut app, "Hotel receipt").unwrap();
    open_intake(&mut app);
    app.wait_for("text:/Choose mail from just one account/")
        .unwrap();
    for absent in [
        "label:Project",
        "role:button[Choose an existing person]",
        APPLY_DATES,
    ] {
        assert!(!app.screen().matches(absent).unwrap());
    }
}

#[test]
fn phone_intake_can_review_two_plain_messages_and_cancel_without_creating_tasks() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("text:Alpha report").unwrap();
    open_intake(&mut app);
    app.wait_for(INTAKE_REVIEW).unwrap();
    app.type_text("label:Project", "Field work").unwrap();
    for control in [
        INTAKE_REVIEW,
        APPLY_DATES,
        "role:button[Choose an existing project]",
    ] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.press(INTAKE_REVIEW).unwrap();
    app.wait_for("id:intake-preview >> text:Alpha report")
        .unwrap();
    app.wait_for("id:intake-preview >> text:Beta report")
        .unwrap();
    app.press("role:button[Back to editing]").unwrap();
    app.press("role:button[Close]").unwrap();
    app.wait_for_gone(APPLY_DATES, GONE).unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let page = db
        .organizer(&fluxmail_proto::OrganizerQuery {
            view: fluxmail_proto::OrganizerView::Tasks(fluxmail_proto::TaskFilter::Active),
            account: None,
            text: String::new(),
            dated: None,
            after: None,
            limit: 5,
        })
        .unwrap();
    assert!(page.items.is_empty());
}

#[test]
fn phone_handoff_is_copyable_without_a_sender_and_omits_private_notes_by_default() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.wait_for(HANDOFF).unwrap();
    app.answer_dialogs_myself();
    for include in [false, true] {
        app.press(HANDOFF).unwrap();
        app.wait_for("text:/This account has no sending identity/")
            .unwrap();
        assert!(!app.screen().enabled(OPEN_DRAFT).unwrap());
        for control in [
            COPY_LIST,
            OPEN_DRAFT,
            "role:switch[Include private follow-up notes]",
        ] {
            let layout = app.screen().layout(control).unwrap().unwrap();
            assert!(!layout.hidden && !layout.clipped, "clipped {control}");
            assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
        }
        if include {
            app.press("role:switch[Include private follow-up notes]")
                .unwrap();
        }
        app.press(COPY_LIST).unwrap();
        app.wait_until("checklist privacy", GONE, |s| {
            s.dialogs().len() == if include { 2 } else { 1 }
        })
        .unwrap();
        let question = app.pending_dialog().unwrap().message.as_deref().unwrap();
        assert!(question.contains("Other apps may read"));
        assert_eq!(question.contains("includes private notes"), include);
        app.answer_dialog(DialogAnswer::Press("Copy checklist".to_owned()))
            .unwrap();
        app.wait_for("Checklist copied.").unwrap();
        let text = app.screen().clipboard().unwrap();
        for expected in [
            "Hotel receipt",
            "Travel %_2026",
            "Waiting on @Tanya",
            "Due ",
            "Waiting · 1",
        ] {
            assert!(text.contains(expected), "missing {expected} from {text}");
        }
        for private in [
            "Train receipt",
            "TX-12",
            "Trip",
            "observatory@example.org",
            "ada@example.org",
        ] {
            assert!(!text.contains(private), "unexpected {private} in {text}");
        }
        assert_eq!(text.contains("=Check the booking"), include);
    }
}

#[test]
fn handoff_copy_rechecks_the_selected_versions_after_clipboard_confirmation() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.press("id:organizer-page").unwrap();
    app.press(HANDOFF).unwrap();
    app.wait_for(COPY_LIST).unwrap();
    app.answer_dialogs_myself();
    app.press(COPY_LIST).unwrap();
    app.wait_until("copy confirmation", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut row = waiting_tasks(&db).pop().unwrap();
    row.record.task.as_mut().unwrap().person = "New owner".to_owned();
    db.set_message_record(row.message.id, &row.record).unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy checklist".to_owned()))
        .unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    assert_eq!(app.screen().clipboard(), None);
    assert!(db.outbox(None).unwrap().is_empty());
}

fn seed_handoff_alias(data: &Path) -> fluxmail_proto::IdentityId {
    seed_project(data);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let mut hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let owner = hotel.message.account;
    let task = hotel.record.task.as_mut().unwrap();
    task.person = "sam@example.org".to_owned();
    let mut previous = task.clone();
    previous.project = "Old team".to_owned();
    hotel.record.other_tasks.push(previous);
    db.set_message_record(hotel.message.id, &hotel.record)
        .unwrap();
    db.set_account_settings(owner, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    account(&mut db, "other@example.org", true);
    db.insert_identity(
        owner,
        &fluxmail_proto::IdentityFields {
            name: "Support".to_owned(),
            address: EmailAddress::parse("support@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: false,
            signature_position: Default::default(),
        },
    )
    .unwrap()
    .id
}

fn review_from_support(app: &mut Headless) {
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.press(HANDOFF).unwrap();
    let from = "role:button[From ada@example.org]";
    app.wait_for(from).unwrap();
    app.press(from).unwrap();
    assert!(
        !app.screen()
            .matches("role:menuitemradio[other@example.org]")
            .unwrap()
    );
    app.press("role:menuitemradio[support@example.org]")
        .unwrap();
    app.wait_for("role:button[From support@example.org]")
        .unwrap();
}

const PROGRESS: &str = "role:button[Project week in review]";
const REVIEW_WEEK: &str = "role:button[Review progress]";
const PROJECT_ACCOUNT: &str = "role:button[Choose an account]";
const REVIEW_CSV: &str = "id:weekly-review >> role:button[Export CSV…]";
const REVIEW_COPY: &str = "id:weekly-review >> role:button[Copy report]";
const REVIEW_BACK: &str = "role:button[Change filters]";

fn seed_busy_week(data: &Path) -> fluxmail_proto::MessageId {
    seed_another_team(data);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let inbox = hotel.message.mailbox;
    let copies = (3..=52)
        .map(|id| {
            let mut row = message(id, &format!("Meeting {id}"));
            row.date = 1_800_000_000;
            row.cc.push(Correspondent {
                address: "reviewer@example.org".to_owned(),
                name: None,
            });
            row
        })
        .collect();
    for row in db.insert_messages(inbox, copies).unwrap().added {
        db.set_message_record(row.id, &hotel.record).unwrap();
    }
    let id = db
        .insert_messages(inbox, vec![message(53, "=Archived")])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    let mut done = hotel.record;
    let task = done.task.as_mut().unwrap();
    task.status = fluxmail_proto::TaskStatus::Done;
    task.due = Some(1_800_000_000);
    task.remind_at = None;
    db.set_message_record(id, &done).unwrap();
    id
}

fn choose_week(app: &mut Headless) {
    app.wait_for(PROGRESS).unwrap();
    app.press(PROGRESS).unwrap();
    app.wait_for(REVIEW_WEEK).unwrap();
    assert!(!app.screen().enabled(REVIEW_WEEK).unwrap());
    app.press(PROJECT_ACCOUNT).unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.type_text("label:Project", "Travel %_2026").unwrap();
    app.press(REVIEW_WEEK).unwrap();
    app.wait_for(REVIEW_COPY).unwrap();
}

#[test]
fn project_week_counts_local_status_changes_even_when_mail_and_due_dates_are_outside_the_week() {
    let dir = tempdir().unwrap();
    let id = seed_busy_week(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let mut record = db.message_record(id).unwrap().unwrap();
        let task = record.task.as_mut().unwrap();
        task.due = Some(1_900_000_000);
        task.status = fluxmail_proto::TaskStatus::Open;
        task.activity = vec![
            fluxmail_proto::TaskActivity {
                at: 1_800_000_000,
                done: true,
            },
            fluxmail_proto::TaskActivity {
                at: 1_800_003_600,
                done: false,
            },
        ];
        db.set_message_record(id, &record).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    choose_week(&mut app);
    app.wait_for("id:weekly-review >> text:/Completed in range · 1.*Reopened in range · 1/")
        .unwrap();
    let file = dir.path().join("changes.csv");
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(REVIEW_CSV).unwrap();
    app.wait_for("Project follow-ups exported · 52").unwrap();
    let mut csv = csv::Reader::from_path(file).unwrap();
    let row = csv.records().last().unwrap().unwrap();
    assert_eq!(row.get(6), Some("Recorded status change"));
    assert_eq!(row.get(8), Some("2027-01-15 08:00 +00:00"));
    assert_eq!(row.get(9), Some("2027-01-15 09:00 +00:00"));
}

#[test]
fn weekly_project_csv_covers_every_matching_page_and_separates_dates_from_status() {
    let dir = tempdir().unwrap();
    seed_busy_week(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ROWS).unwrap();
    // Reviewing a whole project is independent of a list's applied search,
    // status and current page. The report declares its own smaller scope.
    app.type_text(ORGANIZER_TERM, "Not in the output").unwrap();
    app.submit(ORGANIZER_TERM).unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    choose_week(&mut app);
    app.wait_for("id:weekly-review >> text:/Local follow-ups · 52.*Mail dated in range · 51.*Due in range · 1/").unwrap();
    app.wait_for("id:weekly-review >> text:/Missing completion dates are unknown/")
        .unwrap();
    let path = dir.path().join("weekly.csv");
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press(REVIEW_CSV).unwrap();
    app.wait_for("Project follow-ups exported · 52").unwrap();
    assert_eq!(
        app.screen().input_text(ORGANIZER_TERM).unwrap(),
        Some("Not in the output")
    );
    let text = std::fs::read_to_string(path).unwrap();
    for excluded in [
        "Train receipt",
        "Other follow-up",
        "reviewer@example.org",
        "observatory@example.org",
        "TX-12",
        "Not in the output",
        "=Check the booking",
        "ada@example.org",
    ] {
        assert!(!text.contains(excluded), "unexpected {excluded}");
    }
    let mut csv = csv::Reader::from_reader(text.as_bytes());
    let headers = csv.headers().unwrap();
    assert_eq!(headers.get(7), Some("Current status"));
    assert_eq!(headers.len(), 10);
    assert_eq!(headers.get(8), Some("Completed in range"));
    assert_eq!(headers.get(9), Some("Reopened in range"));
    let rows = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(rows.len(), 52);
    let last = rows.last().unwrap();
    assert_eq!(last.get(0), Some("2027-01-11 – 2027-01-17"));
    assert_eq!(last.get(2), Some("'@Tanya"));
    assert_eq!(last.get(3), Some("'=Archived"));
    assert_eq!(last.get(4), Some("2023-11-14"));
    assert_eq!(last.get(5), Some("2027-01-15"));
    assert_eq!(last.get(6), Some("Due date"));
    assert_eq!(last.get(7), Some("Completed"));
    assert_eq!(last.get(8), Some("Unknown"));
    assert_eq!(last.get(9), Some(""));
}

#[test]
fn weekly_project_export_rechecks_the_last_page_and_leaves_an_existing_file_intact() {
    let dir = tempdir().unwrap();
    let last = seed_busy_week(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    choose_week(&mut app);
    app.wait_for("id:weekly-review >> text:/Local follow-ups · 52/")
        .unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut record = db.message_record(last).unwrap().unwrap();
    record.task.as_mut().unwrap().person = "Updated owner".to_owned();
    db.set_message_record(last, &record).unwrap();
    let path = dir.path().join("earlier.csv");
    std::fs::write(&path, "Earlier report").unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press(REVIEW_CSV).unwrap();
    app.wait_for("text:/The mailbox, week or matching tasks changed/")
        .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "Earlier report");
    app.press(REVIEW_BACK).unwrap();
    app.wait_for(REVIEW_WEEK).unwrap();
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Travel %_2026")
    );
    app.type_text("label:Owner or contact", "Updated owner")
        .unwrap();
    app.press(REVIEW_WEEK).unwrap();
    app.wait_for("id:weekly-review >> text:/Local follow-ups · 1 /")
        .unwrap();
    app.wait_for("id:weekly-items >> text:/=Archived/").unwrap();
}

#[test]
fn weekly_project_drafts_use_the_reviewed_alias_and_leave_to_cc_and_bcc_empty() {
    let dir = tempdir().unwrap();
    seed_handoff_alias(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    choose_week(&mut app);
    let sender = "role:button[From ada@example.org]";
    app.wait_for(sender).unwrap();
    app.press(sender).unwrap();
    assert!(
        !app.screen()
            .matches("role:menuitemradio[other@example.org]")
            .unwrap()
    );
    app.press("role:menuitemradio[support@example.org]")
        .unwrap();
    app.press(OPEN_DRAFT).unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Weekly progress · Travel %_2026 · 2027-01-11 – 2027-01-17")
    );
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert!(db.outbox(None).unwrap().is_empty());
    app.type_text("label:Message", "Review on Friday.").unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let outbox = db.outbox(None).unwrap();
    let draft = outbox.first().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    assert!(draft.envelope.recipients.is_empty());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert!(message.cc().is_none() && message.bcc().is_none());
    // The saved MIME may wrap a long sentence across physical lines.
    let text = message
        .body_text(0)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for expected in [
        "Review on Friday.",
        "Waiting on sam@example.org",
        "Hotel receipt",
        "Missing completion dates are unknown.",
    ] {
        assert!(text.contains(expected), "missing {expected} in {text}");
    }
    for private in [
        "Train receipt",
        "=Check the booking",
        "TX-12",
        "Old team",
        "observatory@example.org",
    ] {
        assert!(!text.contains(private), "unexpected {private} in {text}");
    }
}

#[test]
fn phone_project_week_switches_periods_and_excludes_private_notes_until_requested() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig {
        viewport: Size::new(px(360.0), px(640.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(MORNING)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.answer_dialogs_myself();
    for include in [false, true] {
        let layout = app.screen().layout(PROGRESS).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped);
        app.press(PROGRESS).unwrap();
        app.wait_for(REVIEW_WEEK).unwrap();
        app.type_text("label:Project", "Travel %_2026").unwrap();
        if !include {
            app.press("role:radio[Last week]").unwrap();
            app.wait_for("text:2027-01-04 – 2027-01-10").unwrap();
            app.press(REVIEW_WEEK).unwrap();
            app.wait_for("text:/No local follow-ups matched/").unwrap();
            app.press(REVIEW_BACK).unwrap();
            app.press("role:radio[This week]").unwrap();
        }
        app.press(REVIEW_WEEK).unwrap();
        app.wait_for(REVIEW_COPY).unwrap();
        let csv = "id:weekly-review >> role:button[Copy CSV…]";
        for control in [REVIEW_BACK, REVIEW_COPY, csv, OPEN_DRAFT] {
            let layout = app.screen().layout(control).unwrap().unwrap();
            assert!(
                !layout.hidden && !layout.clipped,
                "clipped {control} at {:?}",
                layout.bounds
            );
            assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
        }
        assert!(!app.screen().enabled(OPEN_DRAFT).unwrap());
        if include {
            app.press("role:switch[Include private follow-up notes]")
                .unwrap();
        }
        app.press(if include { csv } else { REVIEW_COPY }).unwrap();
        app.wait_until("project clipboard warning", GONE, |screen| {
            screen.dialogs().len() == if include { 2 } else { 1 }
        })
        .unwrap();
        let question = app.pending_dialog().unwrap().message.as_deref().unwrap();
        assert_eq!(question.contains("includes private notes"), include);
        app.answer_dialog(DialogAnswer::Press(
            if include { "Copy CSV" } else { "Copy report" }.to_owned(),
        ))
        .unwrap();
        app.wait_for(if include {
            "Project follow-ups copied as CSV · 1"
        } else {
            "Project report copied."
        })
        .unwrap();
        let text = app.screen().clipboard().unwrap();
        assert!(text.contains("Hotel receipt"));
        assert_eq!(text.contains("=Check the booking"), include);
        assert!(!text.contains("TX-12") && !text.contains("ada@example.org"));
    }
}

#[test]
fn handoff_draft_uses_the_chosen_account_alias_and_never_addresses_a_person_label() {
    let dir = tempdir().unwrap();
    seed_handoff_alias(dir.path());
    let mut app = desktop(dir.path());
    review_from_support(&mut app);
    app.press(OPEN_DRAFT).unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Follow-up handoff")
    );
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert!(db.outbox(None).unwrap().is_empty());
    app.type_text("label:Message", "I will follow up.").unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    assert!(draft.item.to.is_empty());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let text = message.body_text(0).unwrap();
    for expected in [
        "I will follow up.",
        "Travel %_2026",
        "Waiting on sam@example.org",
        "Hotel receipt",
    ] {
        assert!(text.contains(expected), "missing {expected} in {text}");
    }
    for private in [
        "Train receipt",
        "=Check the booking",
        "TX-12",
        "Old team",
        "observatory@example.org",
    ] {
        assert!(!text.contains(private), "unexpected {private} in {text}");
    }
    assert_eq!(waiting_tasks(&db).len(), 2);
}

#[test]
fn handoff_cannot_fall_back_to_another_identity_if_an_alias_was_removed() {
    let dir = tempdir().unwrap();
    let identity = seed_handoff_alias(dir.path());
    let mut app = desktop(dir.path());
    review_from_support(&mut app);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert!(db.delete_identity(identity).unwrap());
    app.press(OPEN_DRAFT).unwrap();
    app.wait_for("text:/The sending identity changed/").unwrap();
    assert!(!app.screen().matches("label:Subject").unwrap());
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn team_filters_match_both_labels_or_find_unassigned_follow_ups_on_a_phone() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.wait_for(APPLY_FILTER).unwrap();
    assert!(!app.screen().enabled(APPLY_FILTER).unwrap());
    app.type_text("label:Project", "travel %_2026").unwrap();
    app.type_text("label:Owner or contact", "@TANYA").unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.wait_for(APPLY_FILTER).unwrap();
    app.press("role:switch[No project]").unwrap();
    app.press("role:switch[No owner or contact]").unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.press("role:button[Clear filters]").unwrap();
    app.wait_for(TRAIN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for(EDIT_TEAM).unwrap();
    app.press(EDIT_TEAM).unwrap();
    app.wait_for(APPLY_DATES).unwrap();
    app.type_text("label:Project", "Cancelled change").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(APPLY_DATES, GONE).unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert!(waiting_tasks(&db).iter().all(|row| {
        row.record
            .task
            .as_ref()
            .is_some_and(|task| task.project != "Cancelled change")
    }));
}

fn seed_another_team(data: &Path) {
    seed_project(data);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let record = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap()
        .record;
    let other = account(&mut db, "ben@example.org", false);
    let inbox = mailbox(&mut db, other, "INBOX", MailboxRole::Inbox);
    let id = db
        .insert_messages(inbox, vec![message(1, "Other follow-up")])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    db.set_message_record(id, &record).unwrap();
}

#[test]
fn switching_team_filter_accounts_resets_labels_and_blocks_mixed_batch_edits() {
    const ACCOUNT: &str = "role:button[Choose an account]";
    const OTHER: &str = "id:organizer-rows >> text:Other follow-up";
    let dir = tempdir().unwrap();
    seed_another_team(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(TEAM_FILTER).unwrap();
    app.press(TEAM_FILTER).unwrap();
    app.press(ACCOUNT).unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    app.type_text("label:Project", "Private project").unwrap();
    app.press(ACCOUNT).unwrap();
    app.press("role:menuitemradio[ben@example.org]").unwrap();
    assert_eq!(app.screen().input_text("label:Project").unwrap(), Some(""));
    assert!(!app.screen().enabled(APPLY_FILTER).unwrap());
    app.type_text("label:Project", "Travel %_2026").unwrap();
    app.press(APPLY_FILTER).unwrap();
    app.wait_for(OTHER).unwrap();
    app.wait_for_gone(HOTEL, GONE).unwrap();
    app.press("role:button[Account]").unwrap();
    app.press("role:menuitemradio[All accounts]").unwrap();
    app.wait_for(TRAIN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.wait_for(OTHER).unwrap();
    app.press("id:organizer-page").unwrap();
    app.press(EDIT_TEAM).unwrap();
    app.wait_for("Select follow-ups from one account at a time.")
        .unwrap();
    app.press(HANDOFF).unwrap();
    assert!(!app.screen().matches(COPY_LIST).unwrap());
}

#[test]
fn bulk_team_changes_preserve_private_data_and_only_undo_unmodified_rows() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.press("id:organizer-page").unwrap();
    app.press(EDIT_TEAM).unwrap();
    app.wait_for(APPLY_DATES).unwrap();
    assert!(!app.screen().enabled(APPLY_DATES).unwrap());
    app.type_text("label:Project", "Launch").unwrap();
    app.press("role:switch[Clear the owner or contact]")
        .unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut original = waiting_tasks(&db);
    assert_eq!(original.len(), 2);
    app.press(APPLY_DATES).unwrap();
    let undo = "role:button[Undo changes (2)]";
    app.wait_for(undo).unwrap();
    for row in &mut original {
        let mut edited = row.record.clone();
        let task = edited.task.as_mut().unwrap();
        task.project = "Launch".to_owned();
        task.person.clear();
        assert_eq!(
            db.message_record(row.message.id).unwrap(),
            Some(edited.clone())
        );
        if row.message.subject == "Hotel receipt" {
            edited.task.as_mut().unwrap().person = "Someone else".to_owned();
            db.set_message_record(row.message.id, &edited).unwrap();
            row.record = edited;
        }
    }
    app.press(undo).unwrap();
    app.wait_for("text:/Follow-ups restored · 1.*Skipped · 1/")
        .unwrap();
    for row in original {
        assert_eq!(db.message_record(row.message.id).unwrap(), Some(row.record));
    }
}

const RELATED: &str = "role:button[Related follow-ups]";
const RELATED_BY: &str = "role:button[Match labels]";
const RELATED_STATUS: &str = "role:button[Follow-up status]";
const RELATED_BACK: &str = "role:button[Back to follow-up]";
const RELATED_HOTEL: &str = "id:related-rows >> text:Hotel receipt";
const RELATED_NEXT: &str = "role:button[Next page of related follow-ups]";
const RELATED_PREVIOUS: &str = "role:button[Previous page of related follow-ups]";

#[test]
fn related_follow_ups_match_only_this_account_and_preserve_the_unsaved_editor() {
    use fluxmail_proto::TaskStatus;
    let dir = tempdir().unwrap();
    seed_another_team(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let hotel = waiting_tasks(&db)
            .into_iter()
            .find(|row| row.message.subject == "Hotel receipt")
            .unwrap();
        for (uid, title, project, person, status) in [
            (3, "Same work", "Travel %_2026", "Sal", TaskStatus::Open),
            (4, "Same owner", "Other work", "@Tanya", TaskStatus::Waiting),
            (5, "Finished", "Travel %_2026", "@Tanya", TaskStatus::Done),
        ] {
            let id = db
                .insert_messages(hotel.message.mailbox, vec![message(uid, title)])
                .unwrap()
                .added
                .first()
                .unwrap()
                .id;
            let mut record = hotel.record.clone();
            let task = record.task.as_mut().unwrap();
            task.project = project.to_owned();
            task.person = person.to_owned();
            task.status = status;
            task.remind_at = None;
            // A matching historical copy must not make the primary match.
            record.other_tasks.push(hotel.record.task.clone().unwrap());
            db.set_message_record(id, &record).unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(TRAIN).unwrap();
    app.press(TRAIN).unwrap();
    app.wait_for(SAVE).unwrap();
    assert!(!app.screen().matches(RELATED).unwrap());
    app.type_text("label:Project", "  travel %_2026  ").unwrap();
    app.type_text("label:Owner or contact", "@TANYA").unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Unsaved call details").unwrap();
    app.press(RELATED).unwrap();
    app.wait_for(RELATED_HOTEL).unwrap();
    app.wait_for("text:Matches · 1 · Page 1").unwrap();
    assert!(
        !app.screen()
            .matches("id:related-rows >> text:Other follow-up")
            .unwrap()
    );
    let private = "id:related-rows >> text:/Check the booking/";
    assert!(!app.screen().matches(private).unwrap());
    app.press("role:switch[Show private notes]").unwrap();
    app.wait_for(private).unwrap();
    app.press(RELATED_BY).unwrap();
    app.press("role:menuitemradio[Same project]").unwrap();
    app.wait_for("id:related-rows >> text:Same work").unwrap();
    app.wait_for("text:Matches · 2 · Page 1").unwrap();
    assert!(!app.screen().matches(private).unwrap());
    app.press(RELATED_BY).unwrap();
    app.press("role:menuitemradio[Same person]").unwrap();
    app.wait_for("id:related-rows >> text:Same owner").unwrap();
    app.wait_for("text:Matches · 2 · Page 1").unwrap();
    app.press(RELATED_STATUS).unwrap();
    app.press("role:menuitemradio[Completed]").unwrap();
    app.wait_for("id:related-rows >> text:Finished").unwrap();
    app.wait_for_gone(RELATED_HOTEL, GONE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(RELATED_BACK, GONE).unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Unsaved call details")
    );
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("@TANYA")
    );
    save(&mut app).unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let train = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Train receipt")
        .unwrap();
    let task = train.record.task.unwrap();
    assert_eq!(task.note, "Unsaved call details");
    assert_eq!(task.project, "travel %_2026");
    assert_eq!(task.person, "@TANYA");
    assert_eq!(train.record.expense.unwrap().number, "TX-12");
}

#[test]
fn phone_related_follow_ups_page_back_and_keep_the_original_save_conflict_check() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let mut next = hotel.record.clone();
    next.task.as_mut().unwrap().due = Some(1_900_010_000);
    let others = db
        .insert_messages(
            hotel.message.mailbox,
            (3..=27)
                .map(|uid| message(uid, &format!("Progress {uid}")))
                .collect(),
        )
        .unwrap()
        .added;
    for item in others {
        db.set_message_record(item.id, &next).unwrap();
    }
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(HOTEL).unwrap();
    app.wait_for(RELATED).unwrap();
    app.press(RELATED).unwrap();
    app.wait_for(RELATED_HOTEL).unwrap();
    app.wait_for("id:related-rows >> text:/This message · saved version/")
        .unwrap();
    app.wait_for("text:Matches · 26 · Page 1").unwrap();
    for control in [RELATED_BY, RELATED_STATUS, RELATED_NEXT, RELATED_BACK] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(
            !layout.hidden && !layout.clipped,
            "clipped {control} at {:?}",
            layout.bounds
        );
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.press(RELATED_NEXT).unwrap();
    app.wait_for("text:Matches · 26 · Page 2").unwrap();
    app.wait_for("id:related-rows >> text:Progress 3").unwrap();
    assert!(!app.screen().enabled(RELATED_NEXT).unwrap());
    app.press(RELATED_PREVIOUS).unwrap();
    app.wait_for(RELATED_HOTEL).unwrap();
    let mut changed = hotel.record.clone();
    changed.task.as_mut().unwrap().note = "Changed elsewhere".into();
    db.set_message_record(hotel.message.id, &changed).unwrap();
    app.press(RELATED_BACK).unwrap();
    app.wait_for_gone(RELATED_BACK, GONE).unwrap();
    app.clear("label:Owner or contact").unwrap();
    app.type_text("label:Owner or contact", "Aria").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/This record changed elsewhere/")
        .unwrap();
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("Aria")
    );
    assert_eq!(db.message_record(hotel.message.id).unwrap(), Some(changed));
}

#[test]
fn reuse_an_existing_project_and_contact_without_replacing_private_notes_or_receipts() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("id:organizer-rows >> text:/Project · Travel %_2026/")
        .unwrap();
    app.wait_for("id:organizer-rows >> text:/Waiting on @Tanya/")
        .unwrap();
    app.press("id:organizer-rows >> text:Train receipt")
        .unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text("label:Project", "%_").unwrap();
    for (field, value) in [
        ("Choose an existing project", "Travel %_2026"),
        ("Choose an existing person", "@Tanya"),
    ] {
        let pick = format!("role:button[{field}]");
        app.wait_until("load existing labels", GONE, |screen| {
            screen.enabled(&pick) == Ok(true)
        })
        .unwrap();
        app.press(&pick).unwrap();
        app.press(&format!("role:menuitem[{value}]")).unwrap();
    }
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Travel %_2026")
    );
    app.clear("label:Owner or contact").unwrap();
    app.type_text("label:Owner or contact", &"P".repeat(121))
        .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("Use one line of up to 120 characters for each project or person.")
        .unwrap();
    app.clear("label:Owner or contact").unwrap();
    app.type_text("label:Owner or contact", "  Leo  ").unwrap();
    save(&mut app).unwrap();
    app.wait_for("id:organizer-rows >> text:/Waiting on Leo/")
        .unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let train = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Train receipt")
        .unwrap();
    let record = train.record;
    let task = record.task.unwrap();
    assert_eq!(task.project, "Travel %_2026");
    assert_eq!(task.person, "Leo");
    assert_eq!(task.note, "=Check the booking");
    assert_eq!(record.expense.unwrap().number, "TX-12");
}

#[test]
fn phone_follow_up_editor_preserves_the_project_and_contact_after_reopening() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    let row = "id:organizer-rows >> text:Hotel receipt";
    app.wait_for(row).unwrap();
    app.press(row).unwrap();
    app.wait_for(SAVE).unwrap();
    for control in [
        "role:button[Choose an existing project]",
        "role:button[Choose an existing person]",
        SAVE,
    ] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.clear("label:Project").unwrap();
    app.type_text("label:Project", "Expo").unwrap();
    save(&mut app).unwrap();
    app.wait_for("id:organizer-rows >> text:/Project · Expo/")
        .unwrap();
    app.press(row).unwrap();
    app.wait_for(SAVE).unwrap();
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Expo")
    );
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("@Tanya")
    );
}

#[test]
fn a_phone_follow_up_editor_disables_close_while_it_waits_for_an_answer() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press(OPEN).unwrap();
    app.press("id:organizer-rows >> text:Hotel receipt")
        .unwrap();
    app.wait_for(SAVE).unwrap();
    // The editor's button; the second is that of the organizer behind it.
    let close = "role:button[Close] >> nth=0";
    assert!(app.screen().enabled(close).unwrap());
    app.answer_dialogs_myself();
    app.press("role:button[Remove record]").unwrap();
    app.wait_until("removal warning", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    assert!(!app.screen().enabled(close).unwrap());
}

#[test]
fn export_selected_follow_ups_with_times_without_expenses_or_status_changes() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    let select = "id:organizer-rows >> label:Select Hotel receipt";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    let path = dir.path().join("tasks.csv");
    app.on_save_dialog(Some(path.clone())).unwrap();
    let export = "role:button[Export CSV…]";
    app.wait_until("follow-up page ready", GONE, |screen| {
        screen.enabled(export) == Ok(true)
    })
    .unwrap();
    app.press(export).unwrap();
    app.wait_for("Follow-ups exported: 1.").unwrap();
    let content = std::fs::read_to_string(path).unwrap();
    let mut table = csv::Reader::from_reader(content.as_bytes());
    assert_eq!(table.headers().unwrap().get(5), Some("Due at"));
    let mut records = table.records();
    let row = records.next().unwrap().unwrap();
    assert!(records.next().is_none());
    assert_eq!(row.get(3), Some("Hotel receipt"));
    assert_eq!(row.get(4), Some("Waiting for reply"));
    for (column, seconds) in [(5, 1_900_000_000), (6, 1_899_990_000)] {
        let at = row.get(column).unwrap().parse::<jiff::Timestamp>().unwrap();
        assert_eq!(at.as_second(), seconds);
    }
    assert_eq!(row.get(9), Some("'=Check the booking"));
    assert_eq!(row.get(10), Some("Travel %_2026"));
    assert_eq!(row.get(11), Some("'@Tanya"));
    assert!(!content.contains("TX-12") && !content.contains("Trip"));
    app.wait_for(select).unwrap();
    app.wait_for("id:organizer-rows >> label:Select Train receipt")
        .unwrap();
}

#[test]
fn stale_follow_up_export_preserves_the_existing_file_until_reviewed_again() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    let select = "id:organizer-rows >> label:Select Hotel receipt";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    let export = "role:button[Export CSV…]";
    app.wait_until("follow-up page ready", GONE, |screen| {
        screen.enabled(export) == Ok(true)
    })
    .unwrap();
    let path = dir.path().join("tasks.csv");
    app.on_save_dialog(Some(path.clone())).unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let changed = "The selected mail changed. Review the refreshed list and try again.";
    let exported = "Follow-ups exported: 1.";
    // The changes of the start are read once more a moment later. When that
    // falls between the write and the press, the list is not stale: the
    // export then holds what it shows, and another note makes it stale.
    let note = (1..=5)
        .map(|attempt| format!("Confirm rates {attempt}"))
        .find(|note| {
            std::fs::write(&path, "Earlier export").unwrap();
            row.record.task.as_mut().unwrap().note.clone_from(note);
            db.set_message_record(row.message.id, &row.record).unwrap();
            app.press(export).unwrap();
            app.wait_until("an answer to the export", GONE, |screen| {
                screen.shows(changed) || screen.shows(exported)
            })
            .unwrap();
            let file = std::fs::read_to_string(&path).unwrap();
            if app.screen().shows(changed) {
                assert_eq!(file, "Earlier export");
                return true;
            }
            assert!(file.contains(note.as_str()), "wrote a stale note");
            app.press(select).unwrap();
            app.wait_until("follow-up page ready", GONE, |screen| {
                screen.enabled(export) == Ok(true)
            })
            .unwrap();
            false
        })
        .expect("a stale list is never exported");
    app.wait_for(&format!("id:organizer-rows >> text:/{note}/"))
        .unwrap();
    app.press(export).unwrap();
    app.wait_for(exported).unwrap();
    let csv = std::fs::read_to_string(path).unwrap();
    assert!(csv.contains(&note) && csv.contains("Hotel receipt"));
    assert!(!csv.contains("Check the booking") && !csv.contains("Train receipt"));
}

#[test]
fn phone_cannot_copy_a_deleted_follow_up_from_an_open_confirmation() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    let select = "id:organizer-rows >> label:Select Train receipt";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    let copy = "role:button[Copy CSV…]";
    app.wait_until("follow-up page ready", GONE, |screen| {
        screen.enabled(copy) == Ok(true)
    })
    .unwrap();
    app.answer_dialogs_myself();
    app.press(copy).unwrap();
    app.wait_until("clipboard warning", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Train receipt")
        .unwrap();
    db.delete_messages(&[row.message.id]).unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy CSV".to_owned()))
        .unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    app.wait_for_gone(select, GONE).unwrap();
    app.wait_for_gone(copy, GONE).unwrap();
    assert_eq!(app.screen().clipboard(), None);
}

#[test]
fn phone_follow_up_copy_warns_before_exposing_private_notes() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    let select = "id:organizer-rows >> label:Select Train receipt";
    let copy = "role:button[Copy CSV…]";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    app.wait_until("follow-up page ready", GONE, |screen| {
        screen.enabled(copy) == Ok(true)
    })
    .unwrap();
    for target in [
        select,
        RESCHEDULE,
        EDIT_TEAM,
        HANDOFF,
        copy,
        "role:button[Mark complete]",
    ] {
        let layout = app.screen().layout(target).unwrap().unwrap();
        assert!(
            !layout.hidden && !layout.clipped,
            "clipped {target} {:?} within {:?}",
            layout.bounds,
            app.screen().layout(ROWS).unwrap().unwrap().bounds
        );
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.answer_dialogs_myself();
    app.press(copy).unwrap();
    app.wait_until("clipboard warning", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Copy 1 follow-up to the clipboard?")
    );
    let question = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(question.contains("follow-up status") && question.contains("Other apps may read"));
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    assert_eq!(app.screen().clipboard(), None);
    app.press(copy).unwrap();
    app.wait_until("copy follow-ups", GONE, |s| s.dialogs().len() == 2)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy CSV".to_owned()))
        .unwrap();
    app.wait_for("Follow-ups copied: 1.").unwrap();
    let csv = app.screen().clipboard().unwrap();
    assert!(csv.contains("Train receipt") && csv.contains("'=Check the booking"));
    assert!(!csv.contains("Hotel receipt") && !csv.contains("TX-12"));
}

#[test]
fn palette_opens_the_requested_tool_in_the_current_account_and_respects_dialogs() {
    const PALETTE: &str = "text:Type a command";
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let other = account(&mut db, "bob@example.org", false);
        let inbox = mailbox(&mut db, other, "INBOX", MailboxRole::Inbox);
        db.insert_messages(inbox, vec![message(1, "Bob receipt")])
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let bob = "role:button[bob@example.org]";
    app.wait_for(bob).unwrap();
    app.press(bob).unwrap();
    expect_message(&mut app, "Bob receipt").unwrap();
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE).unwrap();
    app.type_text(PALETTE, "Advanced search").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:button[Run search]").unwrap();
    app.wait_for("text:/Local copies in this scope: 1/")
        .unwrap();
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE).unwrap();
    assert_eq!(
        app.screen()
            .count("role:option[/^Mail organizer · /]")
            .unwrap(),
        0
    );
    assert_eq!(
        app.screen().count("role:option[Advanced search]").unwrap(),
        0
    );
    app.press_key("escape").unwrap();
    app.wait_for_gone(PALETTE, GONE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:button[Run search]", GONE).unwrap();
    for (title, screen) in [
        ("Follow-up", "text:Open and waiting"),
        ("Subscriptions", "text:/Grouped by account/"),
        ("Storage", "text:Largest first"),
        ("Receipts", "text:All receipts"),
    ] {
        app.press_key("Meta+k").unwrap();
        app.wait_for(PALETTE).unwrap();
        app.type_text(PALETTE, "Mail organizer").unwrap();
        app.press(&format!("role:option[Mail organizer · {title}]"))
            .unwrap();
        app.wait_for_gone(PALETTE, GONE).unwrap();
        app.wait_for(screen).unwrap();
        if title == "Receipts" {
            app.wait_for("id:organizer-rows >> text:Bob receipt")
                .unwrap();
            assert_eq!(
                app.screen()
                    .count("id:organizer-rows >> text:Hotel receipt")
                    .unwrap(),
                0
            );
        }
        app.press_key("escape").unwrap();
        app.wait_for_gone(screen, GONE).unwrap();
    }
    app.press("role:button[ada@example.org]").unwrap();
    expect_message(&mut app, "Hotel receipt").unwrap();
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE).unwrap();
    app.type_text(PALETTE, "Receipts").unwrap();
    app.press("role:option[Mail organizer · Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:Hotel receipt")
        .unwrap();
    assert_eq!(
        app.screen()
            .count("id:organizer-rows >> text:Bob receipt")
            .unwrap(),
        0
    );
}

#[test]
fn keyboard_on_a_phone_opens_the_selected_organizer_page_and_back_returns_to_mail() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press_key("Control+k").unwrap();
    app.wait_for("text:Type a command").unwrap();
    app.type_text("text:Type a command", "Receipts").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("text:All receipts").unwrap();
    app.wait_for("id:organizer-rows >> text:Hotel receipt")
        .unwrap();
    app.back().unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    app.wait_for("label:Search mail").unwrap();
}

fn seed_versions(dir: &Path) -> (fluxmail_proto::MessageId, fluxmail_proto::MessageRecord) {
    use fluxmail_proto::{Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus};
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let id = db
        .insert_messages(inbox, vec![message(1, "Conference")])
        .unwrap()
        .added
        .remove(0)
        .id;
    let current = MailTask {
        status: TaskStatus::Open,
        due: Some(2_100_000_000),
        remind_at: None,
        note: "Call host".to_owned(),
        ..Default::default()
    };
    let record = MessageRecord {
        other_tasks: vec![
            MailTask {
                status: TaskStatus::Waiting,
                due: Some(1_900_015_200),
                remind_at: Some(1000),
                note: "Confirm lunch".to_owned(),
                project: "Venue".to_owned(),
                person: "Hana".to_owned(),
                steps: vec![],
                ..Default::default()
            },
            MailTask {
                remind_at: Some(2_000_000_000),
                note: "Check train".to_owned(),
                ..current.clone()
            },
        ],
        task: Some(current),
        expense: Some(Expense {
            status: ExpenseStatus::Pending,
            hundredths: Some(1234),
            currency: "USD".to_owned(),
            number: "TX-1".to_owned(),
            note: "Hotel".to_owned(),
            ..Expense::default()
        }),
        other_expenses: vec![Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(3507),
            currency: "CNY".to_owned(),
            number: "TX-2".to_owned(),
            note: "Lunch".to_owned(),
            ..Expense::default()
        }],
    };
    db.set_message_record(id, &record).unwrap();
    (id, record)
}

const VERSION_ROW: &str = "id:organizer-rows >> text:Conference";
const USE_VERSION: &str = "role:button[Use this version]";
const REMOVE_VERSION: &str = "role:button[Remove this version]";

fn review_versions(app: &mut Headless) -> Result<(), String> {
    app.wait_for(VERSION_ROW)?;
    app.press(VERSION_ROW)?;
    app.wait_for(SAVE)?;
    app.scroll("id:record-editor", px(5000.0))?;
    app.wait_for(USE_VERSION)
}

#[test]
fn follow_up_versions_keep_unsaved_edits_and_do_not_reactivate_a_past_alarm() {
    let dir = tempdir().unwrap();
    let (id, mut expected) = seed_versions(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("id:organizer-rows >> text:/3 versions/")
        .unwrap();
    review_versions(&mut app).unwrap();
    app.wait_for("text:/has passed. Using this version clears it/")
        .unwrap();
    app.wait_for("text:/Project · Venue/").unwrap();
    app.wait_for("text:/Waiting on Hana/").unwrap();
    app.type_text("label:Project", "Materials").unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Call Anna").unwrap();
    app.press("role:button[Next version]").unwrap();
    app.wait_for("Other version 2 of 2").unwrap();
    app.wait_for("text:/Check train/").unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Call Anna")
    );
    app.press("role:button[Previous version]").unwrap();
    app.wait_for("Other version 1 of 2").unwrap();
    app.press(USE_VERSION).unwrap();
    app.wait_for("text:/Call Anna/").unwrap();
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Venue")
    );
    assert_eq!(
        app.screen().input_text("label:Owner or contact").unwrap(),
        Some("Hana")
    );
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Confirm lunch")
    );
    assert!(app.screen().matches("text:Mar 17, 2030").unwrap());
    save(&mut app).unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let primary = expected.task.as_mut().unwrap();
    primary.note = "Call Anna".to_owned();
    primary.project = "Materials".to_owned();
    std::mem::swap(primary, expected.other_tasks.first_mut().unwrap());
    primary.remind_at = None;
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
    assert_eq!(db.next_task_reminder().unwrap(), None);
}

#[test]
fn switching_twice_after_discarding_the_original_keeps_each_versions_private_history() {
    use fluxmail_proto::{ReviewDecision, ReviewPerson, ReviewVersion, TaskActivity};
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (id, mut expected) = seed_versions(dir.path());
    for (task, (name, at)) in expected
        .task
        .iter_mut()
        .chain(&mut expected.other_tasks)
        .zip([("Original", 100), ("Venue", 200), ("Travel", 300)])
    {
        task.note = "Conference".into();
        task.activity = vec![TaskActivity { at, done: false }];
        task.reviews = vec![ReviewVersion {
            name: name.into(),
            started_at: at,
            people: vec![ReviewPerson {
                address: "jo@example.org".into(),
                decision: ReviewDecision::Pending,
                evidence: None,
                recorded_at: None,
            }],
        }];
    }
    SqliteStorage::open(&path)
        .unwrap()
        .set_message_record(id, &expected)
        .unwrap();
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    review_versions(&mut app).unwrap();
    app.wait_for("text:/Latest · Venue/").unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Draft to discard").unwrap();
    app.press(USE_VERSION).unwrap();
    app.wait_for("text:/Latest · Original/").unwrap();
    app.wait_for("text:/Draft to discard/").unwrap();
    app.press(REMOVE_VERSION).unwrap();
    app.wait_for("text:/Latest · Travel/").unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Updated venue").unwrap();
    app.press(USE_VERSION).unwrap();
    app.wait_for("text:/Latest · Venue/").unwrap();
    app.wait_for("text:/Updated venue/").unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Updated itinerary").unwrap();
    assert_eq!(
        SqliteStorage::open(&path)
            .unwrap()
            .message_record(id)
            .unwrap()
            .as_ref(),
        Some(&expected)
    );
    save(&mut app).unwrap();
    drop(app);
    expected.task = expected.other_tasks.pop();
    expected.task.as_mut().unwrap().note = "Updated itinerary".into();
    let venue = expected.other_tasks.first_mut().unwrap();
    venue.note = "Updated venue".into();
    venue.remind_at = None;
    let db = SqliteStorage::open(&path).unwrap();
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
    assert_eq!(db.next_task_reminder().unwrap(), Some((id, 2_000_000_000)));
}

#[test]
fn receipt_versions_are_staged_until_save_and_never_change_the_follow_up() {
    let dir = tempdir().unwrap();
    let (id, mut expected) = seed_versions(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:/2 versions.*USD 12.34/")
        .unwrap();
    app.press("label:Select Conference").unwrap();
    app.wait_for("text:/USD 12.34/").unwrap();
    assert!(!app.screen().matches("text:/CNY 35.07/").unwrap());
    review_versions(&mut app).unwrap();
    app.wait_for("text:/Receipt number TX-2/").unwrap();
    app.wait_for("text:/CNY 35.07/").unwrap();
    app.press(REMOVE_VERSION).unwrap();
    app.wait_for("text:/Save to keep only the current version/")
        .unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    review_versions(&mut app).unwrap();
    app.press(USE_VERSION).unwrap();
    app.wait_for("text:/Receipt number TX-1/").unwrap();
    assert_eq!(
        app.screen().input_text("label:Amount").unwrap(),
        Some("35.07")
    );
    save(&mut app).unwrap();
    app.wait_for("id:organizer-rows >> text:/2 versions.*CNY 35.07/")
        .unwrap();
    review_versions(&mut app).unwrap();
    app.press(REMOVE_VERSION).unwrap();
    save(&mut app).unwrap();
    app.wait_for_gone("id:organizer-rows >> text:/2 versions/", GONE)
        .unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    expected.expense = expected.other_expenses.pop();
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
}

#[test]
fn removing_all_follow_up_versions_requires_confirmation_and_preserves_receipts() {
    let dir = tempdir().unwrap();
    let (id, mut expected) = seed_versions(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    review_versions(&mut app).unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Remove all versions]").unwrap();
    app.wait_until("confirm all follow-up versions", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Remove all 3 follow-up versions for this message?")
    );
    app.answer_dialog(DialogAnswer::Press("Remove all versions".to_owned()))
        .unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    expected.task = None;
    expected.other_tasks.clear();
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
}

#[test]
fn reviewing_versions_does_not_overwrite_a_concurrent_change() {
    let dir = tempdir().unwrap();
    let (id, mut newer) = seed_versions(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    review_versions(&mut app).unwrap();
    app.press(USE_VERSION).unwrap();
    app.wait_for("text:/Call host/").unwrap();

    // Another label was merged while the editor was open.
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut extra = newer.task.clone().unwrap();
    extra.note = "Arrange ticket".to_owned();
    newer.other_tasks.push(extra);
    db.set_message_record(id, &newer).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/This record changed elsewhere/")
        .unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Confirm lunch")
    );
    assert_eq!(db.message_record(id).unwrap(), Some(newer));
}

const RESCHEDULE: &str = "role:button[Reschedule follow-ups]";
const APPLY_DATES: &str = "role:button[Apply changes]";

fn schedule_page(app: &mut Headless) -> Result<(), String> {
    app.wait_for(ROWS)?;
    app.press("id:organizer-page")?;
    app.wait_for(RESCHEDULE)?;
    app.press(RESCHEDULE)?;
    app.wait_for(APPLY_DATES)
}

fn waiting_tasks(db: &SqliteStorage) -> Vec<fluxmail_proto::OrganizerItem> {
    use fluxmail_proto::{OrganizerQuery, OrganizerView, TaskFilter};
    db.organizer(&OrganizerQuery {
        view: OrganizerView::Tasks(TaskFilter::Waiting),
        account: None,
        text: String::new(),
        dated: None,
        after: None,
        limit: 50,
    })
    .unwrap()
    .items
}

#[test]
fn reschedule_a_page_and_undo_only_unchanged_follow_ups() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    schedule_page(&mut app).unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let before = waiting_tasks(&db);
    assert_eq!(before.len(), 2);
    app.press("role:button[+1 week]").unwrap();
    app.press(APPLY_DATES).unwrap();
    let undo = "role:button[Undo changes (2)]";
    app.wait_for(undo).unwrap();
    let mut newer = None;
    for row in &before {
        let mut shifted = row.record.clone();
        let task = shifted.task.as_mut().unwrap();
        task.due = Some(1_900_604_800);
        task.remind_at = Some(1_900_594_800);
        assert_eq!(
            db.message_record(row.message.id).unwrap(),
            Some(shifted.clone())
        );
        if row.message.subject == "Hotel receipt" {
            shifted.expense.as_mut().unwrap().note = "Filed separately".to_owned();
            db.set_message_record(row.message.id, &shifted).unwrap();
            newer = Some(shifted);
        }
    }
    app.press(undo).unwrap();
    app.wait_for("text:/Follow-ups restored · 1.*Skipped · 1/")
        .unwrap();
    for row in before {
        let expected = if row.message.subject == "Hotel receipt" {
            newer.clone().unwrap()
        } else {
            row.record
        };
        assert_eq!(db.message_record(row.message.id).unwrap(), Some(expected));
    }
}

#[test]
fn reschedule_preserves_versions_and_rejects_a_stale_picker() {
    let dir = tempdir().unwrap();
    let (id, original) = seed_versions(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    schedule_page(&mut app).unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let tomorrow = "role:button[Tomorrow at 8 AM]";
    assert!(!app.screen().enabled(APPLY_DATES).unwrap());
    app.press(tomorrow).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(APPLY_DATES, GONE).unwrap();
    assert_eq!(db.message_record(id).unwrap(), Some(original.clone()));
    app.press(RESCHEDULE).unwrap();
    app.wait_for(tomorrow).unwrap();
    app.press(tomorrow).unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for("role:button[Undo changes (1)]").unwrap();
    app.wait_for("Updated 1 follow-up.").unwrap();
    let mut expected = original;
    let current = expected.task.as_mut().unwrap();
    current.due = Some(1_800_143_999);
    current.remind_at = Some(1_800_086_400);
    assert_eq!(db.message_record(id).unwrap(), Some(expected.clone()));
    schedule_page(&mut app).unwrap();
    app.press("role:switch[Clear follow-up reminders]").unwrap();
    app.press("role:switch[Clear local due dates]").unwrap();
    expected.task.as_mut().unwrap().note = "Discussed with organizer".to_owned();
    db.set_message_record(id, &expected).unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for("text:/Updated 0 follow-ups.*Skipped · 1/")
        .unwrap();
    assert_eq!(db.message_record(id).unwrap(), Some(expected));
}

#[test]
fn reopening_a_server_completion_and_undoing_it_restores_the_implicit_flag() {
    use fluxmail_proto::{FollowUp, MessageRecord, TaskStatus};

    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let id = db
        .insert_messages(inbox, vec![message(1, "Completed contract")])
        .unwrap()
        .added
        .remove(0)
        .id;
    let flag = FollowUp {
        due: None,
        completed: Some(1000),
    };
    db.set_follow_ups(&[(id, Some(flag))]).unwrap();
    drop(db);

    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("role:button[Filter messages]").unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Completed]").unwrap();
    let select = "id:organizer-rows >> label:Select Completed contract";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    app.press("role:button[Reopen]").unwrap();
    let undo = "role:button[Undo changes (1)]";
    app.wait_for(undo).unwrap();
    let db = SqliteStorage::open(&path).unwrap();
    let task = db.message_record(id).unwrap().unwrap().task.unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert!(matches!(task.activity.as_slice(), [event] if !event.done && event.at > 1000));

    app.press(undo).unwrap();
    app.wait_for(select).unwrap();
    assert_eq!(
        db.message_record(id).unwrap(),
        Some(MessageRecord::default())
    );
    assert_eq!(db.summaries(&[id]).unwrap().remove(0).follow_up, Some(flag));
}

#[test]
fn clearing_local_dates_skips_server_flags_without_a_local_task() {
    use fluxmail_proto::{FollowUp, MailTask, MessageRecord, TaskStatus};
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let id = |db: &mut SqliteStorage, uid, subject| {
        db.insert_messages(inbox, vec![message(uid, subject)])
            .unwrap()
            .added
            .remove(0)
            .id
    };
    let server = id(&mut db, 1, "Only on server");
    let local = id(&mut db, 2, "Local due date");
    let flag = FollowUp {
        due: Some(1_900_000_000),
        completed: None,
    };
    db.set_follow_ups(&[(server, Some(flag))]).unwrap();
    let mut expected = MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Open,
            due: Some(1_900_000_000),
            remind_at: None,
            note: "Keep work".to_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    db.set_message_record(local, &expected).unwrap();
    drop(db);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    let select = "id:organizer-rows >> label:Select Only on server";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    app.press(RESCHEDULE).unwrap();
    let clear = "role:switch[Clear local due dates]";
    app.wait_for(clear).unwrap();
    app.press(clear).unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for("These follow-ups already have those settings.")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(APPLY_DATES, GONE).unwrap();
    app.press("id:organizer-rows >> label:Select Local due date")
        .unwrap();
    app.press(RESCHEDULE).unwrap();
    app.wait_for(clear).unwrap();
    app.press(clear).unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for("role:button[Undo changes (1)]").unwrap();
    expected.task.as_mut().unwrap().due = None;
    let db = SqliteStorage::open(&path).unwrap();
    assert_eq!(db.message_record(local).unwrap(), Some(expected));
    assert_eq!(
        db.message_record(server).unwrap(),
        Some(MessageRecord::default())
    );
    assert_eq!(
        db.summaries(&[server]).unwrap().first().unwrap().follow_up,
        Some(flag)
    );
}

fn verify_undo_history(record: &mut fluxmail_proto::MessageRecord) {
    let events = std::mem::take(&mut record.task.as_mut().unwrap().activity);
    let [completed, reopened] = events.as_slice() else {
        panic!("expected a completion and reopening");
    };
    assert!(completed.done && !reopened.done);
    assert!(completed.at > 0 && completed.at <= reopened.at);
}

#[test]
fn undo_completion_from_an_empty_page_preserves_reminders() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ROWS).unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let before = waiting_tasks(&db);
    app.press("id:organizer-page").unwrap();
    app.press("role:button[Mark complete]").unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    assert!(db.next_task_reminder().unwrap().is_none());
    // The last row disappears on the engine event. The batch still has
    // to read the exact recorded transition before it can offer undo.
    app.wait_for("role:button[Undo changes (2)]").unwrap();
    app.press("role:button[Undo changes (2)]").unwrap();
    app.wait_for("Follow-ups restored · 2.").unwrap();
    app.wait_for("id:organizer-rows >> text:Train receipt")
        .unwrap();
    let mut restored = waiting_tasks(&db);
    for row in &mut restored {
        verify_undo_history(&mut row.record);
    }
    assert_eq!(restored, before);
}

#[test]
fn phone_can_clear_local_dates_without_altering_receipts() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    schedule_page(&mut app).unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let before = waiting_tasks(&db);
    for target in [
        "role:switch[Clear local due dates]",
        "role:switch[Clear follow-up reminders]",
        APPLY_DATES,
    ] {
        let layout = app.screen().layout(target).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped);
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
        app.press(target).unwrap();
    }
    app.wait_for("role:button[Undo changes (2)]").unwrap();
    for row in before {
        let mut expected = row.record;
        let task = expected.task.as_mut().unwrap();
        task.due = None;
        task.remind_at = None;
        assert_eq!(db.message_record(row.message.id).unwrap(), Some(expected));
    }
}

fn deadline_filter(app: &mut Headless, option: &str, subject: &str) -> Result<(), String> {
    app.press("role:button[Filter messages]")?;
    app.press(&format!("role:menuitemradio[{option}]"))?;
    app.wait_for(&format!("id:organizer-rows >> text:{subject}"))
}

#[test]
fn travel_resets_the_deadline_page_even_when_the_clock_has_not_advanced() {
    use fluxmail_proto::{MailTask, MessageRecord};
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        // At 08:00 UTC the 50 evening deadlines are today in UTC but
        // tomorrow in Shanghai. Each zone therefore has a second page.
        for uid in 1..=52 {
            let (subject, due) = match uid {
                1 => ("Lunch".to_owned(), 1_800_014_400),
                52 => ("Next lunch".to_owned(), 1_800_100_800),
                _ => (format!("Evening {uid}"), 1_800_043_200 + i64::from(uid)),
            };
            let id = db
                .insert_messages(inbox, vec![message(uid, &subject)])
                .unwrap()
                .added
                .remove(0)
                .id;
            db.set_message_record(
                id,
                &MessageRecord {
                    task: Some(MailTask {
                        due: Some(due),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ROWS).unwrap();
    for (filter, first, last, zone, remaining) in [
        (
            "Due later today",
            "Lunch",
            "Evening 51",
            "Asia/Shanghai",
            "Lunch",
        ),
        (
            "Tomorrow and later",
            "Evening 2",
            "Next lunch",
            "UTC",
            "Next lunch",
        ),
    ] {
        deadline_filter(&mut app, filter, first).unwrap();
        app.wait_until("second deadline page available", GONE, |screen| {
            screen.enabled("role:button[Next page]") == Ok(true)
        })
        .unwrap();
        app.press("role:button[Next page]").unwrap();
        app.wait_for(&format!("id:organizer-rows >> text:{last}"))
            .unwrap();
        app.wait_for("text:/51 messages .* Page 2/").unwrap();
        app.set_environment("travel across midnight", |environment| {
            environment.locale_settings.time_zone = TimeZone::parse(zone).unwrap();
        })
        .unwrap();
        app.wait_for("text:/1 message .* Page 1/").unwrap();
        app.wait_for(&format!("id:organizer-rows >> text:{remaining}"))
            .unwrap();
        assert!(!app.screen().enabled("role:button[Previous page]").unwrap());
    }
}

#[test]
fn finishing_the_only_row_of_the_last_page_returns_to_the_one_before() {
    use fluxmail_proto::{MailTask, MessageRecord};
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        let added = db
            .insert_messages(
                inbox,
                (1..=51)
                    .map(|uid| message(uid, &format!("Trip {uid}")))
                    .collect(),
            )
            .unwrap()
            .added;
        for item in added {
            let record = MessageRecord {
                task: Some(MailTask::default()),
                ..Default::default()
            };
            db.set_message_record(item.id, &record).unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_until("the second page", GONE, |screen| {
        screen.enabled("role:button[Next page]") == Ok(true)
    })
    .unwrap();
    app.press("role:button[Next page]").unwrap();
    app.wait_for("text:/51 messages .* Page 2/").unwrap();
    app.press("id:organizer-page").unwrap();
    app.press("role:button[Mark complete]").unwrap();
    app.wait_for("text:/50 messages .* Page 1/").unwrap();
}

#[test]
fn follow_up_deadlines_roll_over_at_local_midnight_and_undo_undated_edits() {
    use fluxmail_proto::{MailTask, MessageRecord, TaskStatus};
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        for (uid, name, due) in [
            (1, "Unplanned trip", None),
            (2, "Late reply", Some(1_800_000_000)),
            (3, "End of today", Some(1_800_057_599)),
            (4, "Tomorrow lunch", Some(1_800_100_800)),
        ] {
            let id = db
                .insert_messages(inbox, vec![message(uid, name)])
                .unwrap()
                .added
                .remove(0)
                .id;
            db.set_message_record(
                id,
                &MessageRecord {
                    task: Some(MailTask {
                        status: TaskStatus::Waiting,
                        due,
                        remind_at: None,
                        note: String::new(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ROWS).unwrap();
    deadline_filter(&mut app, "Overdue", "Late reply").unwrap();
    deadline_filter(&mut app, "Tomorrow and later", "Tomorrow lunch").unwrap();
    assert!(
        !app.screen()
            .matches("id:organizer-rows >> text:End of today")
            .unwrap()
    );
    deadline_filter(&mut app, "Due later today", "End of today").unwrap();
    assert!(
        !app.screen()
            .matches("id:organizer-rows >> text:Late reply")
            .unwrap()
    );
    app.fast_forward(Duration::from_secs(17 * 3600)).unwrap();
    app.wait_for("id:organizer-rows >> text:Tomorrow lunch")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:organizer-rows >> text:End of today")
            .unwrap()
    );
    deadline_filter(&mut app, "No due date", "Unplanned trip").unwrap();
    schedule_page(&mut app).unwrap();
    app.press("role:button[+1 day]").unwrap();
    app.press(APPLY_DATES).unwrap();
    app.wait_for_gone(ROWS, GONE).unwrap();
    app.press("role:button[Undo changes (1)]").unwrap();
    app.wait_for("id:organizer-rows >> text:Unplanned trip")
        .unwrap();
}

#[test]
fn compare_receipt_numbers_across_months_without_losing_the_draft() {
    use fluxmail_proto::{ExpenseStatus, MessageRecord};
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let path = dir.path().join("fluxmail.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let current = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let mut letter = message(3, "Business lunch");
    letter.date = 1_750_000_000;
    let lunch = db
        .insert_messages(current.message.mailbox, vec![letter])
        .unwrap()
        .added
        .remove(0)
        .id;
    let mut receipt = current.record.expense.clone().unwrap();
    receipt.status = ExpenseStatus::Submitted;
    receipt.note = "Team lunch".to_owned();
    receipt.hundredths = Some(4750);
    receipt.number = "tX-\u{3000}12".to_owned();
    db.set_message_record(
        lunch,
        &MessageRecord {
            expense: Some(receipt),
            ..Default::default()
        },
    )
    .unwrap();
    drop(db);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:/Same number on 2 others/")
        .unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Repeated numbers]").unwrap();
    app.press("label:Filter by message month").unwrap();
    app.press("text:January 2027").unwrap();
    let hotel = "id:organizer-rows >> text:Hotel receipt";
    app.wait_for(hotel).unwrap();
    assert!(
        !app.screen()
            .matches("id:organizer-rows >> text:Business lunch")
            .unwrap()
    );
    app.press(hotel).unwrap();
    app.wait_for(SAVE).unwrap();
    let review = "role:button[Review matching receipts (2)]";
    app.wait_for(review).unwrap();
    app.clear("label:Note").unwrap();
    app.type_text("label:Note", "Pending approval").unwrap();
    app.press(review).unwrap();
    app.wait_for("id:matching-receipts >> text:/Business lunch/")
        .unwrap();
    app.wait_for("id:matching-receipts >> text:/Submitted · USD 47.50/")
        .unwrap();
    app.wait_for("id:matching-receipts >> text:/Team lunch/")
        .unwrap();
    app.press("role:button[Next matching receipt]").unwrap();
    app.wait_for("id:matching-receipts >> text:/Train receipt/")
        .unwrap();
    app.clear("label:Receipt number").unwrap();
    app.type_text("label:Receipt number", "TX-123").unwrap();
    app.wait_for_gone("id:matching-receipts", GONE).unwrap();
    app.clear("label:Receipt number").unwrap();
    app.type_text("label:Receipt number", "tx -12").unwrap();
    app.wait_for(review).unwrap();
    assert_eq!(
        app.screen().input_text("label:Note").unwrap(),
        Some("Pending approval")
    );
    app.press_key("escape").unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    let db = SqliteStorage::open(&path).unwrap();
    assert_eq!(
        db.message_record(current.message.id).unwrap(),
        Some(current.record)
    );
}

#[test]
fn restoring_ignored_receipts_reviews_duplicates_and_rechecks_changes_outside_the_selection() {
    use fluxmail_proto::{ExpenseStatus, MessageRecord};
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let path = dir.path().join("fluxmail.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let mut selected = waiting_tasks(&db);
    for row in &mut selected {
        row.record.expense.as_mut().unwrap().status = ExpenseStatus::Ignored;
        db.set_message_record(row.message.id, &row.record).unwrap();
    }
    let first = selected.first().unwrap();
    let other = db
        .insert_messages(
            first.message.mailbox,
            vec![message(3, "Already reimbursed")],
        )
        .unwrap()
        .added
        .remove(0)
        .id;
    let mut paid = MessageRecord {
        expense: first.record.expense.clone(),
        ..Default::default()
    };
    let expense = paid.expense.as_mut().unwrap();
    expense.status = ExpenseStatus::Reimbursed;
    expense.hundredths = Some(9900);
    expense.number = "tx - 12".to_owned();
    db.set_message_record(other, &paid).unwrap();
    drop(db);

    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:Already reimbursed")
        .unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Ignored]").unwrap();
    let warning = "id:organizer-rows >> text:/Same number on 1 other receipt/";
    app.wait_for(warning).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for("text:/USD 45.00/").unwrap();
    app.answer_dialogs_myself();
    let review = |app: &mut Headless, count| {
        app.press("label:Update selected receipt status").unwrap();
        app.press("role:menuitem[Submitted]").unwrap();
        app.wait_until("review before restoring", GONE, |s| {
            s.dialogs().len() == count
        })
        .unwrap();
        assert_eq!(
            app.pending_dialog().unwrap().title.as_deref(),
            Some("Mark 2 receipts as “Submitted”?")
        );
        app.pending_dialog().unwrap().message.clone().unwrap()
    };
    let notice = review(&mut app, 1);
    assert!(notice.contains("Repeated numbers: 1 included in totals"));
    assert!(notice.contains("Same number outside selection · 1 excluded"));
    assert!(notice.contains("USD 45.00") && !notice.contains("99.00"));
    let mut db = SqliteStorage::open(&path).unwrap();
    paid.expense.as_mut().unwrap().number = "TX-13".to_owned();
    db.set_message_record(other, &paid).unwrap();
    app.answer_dialog(DialogAnswer::Press("Update status".to_owned()))
        .unwrap();
    app.wait_for("text:/Receipts or matching numbers changed/")
        .unwrap();
    app.wait_for_gone(warning, GONE).unwrap();
    for row in &selected {
        assert_eq!(
            db.message_record(row.message.id).unwrap().as_ref(),
            Some(&row.record)
        );
    }
    let refreshed = review(&mut app, 2);
    assert!(refreshed.contains("Repeated numbers: 1 included in totals"));
    assert!(!refreshed.contains("Same number outside selection"));
    app.answer_dialog(DialogAnswer::Press("Update status".to_owned()))
        .unwrap();
    app.wait_for("Receipt records updated: 2.").unwrap();
    for mut row in selected {
        row.record.expense.as_mut().unwrap().status = ExpenseStatus::Submitted;
        assert_eq!(db.message_record(row.message.id).unwrap(), Some(row.record));
    }
    assert_eq!(db.message_record(other).unwrap(), Some(paid));
}

#[test]
fn a_matching_receipt_outside_the_export_prompts_once_and_stale_data_is_blocked() {
    let dir = tempdir().unwrap();
    seed_receipt(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    let select = "id:organizer-rows >> label:Select Hotel receipt";
    app.wait_for(select).unwrap();
    app.press(select).unwrap();
    app.wait_for("text:/Same number outside selection · 1 excluded/")
        .unwrap();
    let report = dir.path().join("selected.csv");
    app.answer_dialogs_myself();
    app.on_save_dialog(Some(report.clone())).unwrap();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_until("review other months", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    let warning = app.pending_dialog().unwrap();
    assert_eq!(
        warning.title.as_deref(),
        Some("Other receipts use these numbers. Export only the selection?")
    );
    assert!(warning.message.as_deref().unwrap().contains("USD 22.50"));
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    row.record.expense.as_mut().unwrap().hundredths = Some(1050);
    db.set_message_record(row.message.id, &row.record).unwrap();
    app.answer_dialog(DialogAnswer::Press("Export anyway".to_owned()))
        .unwrap();
    app.wait_for("text:/Receipts or matching numbers changed/")
        .unwrap();
    assert!(!report.exists());
    app.wait_for("id:organizer-rows >> text:/USD 10.50/")
        .unwrap();
    app.on_save_dialog(Some(report.clone())).unwrap();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_until("confirm refreshed amount", GONE, |s| s.dialogs().len() == 2)
        .unwrap();
    assert!(
        app.pending_dialog()
            .unwrap()
            .message
            .as_deref()
            .unwrap()
            .contains("USD 10.50")
    );
    app.answer_dialog(DialogAnswer::Press("Export anyway".to_owned()))
        .unwrap();
    app.wait_for("Exported 1 receipt row.").unwrap();
    let csv = std::fs::read_to_string(report).unwrap();
    assert!(csv.contains("Hotel receipt") && csv.contains("USD,10.50"));
    assert!(!csv.contains("Train receipt") && !csv.contains("22.50"));
}

fn lists_by_status(data: &Path) {
    use fluxmail_proto::UnsubscribeHint;
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let owner = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, owner, "INBOX", MailboxRole::Inbox);
    for (id, title, list, method) in [
        (
            1,
            "Past issue",
            "travel.example.org",
            UnsubscribeHint::OneClick,
        ),
        (
            2,
            "Last bulletin",
            "maps.example.org",
            UnsubscribeHint::OneClick,
        ),
        (
            3,
            "New issue",
            "travel.example.org",
            UnsubscribeHint::OneClick,
        ),
        (4, "Camping", "hiking.example.org", UnsubscribeHint::Web),
        (
            5,
            "Daily highlights",
            "news.example.org",
            UnsubscribeHint::OneClick,
        ),
    ] {
        let saved = db
            .insert_messages(
                inbox,
                vec![NewMessage {
                    list_id: Some(list.to_owned()),
                    unsubscribe_hint: Some(method),
                    ..message(id, title)
                }],
            )
            .unwrap();
        if id <= 2 {
            db.record_unsubscribe(saved.added.first().unwrap().id, 1_700_000_002)
                .unwrap();
        }
    }
}

#[test]
fn subscription_filters_preserve_the_reviewed_selection_and_query_across_details() {
    let dir = tempdir().unwrap();
    lists_by_status(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Subscriptions]").unwrap();
    let filter = "role:button[Filter messages]";
    let travel = "id:organizer-rows >> text:travel.example.org";
    let news = "id:organizer-rows >> text:news.example.org";
    app.wait_for(news).unwrap();
    app.press(filter).unwrap();
    app.press("role:menuitemradio[Check one-click]").unwrap();
    app.wait_for_gone(travel, GONE).unwrap();
    app.wait_for(news).unwrap();
    let term = "label:Search this list";
    app.type_text(term, "news").unwrap();
    app.submit(term).unwrap();
    app.wait_for(news).unwrap();
    app.press("label:Select news.example.org").unwrap();
    app.wait_for("1 selected on page").unwrap();
    app.press(news).unwrap();
    app.wait_for("id:organizer-rows >> text:Daily highlights")
        .unwrap();
    assert!(!app.screen().matches(filter).unwrap());
    app.press_key("escape").unwrap();
    app.wait_for(news).unwrap();
    app.wait_for("1 selected on page").unwrap();
    assert_eq!(app.screen().input_text(term).unwrap(), Some("news"));
    app.clear(term).unwrap();
    app.submit(term).unwrap();
    app.press(filter).unwrap();
    app.press("role:menuitemradio[Mail after request]").unwrap();
    app.wait_for(travel).unwrap();
    app.wait_for_gone(news, GONE).unwrap();
    assert!(
        !app.screen()
            .enabled("label:Select travel.example.org")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("label:Select maps.example.org")
            .unwrap()
    );
    assert!(app.screen().dialogs().is_empty());
}

#[test]
fn a_phone_can_review_manual_lists_without_sending_a_request() {
    let dir = tempdir().unwrap();
    lists_by_status(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Subscriptions]").unwrap();
    let filter = "role:button[Filter messages]";
    let manual = "id:organizer-rows >> text:hiking.example.org";
    app.wait_for(manual).unwrap();
    app.press(filter).unwrap();
    app.press("role:menuitemradio[Review manually]").unwrap();
    app.wait_for_gone("label:Select news.example.org", GONE)
        .unwrap();
    app.wait_for(manual).unwrap();
    for id in [filter, manual] {
        let layout = app.screen().layout(id).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped);
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
    }
    app.press(manual).unwrap();
    app.wait_for("id:organizer-rows >> text:Camping").unwrap();
    app.back().unwrap();
    app.wait_for(manual).unwrap();
    assert!(
        !app.screen()
            .matches("label:Select news.example.org")
            .unwrap()
    );
    assert!(app.screen().dialogs().is_empty());
}

fn same_number_invoices(dir: &Path, with_another_mail: bool) {
    use fluxmail_proto::ExpenseStatus;
    seed_receipt(dir);
    {
        let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
        let mut train = waiting_tasks(&db)
            .into_iter()
            .find(|row| row.message.subject == "Train receipt")
            .unwrap();
        let receipt = train.record.expense.as_mut().unwrap();
        let mut paid = receipt.standalone();
        paid.hundredths = Some(20000);
        paid.number = "tX-\u{3000}12".to_owned();
        paid.note = "Already paid".to_owned();
        paid.status = ExpenseStatus::Reimbursed;
        let mut ignored = receipt.standalone();
        ignored.note = "Ignored duplicate".to_owned();
        ignored.status = ExpenseStatus::Ignored;
        let mut unrelated = receipt.standalone();
        unrelated.number = "TX-123".to_owned();
        unrelated.note = "Other bill".to_owned();
        receipt.additional = vec![unrelated, paid, ignored];
        db.set_message_record(train.message.id, &train.record)
            .unwrap();
        if with_another_mail {
            let mut letter = message(3, "Bus receipt");
            letter.date = 1_600_000_000;
            let id = db
                .insert_messages(train.message.mailbox, vec![letter])
                .unwrap()
                .added
                .first()
                .unwrap()
                .id;
            db.set_message_record(
                id,
                &fluxmail_proto::MessageRecord {
                    expense: train
                        .record
                        .expense
                        .as_ref()
                        .map(fluxmail_proto::Expense::standalone),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
}

#[test]
fn review_probe_all_invoice_lines_with_same_number_are_discoverable() {
    let dir = tempdir().unwrap();
    same_number_invoices(dir.path(), false);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:/Same number on 2 others/")
        .unwrap();
    app.press("id:organizer-rows >> text:Hotel receipt")
        .unwrap();
    app.wait_for(SAVE).unwrap();
    let two = "role:button[Review matching receipts (2)]";
    app.wait_for(two).unwrap();
    app.press(two).unwrap();
    app.wait_for("id:matching-receipts >> text:/Train receipt/")
        .unwrap();
    app.wait_for("id:matching-receipts >> text:/To submit · USD 22.50/")
        .unwrap();
    let paid = "id:matching-receipts >> text:/Already paid/";
    let next = "role:button[Next matching receipt]";
    app.press(next).unwrap();
    app.wait_for(paid).unwrap();
    app.wait_for("id:matching-receipts >> text:/Reimbursed · USD 200.00/")
        .unwrap();
    assert!(!app.screen().enabled(next).unwrap());
    assert!(
        !app.screen()
            .matches("id:matching-receipts >> text:/Ignored duplicate/")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:matching-receipts >> text:/Other bill/")
            .unwrap()
    );
}

#[test]
fn phone_matching_invoices_page_within_a_mail_and_back_across_messages() {
    let dir = tempdir().unwrap();
    same_number_invoices(dir.path(), true);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    let hotel = "id:organizer-rows >> text:Hotel receipt";
    app.wait_for(hotel).unwrap();
    app.press(hotel).unwrap();
    let review = "role:button[Review matching receipts (3)]";
    app.wait_for(review).unwrap();
    app.press(review).unwrap();
    let next = "role:button[Next matching receipt]";
    let prev = "role:button[Previous matching receipt]";
    let paid = "id:matching-receipts >> text:/Already paid/";
    app.wait_for("id:matching-receipts >> text:/Train receipt/")
        .unwrap();
    app.press(next).unwrap();
    app.wait_for(paid).unwrap();
    app.press(next).unwrap();
    app.wait_for("id:matching-receipts >> text:/Bus receipt/")
        .unwrap();
    assert!(!app.screen().enabled(next).unwrap());
    app.press(prev).unwrap();
    app.wait_for(paid).unwrap();
    app.press(prev).unwrap();
    app.wait_for("id:matching-receipts >> text:/Train receipt/")
        .unwrap();
    assert!(!app.screen().matches(paid).unwrap());
    assert!(!app.screen().enabled(prev).unwrap());
}
