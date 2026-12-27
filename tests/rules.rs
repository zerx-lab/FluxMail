#![cfg(test)]

//! Mail rules exercised through the settings UI with the real engine and SQLite.

use std::{path::Path, time::Duration};

use fluxmail_engine::{LocalRules, MailboxRecord, Storage};
use fluxmail_proto::{
    AccountId, Auth, EmailAddress, Endpoint, MailboxRole, MatchKind, NewAccount, Pop3Retention,
    Pop3Settings, Rule, RuleAction, RuleCondition, Security, ServerSettings, TextMatch, Vacation,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const ADA: &str = "ada-rules@example.org";
const GRACE: &str = "grace-rules@example.org";
const ADD: &str = "role:button[Add rule…]";
const APPLY: &str = "role:button[Apply rule]";
const SAVE: &str = "role:button[Save filter rules]";
const SAVE_REPLY: &str = "role:button[Save automatic reply]";
const FILTER_RELOAD: &str = "role:button[Reload] >> nth=0";
const REPLY_RELOAD: &str = "role:button[Reload] >> nth=1";
const FIRST_EDIT: &str = "role:button[Edit rule…] >> nth=0";
const SECOND_EDIT: &str = "role:button[Edit rule…] >> nth=1";
const NAME: &str = "label:Rule name";
const MATCH_VALUE: &str = "label:Match value";
const END: &str = "label:End time";
const MESSAGE: &str = "label:Reply message";
const TIMEOUT: Duration = Duration::from_secs(5);
const DISMISS: &str = "role:button[Dismiss notification]";

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn account(db: &mut SqliteStorage, address: &str) -> AccountId {
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        security: Security::Tls,
    };
    db.set_account_settings(
        account.id,
        &ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint.clone(),
            outgoing: endpoint,
            username: address.to_owned(),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    )
    .unwrap();
    account.id
}

fn open(dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(850.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Mail rules]").unwrap();
    app.press("role:tab[Mail rules]").unwrap();
    app.wait_for(ADD).unwrap();
    app.wait_for(MESSAGE).unwrap();
    app
}

/// Closes the one account's failed sync's notification, which lies over the
/// foot of the page.
fn dismiss_sync_notice(app: &mut Headless) {
    app.wait_for(DISMISS).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, TIMEOUT).unwrap();
}

fn choose(app: &mut Headless, address: &str) {
    app.press("role:button[Rules account]").unwrap();
    app.press(&format!("role:menuitemradio[{address}]"))
        .unwrap();
}

fn add(app: &mut Headless, name: &str, text: &str, star: bool) {
    app.press(ADD).unwrap();
    app.type_text(NAME, name).unwrap();
    app.type_text(MATCH_VALUE, text).unwrap();
    if star {
        app.press("role:button[Action type]").unwrap();
        app.press("role:menuitemradio[Star message]").unwrap();
    }
    app.press(APPLY).unwrap();
    app.wait_for_gone(APPLY, TIMEOUT).unwrap();
    app.wait_for(name).unwrap();
}

fn saved(app: &mut Headless, selector: &str) {
    app.wait_until("save button becomes disabled", TIMEOUT, |screen| {
        screen.enabled(selector).is_ok_and(|enabled| !enabled) && !screen.shows("Saving changes")
    })
    .unwrap();
}

#[test]
fn rules_are_edited_ordered_and_saved_for_the_selected_account() {
    let dir = tempdir().unwrap();
    let (ada, grace) = {
        let mut db = storage(dir.path());
        (account(&mut db, ADA), account(&mut db, GRACE))
    };
    let mut app = open(dir.path());
    add(&mut app, "News", "newsletter", true);
    add(&mut app, "Receipts", "invoice", false);
    app.press(SECOND_EDIT).unwrap();
    app.clear(NAME).unwrap();
    app.type_text(NAME, "Bills").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("Bills").unwrap();
    app.press("role:button[Disable rule] >> nth=0").unwrap();
    app.press("role:button[Move up] >> nth=1").unwrap();
    app.press(SAVE).unwrap();
    saved(&mut app, SAVE);

    choose(&mut app, GRACE);
    app.wait_for("No filter rules yet").unwrap();
    add(&mut app, "Grace only", "private", false);
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    choose(&mut app, ADA);
    app.wait_for("Bills").unwrap();
    app.wait_for("News").unwrap();
    app.press(FIRST_EDIT).unwrap();
    assert_eq!(app.screen().input_text(NAME).unwrap(), Some("Bills"));
    app.press("role:button[Cancel]").unwrap();
    app.press("role:button[Remove rule] >> nth=0").unwrap();
    app.press(SAVE).unwrap();
    saved(&mut app, SAVE);
    drop(app);

    let db = storage(dir.path());
    assert_eq!(db.local_rules(grace).unwrap().rules, Vec::<Rule>::new());
    let rules = db.local_rules(ada).unwrap().rules;
    let [rule] = rules.as_slice() else {
        panic!("expected one saved rule, got {rules:?}");
    };
    assert_eq!(rule.name, "News");
    assert!(!rule.enabled);
    assert_eq!(rule.actions, vec![RuleAction::Flag]);
    assert_eq!(
        rule.conditions,
        vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Contains,
            value: "newsletter".to_owned(),
            negated: false,
        })]
    );
}

#[test]
fn leaving_rules_asks_before_losing_filter_or_reply_edits() {
    let dir = tempdir().unwrap();
    account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    add(&mut app, "Receipts", "invoice", false);
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press("role:tab[Settings] >> nth=0").unwrap();
    app.wait_for("Receipts").unwrap();
    assert!(app.screen().dialogs().is_empty());
    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard unsaved changes?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press("role:tab[Appearance]").unwrap();
    app.wait_for("Receipts").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert!(app.screen().enabled(SAVE).unwrap());

    app.press(SAVE).unwrap();
    saved(&mut app, SAVE);
    app.press("role:radio[On]").unwrap();
    app.type_text(MESSAGE, "Back Friday.").unwrap();
    app.press("role:button[Close Settings]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    assert_eq!(
        app.screen().input_text(MESSAGE).unwrap(),
        Some("Back Friday.")
    );

    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press("role:tab[Appearance]").unwrap();
    app.wait_for_gone(MESSAGE, TIMEOUT).unwrap();
    app.press("role:tab[Mail rules]").unwrap();
    app.wait_for("Receipts").unwrap();
    app.wait_for(MESSAGE).unwrap();
    assert_eq!(app.screen().input_text(MESSAGE).unwrap(), Some(""));
    app.press("role:tab[Appearance]").unwrap();
    app.wait_for_gone(MESSAGE, TIMEOUT).unwrap();
    assert_eq!(app.screen().dialogs().len(), 3);
}

#[test]
fn phone_back_keeps_the_automatic_reply_until_discard_is_confirmed() {
    let dir = tempdir().unwrap();
    account(&mut storage(dir.path()), ADA);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.wait_for("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.press("role:button[Mail rules]").unwrap();
    app.wait_for(MESSAGE).unwrap();
    app.type_text(MESSAGE, "Back Friday.").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.back().unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(
        app.screen().input_text(MESSAGE).unwrap(),
        Some("Back Friday.")
    );
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.back().unwrap();
    app.wait_for_gone(MESSAGE, TIMEOUT).unwrap();
    app.wait_for("role:button[Mail rules]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
}

#[test]
fn escape_asks_only_for_changed_rules_and_cancel_stays_immediate() {
    let dir = tempdir().unwrap();
    account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    app.press(ADD).unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for_gone(APPLY, TIMEOUT).unwrap();
    assert!(app.screen().dialogs().is_empty());

    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard unsaved changes?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(ADD).unwrap();
    app.type_text(NAME, "Unfinished").unwrap();
    app.press_key("Escape").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(app.screen().input_text(NAME).unwrap(), Some("Unfinished"));
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(APPLY, TIMEOUT).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert!(!app.screen().enabled(SAVE).unwrap());

    add(&mut app, "Receipts", "invoice", false);
    app.press(FIRST_EDIT).unwrap();
    app.type_text(MATCH_VALUE, " revised").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("Escape").unwrap();
    app.wait_for_gone(APPLY, TIMEOUT).unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    app.press(FIRST_EDIT).unwrap();
    assert_eq!(
        app.screen().input_text(MATCH_VALUE).unwrap(),
        Some("invoice")
    );
    app.press_key("Escape").unwrap();
    app.wait_for_gone(APPLY, TIMEOUT).unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
}

#[test]
fn editing_a_rule_clears_validation_without_reapplying() {
    let dir = tempdir().unwrap();
    account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    app.press(ADD).unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("Enter a value to match.").unwrap();
    app.press("role:button[Condition type]").unwrap();
    app.press("role:menuitemradio[Sender]").unwrap();
    app.wait_for_gone("Enter a value to match.", TIMEOUT)
        .unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("Enter a value to match.").unwrap();
    app.press("role:button[Remove condition]").unwrap();
    app.wait_for_gone("Enter a value to match.", TIMEOUT)
        .unwrap();
    app.press("role:button[Add condition]").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("Enter a value to match.").unwrap();
    app.type_text(MATCH_VALUE, "invoice").unwrap();
    app.wait_for_gone("Enter a value to match.", TIMEOUT)
        .unwrap();
    app.press("role:button[Remove action]").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for("Add at least one action.").unwrap();
    app.press("role:button[Add action]").unwrap();
    app.wait_for_gone("Add at least one action.", TIMEOUT)
        .unwrap();
    assert_eq!(
        app.screen().input_text(MATCH_VALUE).unwrap(),
        Some("invoice")
    );
}

#[test]
fn invalid_regex_keeps_the_rule_editable_and_saves_nothing() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    app.press(ADD).unwrap();
    app.type_text(NAME, "Bad regex").unwrap();
    app.press("role:radio[Regular expression]").unwrap();
    app.type_text(MATCH_VALUE, "[").unwrap();
    app.press(APPLY).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("role:alert[/regex/]").unwrap();
    app.press(FIRST_EDIT).unwrap();
    assert_eq!(app.screen().input_text(MATCH_VALUE).unwrap(), Some("["));
    drop(app);
    assert!(
        storage(dir.path())
            .local_rules(ada)
            .unwrap()
            .rules
            .is_empty()
    );
}

#[test]
fn a_stale_filter_draft_does_not_replace_newly_saved_rules() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    add(&mut app, "My unsaved rule", "receipt", false);
    let changed = Rule {
        id: None,
        name: "New rule from another session".to_owned(),
        enabled: true,
        all: true,
        conditions: Vec::new(),
        actions: vec![RuleAction::Flag],
        stop: false,
    };
    storage(dir.path())
        .set_local_rules(
            ada,
            &LocalRules {
                rules: vec![changed.clone()],
                vacation: Vacation::default(),
            },
        )
        .unwrap();

    app.press(SAVE).unwrap();
    app.wait_for("Settings changed since you opened them. Reload before saving.")
        .unwrap();
    app.wait_for("My unsaved rule").unwrap();
    drop(app);
    assert_eq!(
        storage(dir.path()).local_rules(ada).unwrap().rules,
        vec![changed]
    );
}

#[test]
fn reload_shows_rules_and_reply_saved_elsewhere() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()), ADA);
    let mut app = open(dir.path());
    app.wait_for("No filter rules yet").unwrap();
    dismiss_sync_notice(&mut app);
    assert!(!app.screen().selected("role:radio[On]").unwrap());
    storage(dir.path())
        .set_local_rules(
            ada,
            &LocalRules {
                rules: vec![Rule {
                    id: None,
                    name: "Rule from another session".to_owned(),
                    enabled: true,
                    all: true,
                    conditions: Vec::new(),
                    actions: vec![RuleAction::Flag],
                    stop: false,
                }],
                vacation: Vacation {
                    enabled: true,
                    text: "Away until Monday".to_owned(),
                    ..Vacation::default()
                },
            },
        )
        .unwrap();

    app.press(FILTER_RELOAD).unwrap();
    app.wait_for("Rule from another session").unwrap();
    app.press(REPLY_RELOAD).unwrap();
    app.wait_until("the reloaded reply is on", TIMEOUT, |screen| {
        screen.selected("role:radio[On]").is_ok_and(|on| on)
    })
    .unwrap();
}

#[test]
fn a_reply_whose_end_has_passed_cannot_be_turned_on() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()), ADA);
    let over = Vacation {
        text: "Away in September".to_owned(),
        from: Some(1_600_000_000),
        until: Some(1_600_086_400),
        ..Vacation::default()
    };
    storage(dir.path())
        .set_local_rules(
            ada,
            &LocalRules {
                rules: Vec::new(),
                vacation: over.clone(),
            },
        )
        .unwrap();
    let mut app = open(dir.path());
    dismiss_sync_notice(&mut app);
    app.press("role:radio[On]").unwrap();
    app.press(SAVE_REPLY).unwrap();
    app.wait_for("The end time has already passed. Choose a later one.")
        .unwrap();
    drop(app);
    assert_eq!(storage(dir.path()).local_rules(ada).unwrap().vacation, over);
}

#[test]
fn a_rule_row_shows_a_negated_condition_and_every_action() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()), ADA);
    storage(dir.path())
        .set_local_rules(
            ada,
            &LocalRules {
                rules: vec![Rule {
                    id: None,
                    name: String::new(),
                    enabled: true,
                    all: true,
                    conditions: vec![RuleCondition::From(TextMatch {
                        how: MatchKind::Contains,
                        value: "boss@example.net".to_owned(),
                        negated: true,
                    })],
                    actions: vec![RuleAction::MarkRead, RuleAction::Delete],
                    stop: false,
                }],
                vacation: Vacation::default(),
            },
        )
        .unwrap();
    let mut app = open(dir.path());
    app.wait_for("Except Sender: boss@example.net").unwrap();
    app.wait_for("Mark as read, Move to Trash").unwrap();
}

#[test]
fn the_folder_menu_of_a_rule_is_translated_with_the_inbox_first() {
    let dir = tempdir().unwrap();
    {
        let mut db = storage(dir.path());
        let ada = account(&mut db, ADA);
        db.create_local_mailbox(ada, vec!["Bills".to_owned()], MailboxRole::Other)
            .unwrap();
        db.insert_mailbox(
            ada,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap();
    }
    let mut app = open(dir.path());
    app.press("role:tab[Appearance]").unwrap();
    app.press("role:radio[简体中文]").unwrap();
    app.press("role:tab[邮件规则]").unwrap();
    app.wait_for("role:button[添加规则…]").unwrap();
    app.press("role:button[添加规则…]").unwrap();
    app.press("role:button[动作类型]").unwrap();
    app.press("role:menuitemradio[移至文件夹]").unwrap();
    app.press("role:button[目标文件夹]").unwrap();
    app.wait_for("role:menuitemradio[收件箱]").unwrap();
    let top = |name: &str| {
        app.screen()
            .layout(&format!("role:menuitemradio[{name}]"))
            .unwrap()
            .unwrap()
            .bounds
            .origin
            .y
            .0
    };
    assert!(top("收件箱") < top("Bills"));
}

#[test]
fn automatic_reply_checks_its_period_and_keeps_unedited_fields() {
    let dir = tempdir().unwrap();
    let ada = {
        let mut db = storage(dir.path());
        let id = account(&mut db, ADA);
        db.set_local_rules(
            id,
            &LocalRules {
                rules: Vec::new(),
                vacation: Vacation {
                    // 2099-01-02T09:00:00Z
                    from: Some(4_071_027_600),
                    days: Some(3),
                    ..Vacation::default()
                },
            },
        )
        .unwrap();
        id
    };
    let mut app = open(dir.path());
    dismiss_sync_notice(&mut app);
    app.press("role:radio[On]").unwrap();
    app.type_text(MESSAGE, "I am away this week.").unwrap();
    // The end's calendar opens on the start's month, with the days before
    // it unavailable; a picked day takes the start's time of day.
    app.press(END).unwrap();
    app.wait_for("label:2099-01-02").unwrap();
    assert!(!app.screen().enabled("label:2099-01-01").unwrap());
    app.press("label:2099-01-02").unwrap();
    app.press_key("Escape").unwrap();
    app.press(SAVE_REPLY).unwrap();
    app.wait_for("The end time must be after the start time.")
        .unwrap();
    app.press(END).unwrap();
    app.press("label:2099-01-03").unwrap();
    app.press_key("Escape").unwrap();
    app.press(SAVE_REPLY).unwrap();
    saved(&mut app, SAVE_REPLY);
    assert!(app.screen().selected("role:radio[On]").unwrap());
    drop(app);

    let stored = storage(dir.path()).local_rules(ada).unwrap().vacation;
    assert!(stored.enabled);
    assert_eq!(stored.text, "I am away this week.");
    assert_eq!(stored.from, Some(4_071_027_600));
    assert_eq!(stored.until, Some(4_071_114_000));
    assert_eq!(stored.days, Some(3));

    let mut app = open(dir.path());
    dismiss_sync_notice(&mut app);
    app.press("role:radio[Off]").unwrap();
    app.press(SAVE_REPLY).unwrap();
    saved(&mut app, SAVE_REPLY);
    drop(app);
    let disabled = storage(dir.path()).local_rules(ada).unwrap().vacation;
    assert_eq!(
        disabled,
        Vacation {
            enabled: false,
            ..stored
        }
    );
}
