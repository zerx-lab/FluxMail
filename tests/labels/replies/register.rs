use super::*;
use fluxmail_proto::ReviewDecision;

fn press(app: &mut Headless, selector: &str) {
    app.wait_for(selector).unwrap();
    app.press(selector).unwrap();
}

fn start(app: &mut Headless, name: &str) {
    press(app, "role:button[New version]");
    app.wait_for("label:Version name").unwrap();
    app.type_text("label:Version name", name).unwrap();
    assert!(!app.screen().enabled("role:button[Save version]").unwrap());
    press(app, "label:Select reviewer lin@example.org");
    assert!(
        !app.screen()
            .matches("label:Select reviewer blind@example.org")
            .unwrap()
    );
    press(app, "role:button[Save version]");
    app.wait_for(&format!("text:/{name} · 1 reviewer · 1 pending/"))
        .unwrap();
}

#[test]
fn a_new_revision_requires_a_new_decision_and_keeps_the_old_mail_as_evidence() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    {
        let mut storage = db(dir.path());
        let thread = storage.summaries(&[id]).unwrap().first().unwrap().thread;
        let source = storage
            .thread(thread)
            .unwrap()
            .into_iter()
            .find(|message| message.subject == "Actual reply")
            .unwrap()
            .id;
        storage.set_message_body(source,format!("From: Lin <lin@example.org>\r\nMessage-ID: <response-3@example.org>\r\nIn-Reply-To: <{SENT_ID}>\r\nReferences: <{SENT_ID}>\r\nSubject: Actual reply\r\n\r\nApproved v2.\r\n").into_bytes(),"Approved v2.".into()).unwrap();
    }
    let mut app = desktop(dir.path());
    review(&mut app, false);
    press(&mut app, "role:button[Versions…]");
    start(&mut app, "V2");
    let edit = "role:button[Record decision for lin@example.org]";
    press(&mut app, edit);
    let save = "role:button[Save decision]";
    assert!(!app.screen().enabled(save).unwrap());
    press(&mut app, "role:radio[Approved]");
    assert!(!app.screen().enabled(save).unwrap());
    press(&mut app, "label:Supporting email, Choose a reply…");
    app.press_key("end").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:button[Open supporting email]").unwrap();
    press(&mut app, save);
    app.wait_for("text:/V2 · 1 reviewer · 0 pending/").unwrap();
    app.wait_for("role:button[Open supporting email]").unwrap();
    start(&mut app, "V3");
    press(&mut app, edit);
    app.wait_for("text:/No eligible reply yet/").unwrap();
    assert!(!app.screen().enabled(save).unwrap());
    press(&mut app, "role:button[Cancel]");
    press(&mut app, "label:Version, V3");
    press(&mut app, "role:menuitemradio[V2]");
    app.wait_for("Past versions are read-only.").unwrap();
    assert!(!app.screen().matches(edit).unwrap());
    let storage = db(dir.path());
    let task = storage.message_record(id).unwrap().unwrap().task.unwrap();
    assert_eq!(task.reviews.len(), 2);
    let v2 = task.reviews.first().unwrap();
    let v3 = task.reviews.last().unwrap();
    assert_eq!(
        v2.people.first().unwrap().decision,
        ReviewDecision::Approved
    );
    assert_eq!(v3.people.first().unwrap().decision, ReviewDecision::Pending);
    assert!(v3.people.first().unwrap().evidence.is_none());
    assert!(storage.outbox(None).unwrap().is_empty());
}

#[test]
fn phone_distinguishes_replies_from_approvals_and_keeps_both_actions_reachable() {
    let dir = tempdir().unwrap();
    let (_, id) = fixture_with(dir.path(), true, |_| {});
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    review(&mut app, true);
    press(&mut app, "role:button[Wait for…]");
    press(
        &mut app,
        "id:reply-audience >> label:Wait for kim@example.org",
    );
    press(&mut app, "role:button[Save reminder]");
    app.wait_for_gone("id:reply-audience", GONE).unwrap();
    press(&mut app, "role:button[Versions…]");
    start(&mut app, "Proposal 1");
    press(&mut app, "role:button[Record decision for lin@example.org]");
    app.wait_for("text:/No eligible reply yet/").unwrap();
    assert!(!app.screen().enabled("role:button[Save decision]").unwrap());
    let storage = db(dir.path());
    assert_eq!(storage.required_replies(id).unwrap(), ["kim@example.org"]);
    let task = storage.message_record(id).unwrap().unwrap().task.unwrap();
    let person = task.reviews.first().unwrap().people.first().unwrap();
    assert_eq!(person.address, "lin@example.org");
    assert_eq!(person.decision, ReviewDecision::Pending);
    assert!(storage.outbox(None).unwrap().is_empty());
}
