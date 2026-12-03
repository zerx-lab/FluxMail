//! Filter rules as a Sieve script (RFC 9661): written with the engine's
//! codec, folders named by mailbox id, activated by the same
//! `SieveScript/set`.

use fluxmail_engine::rule_script::{self, Account, Naming, Script};
use fluxmail_engine::{RemoteErrorKind, ServerRule, SieveCapabilities};
use fluxmail_proto::{MatchKind, Rule, RuleAction, RuleCondition, TextMatch, Vacation};
use serde_json::Value;

use super::connect;
use super::fake::Fake;

const SCRIPT: &str = "fluxmail";

fn rule(
    name: &str,
    conditions: Vec<RuleCondition>,
    actions: Vec<RuleAction<String>>,
) -> ServerRule {
    Rule {
        id: None,
        name: name.to_owned(),
        enabled: true,
        all: true,
        conditions,
        actions,
        stop: false,
    }
}

fn subject(value: &str) -> RuleCondition {
    RuleCondition::Subject(TextMatch {
        how: MatchKind::Contains,
        value: value.to_owned(),
        negated: false,
    })
}

/// A fake with a trash and an `Invoices` mailbox; the id of the latter.
fn with_folders() -> (Fake, String) {
    let fake = Fake::start();
    let invoices = fake.with(|model| {
        model.add_mailbox("Trash", None, Some("trash"));
        model.add_mailbox("Invoices", None, None)
    });
    (fake, invoices)
}

fn sieve_calls(fake: &Fake) -> Vec<(String, Value)> {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .filter(|(name, _)| name.starts_with("SieveScript/"))
        .collect()
}

fn uploads(fake: &Fake) -> Vec<super::fake::Logged> {
    fake.requests()
        .into_iter()
        .filter(|request| request.path.starts_with("/jmap/upload/"))
        .collect()
}

#[test]
fn an_account_with_sieve_offers_rules() {
    let fake = Fake::start();
    assert!(connect(&fake).features().rules);
    fake.with(|model| model.config.sieve = false);
    assert!(!connect(&fake).features().rules);
}

#[test]
fn the_first_save_uploads_creates_and_activates_the_script() {
    let (fake, invoices) = with_folders();
    let mut session = connect(&fake);
    assert_eq!(session.rules().unwrap(), []);

    let rules = vec![rule(
        "Invoices",
        vec![subject("invoice")],
        vec![RuleAction::MarkRead, RuleAction::MoveTo(invoices.clone())],
    )];
    assert_eq!(session.set_rules(&rules).unwrap(), rules);

    let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
    assert!(
        text.contains("require [\"fileinto\", \"imap4flags\", \"mailboxid\"];"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "fileinto :mailboxid \"{invoices}\" \"{invoices}\";"
        )),
        "{text}"
    );
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some(SCRIPT.to_owned())
    );
    let sent = uploads(&fake);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].content_type.as_deref(), Some("application/sieve"));

    let calls = sieve_calls(&fake);
    let (name, set) = calls.last().unwrap();
    assert_eq!(name, "SieveScript/set");
    assert_eq!(set["create"]["rules"]["name"], SCRIPT);
    assert_eq!(set["onSuccessActivateScript"], "#rules");
    let requests = fake.api_requests();
    let used = &requests.last().unwrap().body["using"];
    assert!(
        used.as_array()
            .unwrap()
            .iter()
            .any(|using| using == "urn:ietf:params:jmap:sieve")
    );

    // The rules come back from the script, with the folder by id.
    assert_eq!(session.rules().unwrap(), rules);
}

#[test]
fn a_later_save_changes_the_same_script() {
    let (fake, invoices) = with_folders();
    let mut session = connect(&fake);
    session
        .set_rules(&[rule("One", vec![], vec![RuleAction::Flag])])
        .unwrap();
    let id = fake
        .with(|model| model.scripts.keys().next().cloned())
        .unwrap();

    let second = vec![
        rule(
            "Two",
            vec![subject("two")],
            vec![RuleAction::CopyTo(invoices)],
        ),
        rule("Three", vec![], vec![RuleAction::Delete]),
    ];
    assert_eq!(session.set_rules(&second).unwrap().len(), 2);

    assert_eq!(fake.with(|model| model.scripts.len()), 1);
    let calls = sieve_calls(&fake);
    let (_, set) = calls.last().unwrap();
    assert!(set["update"][&id]["blobId"].is_string(), "{set}");
    assert_eq!(set["onSuccessActivateScript"], id.as_str());
    let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
    assert!(
        text.contains("# rule \"Two\"") && !text.contains("# rule \"One\""),
        "{text}"
    );
    assert_eq!(session.rules().unwrap(), second);
}

#[test]
fn delete_files_in_the_trash_by_id() {
    let (fake, _) = with_folders();
    let trash = fake.with(|model| model.mailbox("Trash"));
    let mut session = connect(&fake);
    let rules = vec![rule("Bin", vec![subject("junk")], vec![RuleAction::Delete])];
    session.set_rules(&rules).unwrap();

    let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
    assert!(
        text.contains(&format!("fileinto :mailboxid \"{trash}\" \"{trash}\";")),
        "{text}"
    );
    assert_eq!(session.rules().unwrap(), rules);
}

#[test]
fn a_delete_without_a_trash_folder_is_invalid_input() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .set_rules(&[rule("Bin", vec![], vec![RuleAction::Delete])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{error:?}");
    assert!(uploads(&fake).is_empty());
}

#[test]
fn a_script_somebody_else_wrote_is_never_replaced() {
    let (fake, invoices) = with_folders();
    let keep = "require \"fileinto\";\r\nfileinto \"Old\";\r\n";
    fake.with(|model| model.add_script("mine", keep, true));
    let mut session = connect(&fake);

    assert_eq!(
        session.rules().unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );
    fake.clear_log();
    let error = session
        .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(
        error.message.contains("not written by FluxMail"),
        "{}",
        error.message
    );
    assert!(
        sieve_calls(&fake)
            .iter()
            .all(|(name, _)| name == "SieveScript/get")
    );
    assert!(uploads(&fake).is_empty());
    assert_eq!(
        fake.with(|model| model.script_text("mine")),
        Some(keep.to_owned())
    );
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some("mine".to_owned())
    );
}

#[test]
fn a_switched_off_script_of_ours_is_found_by_name_and_switched_on() {
    let (fake, invoices) = with_folders();
    let mut session = connect(&fake);
    let rules = vec![rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])];
    session.set_rules(&rules).unwrap();
    fake.with(|model| {
        model
            .scripts
            .values_mut()
            .for_each(|script| script.active = false)
    });

    assert_eq!(session.rules().unwrap(), rules);
    session.set_rules(&rules).unwrap();
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some(SCRIPT.to_owned())
    );
    assert_eq!(fake.with(|model| model.scripts.len()), 1);
}

#[test]
fn another_script_that_is_off_is_left_alone() {
    let (fake, invoices) = with_folders();
    let other = "keep;\r\n";
    fake.with(|model| model.add_script("other", other, false));
    let mut session = connect(&fake);

    assert_eq!(session.rules().unwrap(), []);
    session
        .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
        .unwrap();
    assert_eq!(
        fake.with(|model| model.script_text("other")),
        Some(other.to_owned())
    );
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some(SCRIPT.to_owned())
    );
}

#[test]
fn a_reply_an_earlier_script_held_survives_a_save_of_the_rules() {
    let (fake, invoices) = with_folders();
    let capabilities = SieveCapabilities {
        extensions: ["vacation", "date", "relational", "fileinto", "mailboxid"]
            .map(str::to_owned)
            .to_vec(),
        ..SieveCapabilities::default()
    };
    let away = Vacation {
        enabled: true,
        text: "Away.".to_owned(),
        ..Vacation::default()
    };
    let earlier = rule_script::generate_with(
        &Script {
            rules: Vec::new(),
            vacation: away,
        },
        &capabilities,
        &Account {
            trash: None,
            identities: &[],
            folders: &[],
        },
        Naming::MailboxId,
    )
    .unwrap();
    fake.with(|model| model.add_script(SCRIPT, &earlier, true));
    let mut session = connect(&fake);

    session
        .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
        .unwrap();
    let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
    assert!(
        text.contains("# vacation") && text.contains("# rule \"Invoices\""),
        "{text}"
    );
}

#[test]
fn a_server_without_mailboxid_refuses_the_rules_that_file_mail() {
    let (fake, invoices) = with_folders();
    fake.with(|model| {
        model
            .config
            .sieve_extensions
            .retain(|name| *name != "mailboxid")
    });
    let mut session = connect(&fake);
    fake.clear_log();

    let error = session
        .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("mailboxid"), "{}", error.message);
    assert!(uploads(&fake).is_empty());

    // A rule that files nothing needs no mailbox id.
    session
        .set_rules(&[rule("Read", vec![], vec![RuleAction::MarkRead])])
        .unwrap();
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some(SCRIPT.to_owned())
    );
}

#[test]
fn a_script_the_server_rejects_says_why_and_changes_nothing() {
    let (fake, _) = with_folders();
    let mut session = connect(&fake);
    // The server loses an extension after sign-in: it parses the script and
    // refuses it.
    fake.with(|model| {
        model
            .config
            .sieve_extensions
            .retain(|name| *name != "imap4flags")
    });
    let error = session
        .set_rules(&[rule("Read", vec![], vec![RuleAction::MarkRead])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("cannot save the filter rules")
            && error.message.contains("invalidSieve")
            && error.message.contains("imap4flags"),
        "{}",
        error.message
    );
    assert_eq!(fake.with(|model| model.active_script()), None);
}

#[test]
fn a_script_over_the_servers_limit_is_refused_before_it_is_uploaded() {
    let (fake, invoices) = with_folders();
    fake.with(|model| model.config.max_script_size = Some(10));
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{error:?}");
    assert!(error.message.contains("10 at most"), "{}", error.message);
    assert!(uploads(&fake).is_empty());
}

#[test]
fn an_account_without_sieve_has_no_rules() {
    let (fake, invoices) = with_folders();
    fake.with(|model| model.config.sieve = false);
    let mut session = connect(&fake);
    fake.clear_log();
    assert_eq!(
        session.rules().unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );
    assert_eq!(
        session
            .set_rules(&[rule("Invoices", vec![], vec![RuleAction::MoveTo(invoices)])])
            .unwrap_err()
            .kind,
        RemoteErrorKind::Unsupported
    );
    assert!(fake.requests().is_empty());
}

fn addr(text: &str) -> fluxmail_proto::EmailAddress {
    fluxmail_proto::EmailAddress::parse(text).unwrap()
}

#[test]
fn a_condition_or_action_needing_an_extension_is_refused_until_the_server_runs_it() {
    let (fake, _) = with_folders();
    let mut session = connect(&fake);
    let regex = RuleCondition::Subject(TextMatch {
        how: MatchKind::Regex,
        value: "^inv".to_owned(),
        negated: false,
    });
    let envelope = RuleCondition::EnvelopeFrom(TextMatch {
        how: MatchKind::Matches,
        value: "*@example.org".to_owned(),
        negated: false,
    });
    /// The extensions a rule needs, and the rule's conditions and actions.
    type Case<'a> = (&'a [&'a str], Vec<RuleCondition>, Vec<RuleAction<String>>);
    let cases: Vec<Case<'_>> = vec![
        (
            &["reject"],
            vec![],
            vec![RuleAction::Reject("No.".to_owned())],
        ),
        (
            &["ereject"],
            vec![],
            vec![RuleAction::Ereject("No.".to_owned())],
        ),
        (
            &["editheader"],
            vec![],
            vec![
                RuleAction::AddHeader {
                    name: "X-Flux".to_owned(),
                    value: "1".to_owned(),
                    last: true,
                },
                RuleAction::DeleteHeader {
                    name: "X-Old".to_owned(),
                    value: None,
                },
            ],
        ),
        (&["envelope"], vec![envelope], vec![RuleAction::MarkRead]),
        (&["regex"], vec![regex], vec![RuleAction::MarkRead]),
        (
            &["duplicate"],
            vec![RuleCondition::Duplicate {
                header: Some("X-Id".to_owned()),
                seconds: Some(60),
                negated: true,
            }],
            vec![RuleAction::MarkRead],
        ),
        (
            &["spamtest", "comparator-i;ascii-numeric"],
            vec![RuleCondition::SpamScore {
                at_least: 6,
                negated: false,
            }],
            vec![RuleAction::MarkRead],
        ),
        (
            &["virustest", "comparator-i;ascii-numeric"],
            vec![RuleCondition::Virus { negated: true }],
            vec![RuleAction::MarkRead],
        ),
    ];
    for (needs, conditions, actions) in cases {
        let wanted = vec![rule("Needs", conditions, actions)];
        fake.clear_log();
        let error = session.set_rules(&wanted).unwrap_err();
        assert_eq!(
            error.kind,
            RemoteErrorKind::Unsupported,
            "{needs:?}: {error:?}"
        );
        assert!(
            error.message.contains(needs[0]),
            "{needs:?}: {}",
            error.message
        );
        assert!(uploads(&fake).is_empty(), "{needs:?}: nothing is uploaded");

        // The server runs the extension after sign-in; the rule is written
        // and reads back as it was.
        fake.with(|model| model.config.sieve_extensions.extend(needs.iter().copied()));
        let mut fresh = connect(&fake);
        assert_eq!(fresh.set_rules(&wanted).unwrap(), wanted, "{needs:?}");
        assert_eq!(fresh.rules().unwrap(), wanted, "{needs:?}");
        for extension in needs {
            let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
            assert!(text.contains(extension), "{extension}: {text}");
        }
        fake.with(|model| {
            model
                .config
                .sieve_extensions
                .retain(|name| !needs.contains(name))
        });
        session = connect(&fake);
    }
}

#[test]
fn discard_and_redirect_need_no_extension_but_obey_the_servers_redirect_limit() {
    let (fake, _) = with_folders();
    fake.with(|model| model.config.max_redirects = Some(1));
    let mut session = connect(&fake);
    let dropping = vec![rule(
        "Drop",
        vec![subject("spam")],
        vec![RuleAction::Discard],
    )];
    assert_eq!(session.set_rules(&dropping).unwrap(), dropping);

    let once = vec![rule(
        "Once",
        vec![],
        vec![RuleAction::Redirect(addr("a@example.org"))],
    )];
    assert_eq!(session.set_rules(&once).unwrap(), once);

    let twice = vec![rule(
        "Twice",
        vec![],
        vec![
            RuleAction::Redirect(addr("a@example.org")),
            RuleAction::Forward(addr("b@example.org")),
        ],
    )];
    let error = session.set_rules(&twice).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error:?}");
    assert!(
        error.message.contains("1 times at most"),
        "{}",
        error.message
    );
    assert_eq!(
        session.rules().unwrap(),
        once,
        "the refused rules change nothing"
    );
}

#[test]
fn a_notification_needs_the_enotify_extension_and_the_mailto_method() {
    let (fake, _) = with_folders();
    let wanted = vec![rule(
        "Ping",
        vec![subject("urgent")],
        vec![RuleAction::Notify {
            to: addr("me@example.net"),
            message: Some("Look".to_owned()),
        }],
    )];
    let mut session = connect(&fake);
    let error = session.set_rules(&wanted).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("mailto"), "{}", error.message);

    fake.with(|model| {
        model.config.sieve_extensions.push("enotify");
        model.config.notification_methods = vec!["xmpp"];
    });
    let mut other_method = connect(&fake);
    assert_eq!(
        other_method.set_rules(&wanted).unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );

    fake.with(|model| model.config.notification_methods = vec!["mailto"]);
    let mut session = connect(&fake);
    assert_eq!(session.set_rules(&wanted).unwrap(), wanted);
    let text = fake.with(|model| model.script_text(SCRIPT)).unwrap();
    assert!(
        text.contains("notify :message \"Look\" \"mailto:me@example.net\";"),
        "{text}"
    );
}

#[test]
fn a_forward_as_attachment_is_refused_because_sieve_cannot_say_it() {
    let (fake, _) = with_folders();
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .set_rules(&[rule(
            "Attach",
            vec![],
            vec![RuleAction::ForwardAsAttachment(addr("a@example.org"))],
        )])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("attachment"), "{}", error.message);
    assert!(uploads(&fake).is_empty());
}
