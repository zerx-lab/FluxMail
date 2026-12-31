//! A reply resumed from the server may only identify its parent by header.
use super::*;

#[component]
fn SavedReply() -> impl IntoElement {
    let told = signal(Vec::new());
    let engine = Scripted::new(
        Case {
            encrypted: false,
            edits: Some(Waiting {
                at: None,
                sealed: false,
                quotes: false,
            }),
            ..NO_KEY
        },
        told,
    );
    let id = MessageId::new(6);
    engine.drafts.borrow_mut().insert(id.get());
    ENGINE.set(Some(engine));
    let store = Store::start(|| {
        let engine = ENGINE.with_borrow(Clone::clone).unwrap();
        Box::pin(ready(Ok(engine as SharedBackend)))
    });
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    ui::appearance::apply(prefs);
    let nav = Nav::new();
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    track_history(Check::Ready);
    let asked = stored(false);
    effect(move || {
        if store.load() == Load::Ready && !asked.with(|asked| std::mem::replace(asked, true)) {
            pages::edit_draft(store, nav, id);
        }
    });
    view()
        .flex_1()
        .child(text(move || {
            told.with(|log| format!("Told: {}", log.join(", ")))
        }))
        .child(pages::mobile_compose_dialog())
        .child(ui::notification_layer(store.notifications(), None))
}

fn save(app: &mut Headless) {
    app.type_text("label:Subject", " edited").unwrap();
    app.press("role:button[More message actions]").unwrap();
    app.press("role:menuitem[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
}

#[test]
fn replacing_a_server_reply_keeps_the_opening_gap_and_reviews_the_new_draft() {
    let mut app = start_phone(Root::of::<SavedReply>());
    app.wait_for(FIRST).unwrap();
    save(&mut app);
    app.answer_dialogs_myself();
    change(&mut app, "just-before-send");
    for action in ["Keep draft", "Reply anyway"] {
        let before = app.screen().dialogs().len();
        app.press(SEND).unwrap();
        app.wait_until("review or send", LONG, |screen| {
            screen.dialogs().len() > before || screen.matches("text:/reviewed 7/").unwrap()
        })
        .unwrap();
        assert!(!app.screen().matches("text:/reviewed 7/").unwrap());
        assert_eq!(
            app.pending_dialog().unwrap().title.as_deref(),
            Some("The available reply history changed")
        );
        app.answer_dialog(Press(action.into())).unwrap();
        if action == "Keep draft" {
            app.wait_for(LOST).unwrap();
            app.wait_until("still editable", LONG, |s| s.enabled(SEND) == Ok(true))
                .unwrap();
            assert!(
                app.screen()
                    .input_text("label:Subject")
                    .unwrap()
                    .unwrap()
                    .contains("edited")
            );
        }
    }
    app.wait_for("text:/reviewed 7, hold plain replacing 7/")
        .unwrap();
}

#[test]
fn a_live_answer_after_two_server_saves_still_counts_as_new() {
    let mut app = start_phone(Root::of::<SavedReply>());
    app.wait_for(FIRST).unwrap();
    save(&mut app);
    app.wait_for("text:/save plain replacing 6/").unwrap();
    save(&mut app);
    app.wait_for("text:/save plain replacing 7/").unwrap();
    change(&mut app, "arrived");
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    keep_new_answer(&mut app);
}
