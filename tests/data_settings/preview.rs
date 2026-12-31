use super::*;

const REVIEW: &str = "role:button[Browse mbox or EML…]";
const DIALOG: &str = "id:preview-mail-dialog";
const FIRST: &str = "label:Select mail 1, First";
const PERSON: &str = "label:Sender, recipient or Cc";
const CHECK: &str = "id:preview-mail-all";
const SUBMIT: &str = "role:button[Import selected]";
const MESSAGES: &str = "From vendor@example.org Tue Nov 14 22:13:20 2023\n\
Status: RO\nFrom: Supplier <vendor@example.org>\nTo: Ada <ada@example.org>\n\
Subject: First\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n\nFirst body\n\n\
From vendor@example.org Tue Nov 14 22:14:20 2023\nthis is an example in the body\n\n\
From second@example.org Tue Nov 14 22:14:20 2023\n\
From: Second <second@example.org>\nTo: Ada <ada@example.org>\n\
Subject: Second\nDate: Tue, 14 Nov 2023 22:14:20 +0000\n\nSecond body\n";

#[test]
fn local_archive_people_and_dates_can_be_checked_before_importing_only_the_selection() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let archive = write(files.path(), "old file", MESSAGES);
    let eml = write(
        files.path(),
        "one.eml",
        "From: alice@example.org\r\nCc: Office <finance@example.org>\r\nSubject: Third\r\n\r\nPrivate body.\r\n",
    );
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![archive.clone(), eml.clone()])
        .unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(FIRST).unwrap();
    app.wait_for("3 of 3").unwrap();
    assert!(!app.screen().enabled(SUBMIT).unwrap());
    assert!(!app.shows("Private body."));
    app.type_text(PERSON, "SUPPLIER").unwrap();
    app.wait_for("1 of 3").unwrap();
    app.press(CHECK).unwrap();
    app.clear(PERSON).unwrap();
    app.type_text(PERSON, "finance@example.org").unwrap();
    app.wait_for("text:/Selected 1 .*Hidden 1/").unwrap();
    app.press("id:preview-mail-dialog >> role:button[Date, Any date]")
        .unwrap();
    app.press("role:menuitemradio[Last 7 days]").unwrap();
    app.wait_for("0 of 3").unwrap();
    app.press("id:preview-mail-dialog >> role:button[Date, Last 7 days]")
        .unwrap();
    app.press("role:menuitemradio[Any date]").unwrap();
    app.wait_for("1 of 3").unwrap();
    app.press(CHECK).unwrap();
    app.wait_for("text:/Selected 2 .*Hidden 1/").unwrap();
    assert!(subjects(dir.path(), folders.trash).is_empty());
    app.on_dialog(|prompt| {
        let hint = prompt.message.as_deref().unwrap();
        assert!(
            hint.contains(ADA)
                && hint.contains("Trash")
                && hint.contains("Nothing will be uploaded")
        );
        assert!(hint.contains("hides 1"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(SUBMIT).unwrap();
    app.wait_for("text:/Selected 2 .*Hidden 1/").unwrap();
    assert!(subjects(dir.path(), folders.trash).is_empty());
    app.on_dialog(|_| DialogAnswer::Press("Import selected".to_owned()));
    app.press(SUBMIT).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert_eq!(subjects(dir.path(), folders.trash), ["First", "Third"]);
    let rows = storage(dir.path())
        .messages(MessageScope::Mailbox(folders.trash), None, 10)
        .unwrap();
    assert!(rows.iter().any(|m| m.subject == "First" && m.flags.seen));
    assert!(archive.exists() && eml.exists());
}

#[test]
fn a_changed_selected_archive_never_falls_back_to_the_entire_file() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let archive = write(files.path(), "old.mbox", MESSAGES);
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![archive.clone()]).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(FIRST).unwrap();
    app.press(FIRST).unwrap();
    fs::write(&archive, MESSAGES.replace("First body", "Other body")).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Import selected".to_owned()));
    app.press(SUBMIT).unwrap();
    wait_for(
        &mut app,
        "The chosen file changed or is unavailable. No mail was imported. Review the file again.",
    );
    assert!(subjects(dir.path(), folders.trash).is_empty());
    assert!(!app.screen().matches(RETRY_FILES).unwrap());
}

#[test]
fn an_append_after_preview_cannot_import_a_partial_message_or_the_earlier_selection() {
    use std::io::Write as _;

    for (name, original) in [
        (
            "last.eml",
            "From: sender@example.org\r\nSubject: Last\r\n\r\nSome body.",
        ),
        ("last.mbox", MESSAGES),
    ] {
        let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
        let folders = seed(dir.path());
        let prior = write(
            files.path(),
            "other.eml",
            "From: vendor@example.org\nSubject: Earlier\n\nFirst body.\n",
        );
        let growing = write(files.path(), name, original);
        let mut app = open(dir.path());
        choose_folder(&mut app, "Trash");
        app.on_open_dialog(vec![prior, growing.clone()]).unwrap();
        app.press(REVIEW).unwrap();
        app.wait_for("label:Select mail 1, Earlier").unwrap();
        app.press(CHECK).unwrap();
        // The previously reviewed prefix, including every header, is
        // unchanged. Only the rest of the last message has arrived.
        fs::OpenOptions::new()
            .append(true)
            .open(&growing)
            .unwrap()
            .write_all(b"\nThe rest of the attachment.\n")
            .unwrap();
        app.on_dialog(|_| DialogAnswer::Press("Import selected".to_owned()));
        app.press(SUBMIT).unwrap();
        wait_for(
            &mut app,
            "The chosen file changed or is unavailable. No mail was imported. Review the file again.",
        );
        assert!(subjects(dir.path(), folders.trash).is_empty(), "{name}");
        assert!(!app.screen().matches(RETRY_FILES).unwrap());
    }
}

#[test]
fn an_unselected_file_can_change_without_blocking_the_reviewed_archive() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let archive = write(files.path(), "old.mbox", MESSAGES);
    let unused = write(
        files.path(),
        "other.eml",
        "From: other@example.org\nSubject: Unselected\n\nAn unrelated note.\n",
    );
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![archive, unused.clone()]).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(FIRST).unwrap();
    app.press(FIRST).unwrap();
    fs::write(unused, "This unrelated file has changed.").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Import selected".to_owned()));
    app.press(SUBMIT).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    assert_eq!(subjects(dir.path(), folders.trash), ["First"]);
}

#[test]
fn a_phone_cancels_a_local_archive_review_and_releases_the_picker_copy() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let archive = write(files.path(), "old.mbox", MESSAGES);
    let (mut app, _) = open_phone(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![archive.clone()]).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(FIRST).unwrap();
    app.set_viewport(Size::new(px(360.0), px(640.0))).unwrap();
    app.press(FIRST).unwrap();
    app.wait_for("text:/Selected 1 .*Hidden 0/").unwrap();
    app.back().unwrap();
    app.wait_for_gone(DIALOG, TIMEOUT).unwrap();
    assert!(subjects(dir.path(), folders.trash).is_empty());
    assert!(!archive.exists());
}

#[test]
fn reusing_archive_rows_keeps_the_selected_message_while_filtering() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let messages = (1..=60)
        .map(|i| format!(
            "From vendor@example.org Tue Nov 14 22:13:20 2023\nFrom: vendor{i}@example.org\nSubject: Bill {i}\n\nBody {i}\n\n"
        ))
        .collect::<String>();
    let archive = write(files.path(), "large.mbox", &messages);
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![archive]).unwrap();
    app.press(REVIEW).unwrap();
    let first = "label:Select mail 1, Bill 1";
    let last = "label:Select mail 60, Bill 60";
    app.wait_for(first).unwrap();
    app.scroll(first, px(10_000.0)).unwrap();
    app.wait_for(last).unwrap();
    app.press(last).unwrap();
    app.type_text(PERSON, "vendor1@").unwrap();
    app.wait_for("text:/Selected 1 .*Hidden 1/").unwrap();
    app.wait_for(first).unwrap();
    app.clear(PERSON).unwrap();
    app.wait_for("60 of 60").unwrap();
    app.wait_for("text:/Selected 1 .*Hidden 0/").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Import selected".to_owned()));
    app.press(SUBMIT).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    assert_eq!(subjects(dir.path(), folders.trash), ["Bill 60"]);
}
