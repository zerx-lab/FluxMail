//! Exercise the same JSON shape a second computer receives, against real
//! device storage and the account's current local mailbox identity.
use super::*;
use serde_json::{Value, json};

const PASTE: &str = "role:button[Paste views…]";
const OPEN: &str = "role:button[Import views…]";
const EXPORT_VIEWS: &str = "role:button[Export views…]";
const COPY: &str = "role:button[Copy views…]";
const REVIEW: &str = "id:views-dialog";
const APPLY: &str = "role:button[Import views]";
const ACCOUNT: &str = "role:menuitem[ada@example.org]";
const VIEW: &str = "label:Select Task view · Ship";
const FILTER: &str = "label:Select Attachment filter · Suppliers";

fn archive(project: &str) -> Value {
    json!({
        "fluxmail_views": 1,
        "target": {"mailbox":{"address":ADA,"delegate":null}},
        "tasks": [{"name":"Ship","filters": {
            "period":"open_steps","project":project,"person":"Robin","owner":"Ada","text":"Contract"
        }}],
        "attachments":[{"name":"Suppliers","filters":{
            "query":"from:vendor@example.org","kind":"document","direction":"received",
            "period":"week","sort":"largest","recent":false
        }}]
    })
}

fn on_desktop(dir: &Path) -> Headless {
    let mut app = open(dir);
    // A passwordless account reports its initial sync error over the
    // last row of data settings. Acknowledge it as on the phone.
    app.wait_for(DISMISS_NOTIFICATION).unwrap();
    app.press(DISMISS_NOTIFICATION).unwrap();
    app
}

fn paste(app: &mut Headless, data: &Value) {
    app.set_clipboard(Some(data.to_string()));
    app.press(PASTE).unwrap();
}

fn pick_account(app: &mut Headless, trigger: &str) {
    // Both the recovery and export menus contain the same address. Wait
    // for the old popup to leave before identifying the new menu item.
    app.wait_for_gone(ACCOUNT, TIMEOUT).unwrap();
    app.press(trigger).unwrap();
    app.wait_until("one account menu is active", TIMEOUT, |s| {
        matches!(s.press_target(ACCOUNT), Ok(Some(_)))
    })
    .unwrap();
    app.press(ACCOUNT).unwrap();
}

fn choose_export(app: &mut Headless, phone: bool) {
    pick_account(app, if phone { COPY } else { EXPORT_VIEWS });
    app.wait_for(REVIEW).unwrap();
}

fn apply(app: &mut Headless) {
    app.on_dialog(|prompt| {
        assert!(prompt.title.as_deref().unwrap().contains(ADA));
        DialogAnswer::Press("Import views".to_owned())
    });
    app.press(APPLY).unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
}

#[test]
fn views_keep_relative_dates_and_recheck_same_name_replacements_after_restart() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let original = archive("Fall");
    let next = archive("Spring");
    let path = write(files.path(), "views.json", &original.to_string());
    let mut app = on_desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.scroll(OPEN, px(5000.0)).unwrap();
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(VIEW).unwrap();
    app.wait_for("Selected 2 of 2").unwrap();
    app.wait_for("text:/Open actions .* Action owner .* Ada/")
        .unwrap();
    // Replacing the source file while reviewing must not change this import.
    fs::write(&path, next.to_string()).unwrap();
    apply(&mut app);
    drop(app);
    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    paste(&mut app, &next);
    app.wait_for("Selected 0 of 2").unwrap();
    assert!(!app.screen().enabled(APPLY).unwrap());
    assert!(!app.screen().enabled(FILTER).unwrap());
    app.on_dialog(|prompt| {
        let message = prompt.message.as_deref().unwrap();
        assert!(message.contains("Fall") && message.contains("Spring"));
        DialogAnswer::Press("Cancel".into())
    });
    app.press(VIEW).unwrap();
    app.wait_until("return from comparison", TIMEOUT, |s| {
        s.enabled(VIEW) == Ok(true)
    })
    .unwrap();
    assert!(!app.screen().enabled(APPLY).unwrap());
    app.on_dialog(|_| DialogAnswer::Press("Select replacement".into()));
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    apply(&mut app);
    choose_export(&mut app, false);
    app.on_dialog(|prompt| {
        assert!(prompt.message.as_deref().unwrap().contains("unencrypted"));
        DialogAnswer::Press("Save views".to_owned())
    });
    let export = files.path().join("checked.json");
    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("role:button[Save views]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    let resulting: Value = serde_json::from_slice(&fs::read(export).unwrap()).unwrap();
    assert_eq!(resulting, next);
}

#[test]
fn attachment_replacement_distinguishes_the_recent_switch_from_literal_search_words() {
    for (original, replacement) in [("Recent", ""), ("Orbit · Recent", "Orbit")] {
        let dir = tempdir().unwrap();
        seed(dir.path());
        let mut old = archive("Orbit");
        old["tasks"] = json!([]);
        old["attachments"][0]["filters"]["query"] = json!(original);
        let mut new = old.clone();
        new["attachments"][0]["filters"]["query"] = json!(replacement);
        new["attachments"][0]["filters"]["recent"] = json!(true);

        let mut app = on_desktop(dir.path());
        app.wait_for(PASTE).unwrap();
        app.scroll(PASTE, px(5000.0)).unwrap();
        paste(&mut app, &old);
        app.wait_for(FILTER).unwrap();
        apply(&mut app);
        paste(&mut app, &new);
        app.wait_for("Selected 0 of 1").unwrap();
        app.on_dialog(move |prompt| {
            let detail = prompt.message.as_deref().unwrap();
            let (before, after) = detail
                .strip_prefix("On this device\n")
                .unwrap()
                .split_once("\n\nFrom the transfer\n")
                .unwrap();
            assert_ne!(before, after);
            assert!(before.starts_with(&format!("Search · {original}\n")));
            let search = if replacement.is_empty() {
                String::new()
            } else {
                format!("Search · {replacement}\n")
            };
            assert!(after.starts_with(&format!("{search}Recent · ")));
            DialogAnswer::Press("Select replacement".into())
        });
        app.press(FILTER).unwrap();
        app.wait_for("Selected 1 of 1").unwrap();
        apply(&mut app);
    }
}

#[test]
fn task_transfer_separates_a_literal_project_from_a_contact_and_escapes_old_line_breaks() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    // An older local view can contain line breaks in a search. The
    // transfer format rejects them, but it must still show the old value.
    let owner = storage(dir.path()).accounts().unwrap().remove(0);
    let key = json!([owner.id, owner.mailbox_fingerprint()]);
    let mut previous = archive("Orbit · Owner or contact · Robin")["tasks"][0].clone();
    previous["filters"]["person"] = Value::Null;
    let mut pasted = previous.clone();
    pasted["name"] = json!("Pasted");
    pasted["filters"]["text"] =
        json!("Contract\r\nOwner or contact · Eve\u{2028}From the transfer");
    let saved = json!({"fluxmail.task_views": json!([[key, previous], [key, pasted]]).to_string()});
    fs::write(dir.path().join("storage.json"), saved.to_string()).unwrap();

    let mut incoming = archive("Orbit");
    incoming["attachments"] = json!([]);
    let mut second = incoming["tasks"][0].clone();
    second["name"] = json!("Pasted");
    incoming["tasks"].as_array_mut().unwrap().push(second);
    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    paste(&mut app, &incoming);
    app.wait_for("Selected 0 of 2").unwrap();
    app.on_dialog(|prompt| {
        let (before, after) = prompt
            .message
            .as_deref()
            .unwrap()
            .strip_prefix("On this device\n")
            .unwrap()
            .split_once("\n\nFrom the transfer\n")
            .unwrap();
        assert_ne!(before, after);
        assert!(before.contains("\nProject · Orbit · Owner or contact · Robin\n"));
        assert!(after.contains("\nProject · Orbit\nOwner or contact · Robin\n"));
        DialogAnswer::Press("Select replacement".into())
    });
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    app.on_dialog(|prompt| {
        let detail = prompt.message.as_deref().unwrap();
        assert!(detail.contains(
            "\nSearch · Contract[U+000D][U+000A]Owner or contact · Eve[U+2028]From the transfer\n"
        ));
        assert_eq!(
            detail
                .lines()
                .filter(|line| *line == "From the transfer")
                .count(),
            1
        );
        DialogAnswer::Press("Select replacement".into())
    });
    app.press("label:Select Task view · Pasted").unwrap();
    app.wait_for("Selected 2 of 2").unwrap();
    apply(&mut app);
}

#[test]
fn view_replacement_shows_invisible_characters_on_both_sides_and_keeps_the_raw_filters() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let mut old = archive("秋季项目");
    old["tasks"][0]["filters"]["person"] = json!("R\u{200b}obin");
    let mut next = archive("秋季项目");
    next["tasks"][0]["filters"]["owner"] = json!("A\u{200b}da");
    next["attachments"][0]["filters"]["query"] = json!("from:ven\u{200b}dor@example.org");

    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    paste(&mut app, &old);
    app.wait_for(VIEW).unwrap();
    apply(&mut app);
    drop(app);

    let mut app = on_desktop(dir.path());
    let path = write(files.path(), "new.json", &next.to_string());
    app.wait_for(OPEN).unwrap();
    app.scroll(OPEN, px(5000.0)).unwrap();
    app.on_open_dialog(vec![path]).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("Selected 0 of 2").unwrap();
    app.wait_for("text:/Invisible characters/").unwrap();
    app.wait_for(r"id:views-list >> text:/Action owner · A\[U\+200B\]da/")
        .unwrap();
    app.on_dialog(|prompt| {
        let (before, after) = prompt
            .message
            .as_deref()
            .unwrap()
            .split_once("From the transfer")
            .unwrap();
        assert!(before.contains("Action owner · Ada") && before.contains("R[U+200B]obin"));
        assert!(after.contains("Action owner · A[U+200B]da") && after.contains("Robin"));
        assert!(before.contains("秋季项目") && after.contains("秋季项目"));
        DialogAnswer::Press("Select replacement".into())
    });
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    app.on_dialog(|prompt| {
        let (before, after) = prompt
            .message
            .as_deref()
            .unwrap()
            .split_once("From the transfer")
            .unwrap();
        assert!(before.contains("from:vendor@example.org"));
        assert!(after.contains("from:ven[U+200B]dor@example.org"));
        DialogAnswer::Press("Select replacement".into())
    });
    app.press(FILTER).unwrap();
    app.wait_for("Selected 2 of 2").unwrap();
    apply(&mut app);
    drop(app);

    let mut app = on_desktop(dir.path());
    app.wait_for(EXPORT_VIEWS).unwrap();
    app.scroll(EXPORT_VIEWS, px(5000.0)).unwrap();
    choose_export(&mut app, false);
    app.on_dialog(|_| DialogAnswer::Press("Save views".into()));
    let export = files.path().join("confirmed.json");
    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("role:button[Save views]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(export).unwrap()).unwrap();
    assert_eq!(saved, next);
}

#[test]
fn phone_view_names_distinguish_zero_width_from_plain_text_without_rewriting_the_transfer() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let (mut app, _) = open_phone(dir.path());
    app.set_viewport(Size::new(px(360.0), px(640.0))).unwrap();
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    let mut data = archive("发布");
    let mut second = data["tasks"][0].clone();
    second["name"] = json!("S\u{200B}hip");
    second["filters"]["text"] = json!("می\u{200C}روم");
    data["tasks"].as_array_mut().unwrap().push(second);
    data["attachments"] = json!([]);
    paste(&mut app, &data);
    app.wait_for("Selected 2 of 2").unwrap();
    let marked = "label:Select Task view · S[U+200B]hip";
    app.wait_for(VIEW).unwrap();
    app.wait_for(marked).unwrap();
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    apply(&mut app);
    choose_export(&mut app, true);
    app.wait_for(marked).unwrap();
    assert!(!app.screen().matches(VIEW).unwrap());
    app.on_dialog(|_| DialogAnswer::Press("Copy views".into()));
    app.press("role:button[Copy views]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    let result: Value = serde_json::from_str(app.screen().clipboard().unwrap()).unwrap();
    data["tasks"].as_array_mut().unwrap().remove(0);
    assert_eq!(result, data);
}

#[test]
fn phone_copies_only_chosen_views_and_leaves_the_clipboard_untouched_until_confirmed() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let (mut app, _) = open_phone(dir.path());
    app.set_viewport(Size::new(px(360.0), px(640.0))).unwrap();
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    let data = archive("Autumn");
    paste(&mut app, &data);
    app.wait_for(VIEW).unwrap();
    apply(&mut app);
    app.set_clipboard(Some("Private clipboard".into()));
    choose_export(&mut app, true);
    app.wait_for(VIEW).unwrap();
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    let copy = "role:button[Copy views]";
    app.on_dialog(|prompt| {
        assert!(prompt.message.as_deref().unwrap().contains("clipboard"));
        DialogAnswer::Press("Cancel".into())
    });
    app.press(copy).unwrap();
    app.wait_until("copy dialog closed", TIMEOUT, |s| {
        s.enabled(copy) == Ok(true)
    })
    .unwrap();
    assert_eq!(app.screen().clipboard(), Some("Private clipboard"));
    app.on_dialog(|_| DialogAnswer::Press("Copy views".into()));
    app.press(copy).unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    let text = app.screen().clipboard().unwrap();
    let result: Value = serde_json::from_str(text).unwrap();
    assert!(!text.contains("Autumn") && !text.contains("Robin"));
    let mut expected = data;
    expected["tasks"] = json!([]);
    assert_eq!(result, expected);
}

#[test]
fn view_import_refuses_other_mailboxes_unknown_criteria_and_mixed_global_tasks() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    for target in [
        json!({"mailbox":{"address":GRACE,"delegate":null}}),
        json!({"mailbox":{"address":ADA,"delegate":{"graph":GRACE}}}),
        json!({"mailbox":{"address":ADA,"delegate":{"jmap":"team"}}}),
    ] {
        let mut data = archive("Confidential");
        data["target"] = target;
        paste(&mut app, &data);
        app.wait_for("text:/No unique matching mailbox/").unwrap();
        assert!(!app.screen().matches(REVIEW).unwrap());
    }
    let mut unknown = archive("Confidential");
    unknown["tasks"][0]["filters"]["hidden_limit"] = json!("private");
    let mut mixed = archive("Confidential");
    mixed["target"] = json!("all_attachments");
    let mut duplicate = archive("Confidential");
    duplicate["tasks"] = json!([duplicate["tasks"][0], duplicate["tasks"][0]]);
    let mut unsupported = archive("Confidential");
    unsupported["attachments"][0]["name"] = json!("A\u{2066}B\u{2069}");
    for data in [unknown, mixed, duplicate, unsupported] {
        paste(&mut app, &data);
        app.wait_for("text:/Choose a valid FluxMail views/")
            .unwrap();
        assert!(!app.screen().matches(REVIEW).unwrap());
    }
    let mut overlong = archive("Confidential");
    overlong["tasks"][0]["filters"]["text"] = json!("合".repeat(513));
    paste(&mut app, &overlong);
    app.wait_for("text:/A task search is invalid/").unwrap();
    assert!(!app.screen().matches(REVIEW).unwrap());
    assert!(!app.shows("Confidential"));
    pick_account(&mut app, EXPORT_VIEWS);
    app.wait_for("text:/No saved views in this mailbox/")
        .unwrap();
}

#[test]
fn changing_the_actual_mailbox_during_confirmation_cannot_write_the_reviewed_views() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let id = storage(dir.path()).accounts().unwrap().first().unwrap().id;
    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    paste(&mut app, &archive("Private project"));
    app.wait_for(VIEW).unwrap();
    app.answer_dialogs_myself();
    app.press(APPLY).unwrap();
    app.wait_until("review views", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let mut db = storage(dir.path());
    let before = db.account(id).unwrap().unwrap().settings.unwrap();
    // The UI account cache is deliberately still pointing at the old
    // account. The final query must notice a switched server mailbox.
    db.set_account_settings(
        id,
        &ServerSettings::Graph(fluxmail_proto::GraphSettings {
            mailbox: Some(EmailAddress::parse(GRACE).unwrap()),
        }),
    )
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import views".into()))
        .unwrap();
    app.wait_for("id:views-dialog >> text:/The mailbox or its saved views changed/")
        .unwrap();
    db.set_account_settings(id, &before).unwrap();
    app.press("id:views-dialog >> role:button[Cancel]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    pick_account(&mut app, EXPORT_VIEWS);
    app.wait_for("text:/No saved views in this mailbox/")
        .unwrap();
}

#[test]
fn all_account_filters_are_a_separate_choice_and_long_lists_keep_their_identity() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = on_desktop(dir.path());
    app.wait_for(PASTE).unwrap();
    app.scroll(PASTE, px(5000.0)).unwrap();
    let mut global = archive("unused");
    global["tasks"] = json!([]);
    global["target"] = json!("all_attachments");
    global["attachments"] = json!(
        (1..=20)
            .map(|i| {
                let mut row = global["attachments"][0].clone();
                row["name"] = json!(format!("Group {i}"));
                row
            })
            .collect::<Vec<_>>()
    );
    paste(&mut app, &global);
    let first = "label:Select Attachment filter · Group 1";
    let last = "label:Select Attachment filter · Group 20";
    app.wait_for(first).unwrap();
    app.scroll(first, px(5000.0)).unwrap();
    app.wait_for(last).unwrap();
    app.press(last).unwrap();
    app.wait_for("Selected 19 of 20").unwrap();
    app.on_dialog(|prompt| {
        assert!(prompt.title.as_deref().unwrap().contains("all accounts"));
        DialogAnswer::Press("Import views".into())
    });
    app.press(APPLY).unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    pick_account(&mut app, EXPORT_VIEWS);
    app.wait_for("text:/No saved views in this mailbox/")
        .unwrap();
    app.press(EXPORT_VIEWS).unwrap();
    app.press("role:menuitem[Attachment filters for all accounts]")
        .unwrap();
    app.wait_for("Selected 19 of 19").unwrap();
    app.scroll(first, px(5000.0)).unwrap();
    app.wait_for("label:Select Attachment filter · Group 19")
        .unwrap();
    assert!(!app.screen().matches(last).unwrap());
}

fn seed_legacy_default(path: &Path) -> AccountId {
    seed(path);
    let mut db = storage(path);
    let id = db.accounts().unwrap().first().unwrap().id;
    let settings = ServerSettings::Jmap(fluxmail_proto::JmapSettings {
        session_url: "https://127.0.0.1:1/jmap".to_owned(),
        username: "office".to_owned(),
        auth: Auth::Password,
        account_id: None,
    });
    db.set_account_settings(id, &settings).unwrap();
    db.set_opened_mailbox(id, "https://127.0.0.1:1/jmap\noffice\noperations")
        .unwrap();
    let key = json!([id, db.account(id).unwrap().unwrap().mailbox_fingerprint()]);
    let views = archive("Private project");
    let previous = json!({
        "fluxmail.task_views": json!([[key, views["tasks"][0]]]).to_string(),
        "fluxmail.attachment_filters": json!([[{"Account":key}, views["attachments"][0]]]).to_string()
    });
    fs::write(path.join("storage.json"), previous.to_string()).unwrap();
    id
}

const EARLIER: &str = "role:button[Review earlier views…]";

fn earlier(app: &mut Headless) {
    app.wait_for(EARLIER).unwrap();
    app.scroll(EARLIER, px(5000.0)).unwrap();
    pick_account(app, EARLIER);
    app.wait_for(REVIEW).unwrap();
    app.wait_for("text:/ada@example.org · operations/").unwrap();
}

#[test]
fn views_from_an_unidentified_previous_default_are_recovered_only_by_explicit_selection() {
    let dir = tempdir().unwrap();
    seed_legacy_default(dir.path());
    let mut app = on_desktop(dir.path());
    app.wait_for(EARLIER).unwrap();
    app.scroll(EARLIER, px(5000.0)).unwrap();
    pick_account(&mut app, EXPORT_VIEWS);
    app.wait_for("text:/No saved views in this mailbox/")
        .unwrap();
    earlier(&mut app);
    app.wait_for("Selected 0 of 2").unwrap();
    assert!(!app.screen().enabled(APPLY).unwrap());
    app.press(VIEW).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    apply(&mut app);
    drop(app);
    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.wait_for(FILTER).unwrap();
    app.wait_for("Selected 0 of 1").unwrap();
    assert!(!app.screen().matches(VIEW).unwrap());
    app.press("id:views-dialog >> role:button[Cancel]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    choose_export(&mut app, false);
    app.wait_for(VIEW).unwrap();
    app.wait_for("Selected 1 of 1").unwrap();
    assert!(!app.screen().matches(FILTER).unwrap());
    assert!(app.screen().file_requests().is_empty());
}

#[test]
fn moving_earlier_filters_rechecks_the_actual_default_after_confirmation() {
    let dir = tempdir().unwrap();
    let id = seed_legacy_default(dir.path());
    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.press(FILTER).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    app.answer_dialogs_myself();
    app.press(APPLY).unwrap();
    app.wait_until("review earlier views", TIMEOUT, |s| !s.dialogs().is_empty())
        .unwrap();
    storage(dir.path())
        .set_opened_mailbox(id, "https://127.0.0.1:1/jmap\noffice\nchanged")
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Import views".into()))
        .unwrap();
    app.wait_for("id:views-dialog >> text:/The mailbox or its saved views changed/")
        .unwrap();
    drop(app);
    storage(dir.path())
        .set_opened_mailbox(id, "https://127.0.0.1:1/jmap\noffice\noperations")
        .unwrap();
    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.wait_for("Selected 0 of 2").unwrap();
}

// A legacy view unsupported by current transfer rules must remain exactly
// where it was. Its sibling from the same mailbox can still be recovered.
fn recover_supported_sibling(
    key: &str,
    from: &str,
    to: &str,
    reason: &str,
    skipped: &str,
    valid: &str,
) {
    let dir = tempdir().unwrap();
    seed_legacy_default(dir.path());
    let path = dir.path().join("storage.json");
    let read = || serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap();
    let mut root = read();
    let old = root[key].as_str().unwrap().replace(from, to);
    assert!(old.contains(to));
    root[key] = json!(old);
    fs::write(&path, root.to_string()).unwrap();

    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.wait_for("Selected 0 of 2").unwrap();
    app.wait_for(reason).unwrap();
    assert!(!app.screen().enabled(skipped).unwrap());
    assert!(!app.screen().enabled(APPLY).unwrap());
    app.press(valid).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    apply(&mut app);
    drop(app);
    assert_eq!(read()[key], old);

    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.wait_for("Selected 0 of 1").unwrap();
    app.wait_for(reason).unwrap();
    assert!(!app.screen().matches(valid).unwrap());
    assert!(!app.screen().enabled(skipped).unwrap());
    assert!(!app.screen().enabled(APPLY).unwrap());
    app.press("id:views-dialog >> role:button[Cancel]").unwrap();
    app.wait_for_gone(REVIEW, TIMEOUT).unwrap();
    choose_export(&mut app, false);
    app.wait_for("Selected 1 of 1").unwrap();
    app.wait_for(valid).unwrap();
    assert!(!app.screen().matches(skipped).unwrap());
}

#[test]
fn legacy_filter_name_and_query_show_distinct_characters_without_changing_the_stored_data() {
    let dir = tempdir().unwrap();
    seed_legacy_default(dir.path());
    let path = dir.path().join("storage.json");
    let read = || serde_json::from_str::<Value>(&fs::read_to_string(&path).unwrap()).unwrap();
    let mut root = read();
    let key = "fluxmail.attachment_filters";
    let mut old: Value = serde_json::from_str(root[key].as_str().unwrap()).unwrap();
    let name = "采购\u{200B}组";
    let query = "from:vendor\u{2060}@example.org";
    old[0][1]["name"] = json!(name);
    old[0][1]["filters"]["query"] = json!(query);
    root[key] = json!(old.to_string());
    fs::write(&path, root.to_string()).unwrap();

    let mut app = on_desktop(dir.path());
    earlier(&mut app);
    app.wait_for("Selected 0 of 2").unwrap();
    let filter = "label:Select Attachment filter · 采购[U+200B]组";
    app.wait_for(filter).unwrap();
    app.wait_for(r"id:views-list >> text:/from:vendor\[U\+2060\]@example.org/")
        .unwrap();
    app.press(filter).unwrap();
    app.wait_for("Selected 1 of 2").unwrap();
    apply(&mut app);
    drop(app);
    let saved: Value = serde_json::from_str(read()[key].as_str().unwrap()).unwrap();
    assert_eq!(saved[0][1], old[0][1]);
    assert_ne!(saved[0][0], old[0][0]);
    let mut app = on_desktop(dir.path());
    app.wait_for(EXPORT_VIEWS).unwrap();
    app.scroll(EXPORT_VIEWS, px(5000.0)).unwrap();
    choose_export(&mut app, false);
    app.wait_for("Selected 1 of 1").unwrap();
    app.wait_for(filter).unwrap();
}

#[test]
fn review_probe_one_old_filter_blocks_unrelated_tasks() {
    recover_supported_sibling(
        "fluxmail.attachment_filters",
        "Suppliers",
        "采购\u{2066}组\u{2069}",
        "Can’t transfer this view name.",
        "label:Select Attachment filter · 采购[U+2066]组[U+2069]",
        VIEW,
    );
}

#[test]
fn older_overlong_search_stays_in_place_when_recovering_an_attachment_filter() {
    recover_supported_sibling(
        "fluxmail.task_views",
        "Contract",
        &"合".repeat(513),
        "Can’t transfer these criteria.",
        VIEW,
        FILTER,
    );
}
