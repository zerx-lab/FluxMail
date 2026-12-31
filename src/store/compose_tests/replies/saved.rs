//! A reply resumed from the server may only identify its parent by header.
use super::*;

#[component]
fn SavedReply() -> impl IntoElement {
    server_draft(Check::Ready, false)
}

#[component]
fn SlowSavedReply() -> impl IntoElement {
    server_draft(Check::Slow, false)
}

#[component]
fn StuckSavedReply() -> impl IntoElement {
    server_draft(Check::Stuck, false)
}

#[component]
fn SavedTab() -> impl IntoElement {
    server_draft(Check::Slow, true)
}

fn server_draft(opening: Check, workbench: bool) -> impl IntoElement {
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
    ENGINE.set(Some(Rc::clone(&engine)));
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
    if workbench {
        ui::provide_today();
        pages::ensure_compose_cache(nav);
        pages::provide_book();
        pages::provide_label_dialogs();
        pages::provide_export_dialog();
    }
    track_history(opening);
    on_host_event("replace-header", move |value| match value.as_str() {
        Some("other") => engine
            .replies
            .replacement_parent
            .set(Some("Ticket@example.org")),
        Some("plain") => engine.replies.checks.set(None),
        Some("adopt") => {
            engine.drafts.borrow_mut().insert(9);
            store.adopt_draft(
                ComposeId(nav.mobile_composer_id().unwrap()),
                Some(MessageId::new(9)),
            );
        }
        _ => panic!("unexpected replacement"),
    });
    let asked = stored(false);
    effect(move || {
        if store.load() == Load::Ready && !asked.with(|asked| std::mem::replace(asked, true)) {
            pages::edit_draft(store, nav, id);
        }
    });
    let content = move || {
        view()
            .flex_1()
            .child(text(move || {
                told.with(|log| format!("Told: {}", log.join(", ")))
            }))
            .child(if workbench {
                when(
                    move || store.load() == Load::Ready,
                    pages::workbench_surface,
                )
                .into_element()
            } else {
                pages::mobile_compose_dialog().into_element()
            })
            .child(ui::notification_layer(store.notifications(), None))
    };
    if workbench {
        app_window().id("main").content(content).into_element()
    } else {
        content().into_element()
    }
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

#[test]
fn another_parent_an_adopted_message_and_a_plain_draft_do_not_inherit_the_warning() {
    for change_to in ["other", "adopt", "plain"] {
        let mut app = start_phone(Root::of::<SavedReply>());
        app.wait_for(FIRST).unwrap();
        change(&mut app, "just-before-send");
        app.send_host_event("replace-header", change_to.into())
            .unwrap();
        let latest = if change_to == "adopt" {
            9
        } else {
            save(&mut app);
            7
        };
        if change_to == "plain" {
            app.wait_for_gone(UNKNOWN, LONG).unwrap();
        } else {
            app.wait_for(LOST).unwrap();
        }
        app.answer_dialogs_myself();
        app.press(SEND).unwrap();
        app.wait_for(&format!("text:/hold plain replacing {latest}/"))
            .unwrap();
        assert!(app.screen().dialogs().is_empty());
        assert_eq!(
            app.screen()
                .matches(&format!("text:/reviewed {latest}/"))
                .unwrap(),
            change_to != "plain"
        );
    }
}

#[test]
fn saving_then_remounting_a_tab_waits_for_the_original_server_draft_check() {
    let mut app = start(Root::of::<SavedTab>());
    app.wait_for("Told: check 1").unwrap();
    change(&mut app, "just-before-send");
    app.type_text("label:Subject", " edited").unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("text:/save plain replacing 6/").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND, LONG).unwrap();
    app.press("role:tab[/Orbit/]").unwrap();
    app.wait_for(SEND).unwrap();
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.run_for(SLOW).unwrap();
    app.wait_until("replacement checked", LONG, |screen| {
        !screen.dialogs().is_empty() || screen.matches("text:/reviewed 7/").unwrap()
    })
    .unwrap();
    assert!(
        !app.screen().matches("text:/reviewed 7/").unwrap(),
        "The replacement was submitted before the history change could be reviewed"
    );
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("The available reply history changed")
    );
    app.answer_dialog(Press("Keep draft".into())).unwrap();
    app.wait_for(LOST).unwrap();
}

#[test]
fn a_quick_save_does_not_overtake_the_first_server_draft_read() {
    let mut app = start_phone(Root::of::<SlowSavedReply>());
    app.wait_for("Told: check 1").unwrap();
    change(&mut app, "just-before-send");
    save(&mut app);
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.run_for(SLOW).unwrap();
    assert!(!app.screen().matches("text:/reviewed 7/").unwrap());
    app.wait_until("changed gap", LONG, |s| !s.dialogs().is_empty())
        .unwrap();
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("The available reply history changed")
    );
    app.answer_dialog(Press("Keep draft".into())).unwrap();
}

#[test]
fn a_stalled_opening_does_not_hold_a_save_or_prevent_review_of_its_replacement() {
    let mut app = start_phone(Root::of::<StuckSavedReply>());
    app.wait_for("Told: check 1").unwrap();
    let opening = app.clock().now();
    save(&mut app);
    app.wait_for("Told: check 1, save plain replacing 6")
        .unwrap();
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    // Tapping the menus already advanced the manual clock. The opening
    // deadline runs from its first read, not from the final press of Send.
    let spent = app.clock().now().duration_since(opening);
    assert!(spent < SLOW);
    app.run_for(SLOW.saturating_sub(spent)).unwrap();
    assert!(!app.screen().matches("text:/reviewed 7/").unwrap());
    app.wait_for("text:/reviewed 7, hold plain replacing 7/")
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
}
