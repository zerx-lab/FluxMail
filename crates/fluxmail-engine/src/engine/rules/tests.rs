use std::sync::mpsc::{self, Receiver as GateReceiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_channel::Receiver;
use fluxmail_proto::{
    Auth, Command, EmailAddress, Endpoint, Event, Failure, FailureKind, JmapSettings, MatchKind,
    Pop3Retention, Pop3Settings, Query, Response, RuleCondition, Security, TextMatch,
};

use super::super::rig::{self, Rig, is_idle};
use super::*;
use crate::engine::sieve::fake::Server;
use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, Login, RemoteFolder, RemoteItem, StoreConnector,
    StoreFeatures, StoreSession,
};

const EXTENSIONS: &[&str] = &[
    "fileinto",
    "copy",
    "imap4flags",
    "body",
    "vacation",
    "date",
    "relational",
];

fn rule(name: &str, actions: Vec<RuleAction>) -> Rule {
    Rule {
        id: None,
        name: name.to_owned(),
        enabled: true,
        all: true,
        conditions: vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Contains,
            value: "invoice".to_owned(),
            negated: false,
        })],
        actions,
        stop: false,
    }
}

fn away() -> Vacation {
    Vacation {
        seconds: None,
        fcc: None,
        enabled: true,
        subject: Some("Away".to_owned()),
        text: "Back on Monday.".to_owned(),
        html: None,
        from: None,
        until: Some(1_765_152_000),
        days: None,
        identity: None,
    }
}

fn failure(error: Error) -> Failure {
    Failure::from(error)
}

/// A running engine, its events and the account under test.
struct Harness {
    _fx: Fixture,
    engine: Engine,
    events: Receiver<Event>,
    account: AccountId,
}

impl Harness {
    fn rules(&self) -> RuleSet {
        match self
            .engine
            .query(Query::Rules {
                account: self.account,
            })
            .unwrap()
        {
            Response::Rules(rules) => rules,
            other => panic!("not rules: {other:?}"),
        }
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "A response of another kind fails the test"
    )]
    fn vacation(&self) -> Result<Vacation, Error> {
        self.engine
            .query(Query::Vacation {
                account: self.account,
            })
            .map(|response| match response {
                Response::Vacation(vacation) => vacation,
                other => panic!("not a vacation: {other:?}"),
            })
    }

    fn set_rules(&self, rules: Vec<Rule>) -> Result<(), Error> {
        self.engine.execute(Command::SetRules {
            account: self.account,
            rules,
        })
    }

    fn set_vacation(&self, vacation: Vacation) -> Result<(), Error> {
        self.engine.execute(Command::SetVacation {
            account: self.account,
            vacation,
        })
    }

    fn mailbox(&self, name: &str) -> MailboxId {
        let Response::Mailboxes(mailboxes) = self.engine.query(Query::Mailboxes).unwrap() else {
            panic!("not mailboxes");
        };
        mailboxes
            .into_iter()
            .find(|mailbox| mailbox.path == [name])
            .unwrap_or_else(|| panic!("no mailbox {name}"))
            .id
    }

    /// The events that arrived since the last call.
    fn drain(&self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    fn rules_event(&self, rules: Vec<Rule>, host: RuleHost) -> Event {
        Event::RulesChanged {
            account: self.account,
            rules: RuleSet {
                host,
                rules,
                editable: true,
            },
        }
    }

    fn until_idle(&self) {
        loop {
            if is_idle(&self.events.recv_blocking().unwrap()) {
                break;
            }
        }
        self.drain();
    }
}

// ------------------------------------------------------------- Sieve host

/// An IMAP account whose server has a ManageSieve endpoint, an `Archive`,
/// a trash folder and a folder with a non-ASCII name (modified UTF-7).
fn start_sieve(sieve: &Server) -> Harness {
    let fx = rig::server();
    fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    fx.server.add_mailbox("&AOQ-pfel", None);
    let account = fx.configured_account("ada@example.com").id;
    let mut settings = imap_settings();
    settings.sieve = Some(Endpoint {
        host: "sieve.example.com".to_owned(),
        port: 4190,
        security: Security::StartTls,
    });
    fx.storage
        .clone()
        .set_account_settings(account, &ServerSettings::Imap(settings))
        .unwrap();
    let mut services = fx.services();
    services.sieve = Box::new(sieve.clone());
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    release.send(()).unwrap();
    let harness = Harness {
        _fx: fx,
        engine,
        events,
        account,
    };
    harness.until_idle();
    harness
}

#[test]
fn an_account_without_a_script_has_no_rules_and_an_off_reply() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    assert_eq!(
        harness.rules(),
        RuleSet {
            host: RuleHost::Sieve,
            rules: Vec::new(),
            editable: true,
        }
    );
    assert_eq!(harness.vacation().unwrap(), Vacation::default());
    assert!(sieve.calls().is_empty());
}

#[test]
fn set_rules_writes_one_checked_script_and_announces_what_it_holds() {
    let sieve = Server::offering(EXTENSIONS);
    sieve.add("other", false, "keep;\r\n");
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");
    let rules = vec![
        rule(
            "Invoices",
            vec![RuleAction::MarkRead, RuleAction::MoveTo(archive)],
        ),
        rule("Junk", vec![RuleAction::Delete]),
    ];

    harness.set_rules(rules.clone()).unwrap();

    assert_eq!(
        sieve.calls(),
        ["check", "put fluxmail", "activate fluxmail"]
    );
    let script = sieve.script("fluxmail").unwrap();
    assert!(script.active);
    assert!(script.content.starts_with("# FluxMail rules v1"));
    assert!(script.content.contains("fileinto \"Archive\";"));
    assert!(script.content.contains("fileinto \"Trash\";"));
    let other = sieve.script("other").unwrap();
    assert!(!other.active);
    assert_eq!(other.content, "keep;\r\n");
    let events = harness.drain();
    assert!(events.contains(&harness.rules_event(rules.clone(), RuleHost::Sieve)));
    assert!(events.contains(&Event::VacationChanged {
        account: harness.account,
        vacation: Vacation::default(),
    }));
    assert!(events.contains(&Event::SieveScriptsChanged {
        account: harness.account,
        scripts: vec![
            script,
            fluxmail_proto::SieveScript {
                name: "other".to_owned(),
                active: false,
                content: "keep;\r\n".to_owned(),
            },
        ],
    }));
    assert_eq!(harness.rules().rules, rules);
}

#[test]
fn folders_are_named_as_sieve_names_them_and_read_back_as_mailboxes() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    let apple = harness.mailbox("&AOQ-pfel");
    let rules = vec![rule(
        "Apples",
        vec![RuleAction::CopyTo(apple), RuleAction::MoveTo(apple)],
    )];

    harness.set_rules(rules.clone()).unwrap();

    let content = sieve.script("fluxmail").unwrap().content;
    assert!(content.contains("fileinto :copy \"äpfel\";"), "{content}");
    assert!(content.contains("fileinto \"äpfel\";"), "{content}");
    assert_eq!(harness.rules().rules, rules);
}

/// A server's Sieve may name folders in modified UTF-7 (Cyrus) without
/// saying so: the script asks which name is there.
#[test]
fn a_folder_with_two_names_is_filed_in_by_the_one_the_server_has() {
    let offered = [EXTENSIONS, &["mailbox"]].concat();
    let sieve = Server::offering(&offered);
    let harness = start_sieve(&sieve);
    let apple = harness.mailbox("&AOQ-pfel");
    let rules = vec![rule("Apples", vec![RuleAction::MoveTo(apple)])];

    harness.set_rules(rules.clone()).unwrap();

    let content = sieve.script("fluxmail").unwrap().content;
    let choice = "if allof (not mailboxexists \"äpfel\", mailboxexists \"&AOQ-pfel\") {\r\n        fileinto \"&AOQ-pfel\";\r\n    } else {\r\n        fileinto :create \"äpfel\";\r\n    }";
    assert!(content.contains(choice), "{content}");
    assert_eq!(harness.rules().rules, rules);

    // What an earlier version wrote is still FluxMail's, and the same rules.
    let earlier = content.replace(choice, "fileinto :create \"äpfel\";");
    let sieve = Server::offering(&offered);
    sieve.add("fluxmail", true, &earlier);
    let harness = start_sieve(&sieve);
    let apple = harness.mailbox("&AOQ-pfel");
    assert_eq!(
        harness.rules(),
        RuleSet {
            host: RuleHost::Sieve,
            rules: vec![rule("Apples", vec![RuleAction::MoveTo(apple)])],
            editable: true,
        }
    );

    // Cyrus 3.0 tests for another name than it files in.
    for (name, asks) in [
        ("Cyrus timsieved v3.0.18-Debian-3.0.18", false),
        ("Cyrus timsieved (Murder) 3.0.8", false),
        ("Cyrus timsieved 3.8.4", true),
    ] {
        let sieve = Server::offering(&offered);
        sieve.implementation(name);
        let harness = start_sieve(&sieve);
        let apple = harness.mailbox("&AOQ-pfel");
        harness
            .set_rules(vec![rule("Apples", vec![RuleAction::MoveTo(apple)])])
            .unwrap();
        let content = sieve.script("fluxmail").unwrap().content;
        assert_eq!(content.contains("mailboxexists"), asks, "{name}: {content}");
        assert!(
            content.contains("fileinto :create \"äpfel\";"),
            "{name}: {content}"
        );
    }
}

#[test]
fn a_rule_naming_a_folder_the_account_lacks_is_invalid_and_changes_nothing() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    let rules = vec![rule(
        "Lost",
        vec![RuleAction::MoveTo(MailboxId::new(9_999))],
    )];

    let error = failure(harness.set_rules(rules).unwrap_err());

    assert_eq!(error.kind, FailureKind::InvalidInput);
    assert!(error.message.contains("Lost"), "{}", error.message);
    assert!(sieve.calls().is_empty());
    assert!(
        !harness
            .drain()
            .iter()
            .any(|event| matches!(event, Event::RulesChanged { .. }))
    );
}

#[test]
fn a_rule_the_servers_sieve_cannot_run_is_unsupported_and_changes_nothing() {
    let sieve = Server::offering(&["vacation"]);
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");

    let error = failure(
        harness
            .set_rules(vec![rule("Filing", vec![RuleAction::MoveTo(archive)])])
            .unwrap_err(),
    );

    assert_eq!(error.kind, FailureKind::Unsupported);
    assert!(error.message.contains("fileinto"), "{}", error.message);
    assert!(sieve.calls().is_empty());
    assert!(sieve.script("fluxmail").is_none());
}

#[test]
fn the_reply_and_the_rules_share_one_script_and_keep_each_other() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");
    let rules = vec![rule("Filing", vec![RuleAction::MoveTo(archive)])];

    harness.set_vacation(away()).unwrap();
    assert_eq!(harness.vacation().unwrap(), away());
    assert!(harness.rules().rules.is_empty());
    harness.drain();

    harness.set_rules(rules.clone()).unwrap();
    assert_eq!(harness.vacation().unwrap(), away());
    assert_eq!(harness.rules().rules, rules);
    let events = harness.drain();
    assert!(events.contains(&Event::VacationChanged {
        account: harness.account,
        vacation: away(),
    }));

    let off = Vacation {
        enabled: false,
        ..away()
    };
    harness.set_vacation(off.clone()).unwrap();
    assert_eq!(harness.vacation().unwrap(), off);
    assert_eq!(harness.rules().rules, rules);
    assert!(harness.drain().contains(&Event::VacationChanged {
        account: harness.account,
        vacation: off,
    }));
    assert_eq!(
        sieve.calls(),
        [
            "check",
            "put fluxmail",
            "activate fluxmail",
            "check",
            "put fluxmail",
            "activate fluxmail",
            "check",
            "put fluxmail",
            "activate fluxmail",
        ]
    );
}

#[test]
fn what_the_server_warns_about_in_a_stored_script_is_announced_once() {
    let sieve = Server::offering(EXTENSIONS);
    sieve.warn_about_scripts(&["line 3: redundant action"]);
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");
    let rules = vec![rule("Filing", vec![RuleAction::MoveTo(archive)])];

    harness.set_rules(rules.clone()).unwrap();

    let events = harness.drain();
    let warned: Vec<&Event> = events
        .iter()
        .filter(|event| matches!(event, Event::SieveWarnings { .. }))
        .collect();
    assert_eq!(
        warned,
        [&Event::SieveWarnings {
            account: harness.account,
            script: "fluxmail".to_owned(),
            warnings: vec!["line 3: redundant action".to_owned()],
        }],
        "the check and the store warned about the same line"
    );
    let rules_changed = events
        .iter()
        .position(|event| matches!(event, Event::RulesChanged { .. }));
    let warnings = events
        .iter()
        .position(|event| matches!(event, Event::SieveWarnings { .. }));
    assert!(rules_changed < warnings, "{events:?}");
    assert_eq!(
        harness.rules().rules,
        rules,
        "a script with warnings is stored"
    );

    let quiet = Server::offering(EXTENSIONS);
    let harness = start_sieve(&quiet);
    harness.set_vacation(away()).unwrap();
    assert!(
        !harness
            .drain()
            .iter()
            .any(|event| matches!(event, Event::SieveWarnings { .. }))
    );
}

#[test]
fn the_server_is_asked_for_room_before_the_script_is_uploaded() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    harness.set_vacation(away()).unwrap();
    let content = sieve.script("fluxmail").unwrap().content;
    assert_eq!(sieve.spaces(), [("fluxmail".to_owned(), content.len())]);

    let full = Server::offering(EXTENSIONS);
    full.fill_quota();
    let harness = start_sieve(&full);
    let error = failure(harness.set_vacation(away()).unwrap_err());
    assert_eq!(error.kind, FailureKind::QuotaExceeded);
    assert_eq!(full.spaces().len(), 1);
    assert_eq!(full.calls(), ["check"], "a full quota costs no upload");
    assert!(full.script("fluxmail").is_none());
}

#[test]
fn a_script_somebody_else_made_active_reads_as_rules_where_it_can() {
    let theirs = "require [\"fileinto\"];\r\nif header :contains \"subject\" \"x\" {\r\n    fileinto \"Archive\";\r\n    stop;\r\n}\r\ndiscard;\r\n";
    let sieve = Server::offering(EXTENSIONS);
    sieve.add("main", true, theirs);
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");

    let read = harness.rules();
    assert_eq!(read.host, RuleHost::Sieve);
    assert!(read.editable);
    let [filing, dropping] = &read.rules[..] else {
        panic!("two rules: {:?}", read.rules);
    };
    assert_eq!(filing.actions, [RuleAction::MoveTo(archive)]);
    assert!(filing.stop);
    assert_eq!(dropping.actions, [RuleAction::Discard]);
    assert!(dropping.conditions.is_empty());
    assert!(sieve.calls().is_empty());

    // What reads as rules is rewritten as FluxMail's script when they change.
    let mut changed = read.rules.clone();
    changed.pop();
    harness.set_rules(changed.clone()).unwrap();
    let script = sieve.script("main").unwrap();
    assert!(script.active);
    assert!(script.content.starts_with("# FluxMail rules v1"));
    assert!(!script.content.contains("discard"));
    assert_eq!(harness.rules().rules, changed);
}

#[test]
fn a_script_somebody_else_made_active_with_more_than_rules_say_is_never_replaced() {
    let foreign = "require [\"fileinto\", \"variables\"];\r\nset \"folder\" \"X\";\r\nif header :contains \"subject\" \"x\" {\r\n    fileinto \"${folder}\";\r\n}\r\n";
    let sieve = Server::offering(EXTENSIONS);
    sieve.add("main", true, foreign);
    let harness = start_sieve(&sieve);
    let archive = harness.mailbox("Archive");

    assert_eq!(
        harness.rules(),
        RuleSet {
            host: RuleHost::Sieve,
            rules: Vec::new(),
            editable: false,
        }
    );
    for result in [
        harness.set_rules(vec![rule("New", vec![RuleAction::MoveTo(archive)])]),
        harness.set_vacation(away()),
        harness.vacation().map(drop),
    ] {
        let error = failure(result.unwrap_err());
        assert_eq!(error.kind, FailureKind::Unsupported);
        assert!(
            error.message.contains("not written by FluxMail"),
            "{}",
            error.message
        );
    }
    assert!(sieve.calls().is_empty());
    let kept = sieve.script("main").unwrap();
    assert!(kept.active);
    assert_eq!(kept.content, foreign);
}

#[test]
fn activating_a_foreign_script_makes_the_rules_read_only() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    harness
        .set_rules(vec![rule("Mine", vec![RuleAction::Flag])])
        .unwrap();
    harness.drain();

    harness
        .engine
        .execute(Command::PutSieveScript {
            account: harness.account,
            script: fluxmail_proto::SieveScript {
                name: "theirs".to_owned(),
                active: true,
                content: "keep;\r\n".to_owned(),
            },
        })
        .unwrap();

    let events = harness.drain();
    assert!(events.contains(&Event::RulesChanged {
        account: harness.account,
        rules: RuleSet {
            host: RuleHost::Sieve,
            rules: Vec::new(),
            editable: false,
        },
    }));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::VacationChanged { .. }))
    );
    assert!(!harness.rules().editable);
}

#[test]
fn flux_mails_script_is_found_whatever_its_name_and_updated_in_place() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    harness
        .set_rules(vec![rule("Mine", vec![RuleAction::Flag])])
        .unwrap();

    harness
        .engine
        .execute(Command::RenameSieveScript {
            account: harness.account,
            from: "fluxmail".to_owned(),
            to: "mine".to_owned(),
        })
        .unwrap();
    harness.set_vacation(away()).unwrap();

    assert!(sieve.script("fluxmail").is_none());
    let script = sieve.script("mine").unwrap();
    assert!(script.active);
    assert!(script.content.contains("vacation :days 1"));
    assert!(script.content.contains("# rule \"Mine\""));
    assert_eq!(
        sieve.calls(),
        [
            "check",
            "put fluxmail",
            "activate fluxmail",
            "rename fluxmail mine",
            "check",
            "put mine",
            "activate mine",
        ]
    );
}

#[test]
fn an_inactive_script_called_fluxmail_is_taken_over() {
    let sieve = Server::offering(EXTENSIONS);
    sieve.add("fluxmail", false, "# FluxMail rules v1\r\n");
    let harness = start_sieve(&sieve);
    assert!(harness.rules().editable);

    harness
        .set_rules(vec![rule("Mine", vec![RuleAction::Flag])])
        .unwrap();

    assert!(sieve.script("fluxmail").unwrap().active);
}

#[test]
fn the_servers_message_for_a_script_it_refuses_reaches_the_caller() {
    let sieve = Server::offering(EXTENSIONS);
    let harness = start_sieve(&sieve);
    sieve.refuse_scripts("line 4: unknown command \"foo\"");

    let by_rules = failure(
        harness
            .set_rules(vec![rule("Mine", vec![RuleAction::Flag])])
            .unwrap_err(),
    );
    let by_reply = failure(harness.set_vacation(away()).unwrap_err());
    let by_script = failure(
        harness
            .engine
            .execute(Command::PutSieveScript {
                account: harness.account,
                script: fluxmail_proto::SieveScript {
                    name: "typed".to_owned(),
                    active: true,
                    content: "foo;\r\n".to_owned(),
                },
            })
            .unwrap_err(),
    );

    for error in [by_rules, by_reply, by_script] {
        assert_eq!(error.kind, FailureKind::InvalidInput);
        assert!(
            error.message.contains("line 4: unknown command \"foo\""),
            "{}",
            error.message
        );
    }
    assert_eq!(sieve.calls(), ["check", "check", "check"]);
    assert!(sieve.script("fluxmail").is_none());
    assert!(sieve.script("typed").is_none());
}

#[test]
fn a_server_that_predates_checkscript_stores_the_script_unchecked() {
    let sieve = Server::legacy(EXTENSIONS);
    let harness = start_sieve(&sieve);

    harness
        .set_rules(vec![rule("Mine", vec![RuleAction::Flag])])
        .unwrap();

    assert_eq!(
        sieve.calls(),
        ["check", "put fluxmail", "activate fluxmail"]
    );
    assert!(sieve.script("fluxmail").unwrap().active);
}

#[test]
fn renaming_a_script_keeps_it_active_and_announces_the_scripts() {
    let sieve = Server::offering(EXTENSIONS);
    sieve.add("old", true, "keep;\r\n");
    let harness = start_sieve(&sieve);
    harness.drain();

    harness
        .engine
        .execute(Command::RenameSieveScript {
            account: harness.account,
            from: "old".to_owned(),
            to: "new".to_owned(),
        })
        .unwrap();

    assert!(harness.drain().contains(&Event::SieveScriptsChanged {
        account: harness.account,
        scripts: vec![fluxmail_proto::SieveScript {
            name: "new".to_owned(),
            active: true,
            content: "keep;\r\n".to_owned(),
        }],
    }));
    assert!(sieve.script("old").is_none());
    let taken = harness
        .engine
        .execute(Command::RenameSieveScript {
            account: harness.account,
            from: "missing".to_owned(),
            to: "new".to_owned(),
        })
        .unwrap_err();
    assert!(matches!(taken, Error::Remote(_)), "{taken:?}");
}

// ------------------------------------------------------------ local host

/// A running engine for an IMAP account with no ManageSieve server, so that
/// the engine keeps and runs its rules.
fn start_local() -> Harness {
    let rig = Rig::new(rig::server());
    let harness = Harness {
        events: rig.events.clone(),
        engine: rig.engine,
        account: rig.account,
        _fx: rig.fx,
    };
    harness.drain();
    harness
}

fn local_set(rules: Vec<Rule>) -> RuleSet {
    RuleSet {
        host: RuleHost::Local,
        rules,
        editable: true,
    }
}

#[test]
fn an_account_without_a_rules_server_keeps_its_rules_here() {
    let harness = start_local();
    assert_eq!(harness.rules(), local_set(Vec::new()));

    let archive = harness.mailbox("Archive");
    let filing = rule("Filing", vec![RuleAction::MoveTo(archive)]);
    harness.set_rules(vec![filing.clone()]).unwrap();
    assert_eq!(
        harness.drain(),
        vec![harness.rules_event(vec![filing.clone()], RuleHost::Local)]
    );
    assert_eq!(harness.rules(), local_set(vec![filing]));

    harness.set_rules(Vec::new()).unwrap();
    assert_eq!(harness.rules(), local_set(Vec::new()));
}

#[test]
fn local_rules_that_file_mail_where_the_account_has_no_mailbox_change_nothing() {
    let harness = start_local();
    let archive = harness.mailbox("Archive");
    let kept = rule("Filing", vec![RuleAction::CopyTo(archive)]);
    harness.set_rules(vec![kept.clone()]).unwrap();
    harness.drain();

    let nowhere = rule("Lost", vec![RuleAction::MoveTo(MailboxId::new(9_999))]);
    let refused = harness.set_rules(vec![kept.clone(), nowhere]).unwrap_err();
    assert_eq!(failure(refused).kind, FailureKind::InvalidInput);
    assert_eq!(harness.rules(), local_set(vec![kept]));
    assert!(harness.drain().is_empty());
}

#[test]
fn local_rules_the_engine_cannot_run_are_refused_and_change_nothing() {
    let harness = start_local();
    let archive = harness.mailbox("Archive");
    let kept = rule("Filing", vec![RuleAction::CopyTo(archive)]);
    harness.set_rules(vec![kept.clone()]).unwrap();
    harness.drain();

    let broken_pattern = Rule {
        conditions: vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Regex,
            value: "(unclosed".to_owned(),
            negated: false,
        })],
        ..rule("Pattern", vec![RuleAction::MarkRead])
    };
    assert_eq!(
        failure(
            harness
                .set_rules(vec![kept.clone(), broken_pattern])
                .unwrap_err()
        )
        .kind,
        FailureKind::InvalidInput,
        "a regular expression that does not compile"
    );
    for action in [
        RuleAction::Reject("No.".to_owned()),
        RuleAction::Ereject("No.".to_owned()),
        RuleAction::AddHeader {
            name: "X-Flux".to_owned(),
            value: "1".to_owned(),
            last: false,
        },
        RuleAction::DeleteHeader {
            name: "X-Flux".to_owned(),
            value: None,
        },
    ] {
        let refused = harness
            .set_rules(vec![kept.clone(), rule("Server only", vec![action])])
            .unwrap_err();
        assert_eq!(failure(refused).kind, FailureKind::Unsupported);
    }
    assert_eq!(harness.rules(), local_set(vec![kept]));
    assert!(harness.drain().is_empty());

    // What the engine can do locally is kept, new conditions and actions included.
    let local = Rule {
        conditions: vec![
            RuleCondition::EnvelopeFrom(TextMatch {
                how: MatchKind::Matches,
                value: "*@example.org".to_owned(),
                negated: false,
            }),
            RuleCondition::SpamScore {
                at_least: 5,
                negated: false,
            },
            RuleCondition::Virus { negated: true },
            RuleCondition::Duplicate {
                header: None,
                seconds: Some(60),
                negated: false,
            },
        ],
        ..rule(
            "Local",
            vec![
                RuleAction::Discard,
                RuleAction::Redirect(EmailAddress::parse("a@example.org").unwrap()),
                RuleAction::ForwardAsAttachment(EmailAddress::parse("b@example.org").unwrap()),
                RuleAction::Notify {
                    to: EmailAddress::parse("c@example.org").unwrap(),
                    message: None,
                },
            ],
        )
    };
    harness.set_rules(vec![local.clone()]).unwrap();
    assert_eq!(harness.rules(), local_set(vec![local]));
}

#[test]
fn a_local_automatic_reply_cannot_file_a_copy_in_a_folder() {
    let harness = start_local();
    let mut filing = away();
    filing.fcc = Some(harness.mailbox("Archive"));
    let refused = harness.set_vacation(filing).unwrap_err();
    assert_eq!(failure(refused).kind, FailureKind::Unsupported);
    let mut both = away();
    both.days = Some(1);
    both.seconds = Some(60);
    assert_eq!(
        failure(harness.set_vacation(both).unwrap_err()).kind,
        FailureKind::InvalidInput
    );
    let mut never = away();
    never.seconds = Some(0);
    assert_eq!(
        failure(harness.set_vacation(never).unwrap_err()).kind,
        FailureKind::InvalidInput
    );
    assert_eq!(harness.vacation().unwrap(), Vacation::default());
    assert!(harness.drain().is_empty());
}

#[test]
fn the_local_automatic_reply_is_kept_and_a_changed_one_answers_everybody_again() {
    let harness = start_local();
    assert_eq!(harness.vacation().unwrap(), Vacation::default());
    let mut storage = harness._fx.storage.clone();

    harness.set_vacation(away()).unwrap();
    assert_eq!(
        harness.drain(),
        vec![Event::VacationChanged {
            account: harness.account,
            vacation: away(),
        }]
    );
    assert_eq!(harness.vacation().unwrap(), away());

    storage
        .record_vacation_reply(harness.account, "bob@example.org", 1_764_000_000)
        .unwrap();
    // The same reply again changes nothing about whom it went to.
    harness.set_vacation(away()).unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(harness.account, "bob@example.org")
            .unwrap(),
        Some(1_764_000_000)
    );
    // New words: everybody gets them.
    let mut changed = away();
    changed.text = "Back on Tuesday.".to_owned();
    harness.set_vacation(changed.clone()).unwrap();
    assert_eq!(harness.vacation().unwrap(), changed);
    assert_eq!(
        storage
            .vacation_reply_sent(harness.account, "bob@example.org")
            .unwrap(),
        None
    );
}

#[test]
fn a_local_automatic_reply_that_cannot_work_is_refused() {
    let harness = start_local();
    let mut never = away();
    never.days = Some(0);
    let mut backwards = away();
    backwards.from = Some(1_765_152_000);
    backwards.until = Some(1_764_547_200);
    for vacation in [never, backwards] {
        let refused = harness.set_vacation(vacation).unwrap_err();
        assert_eq!(failure(refused).kind, FailureKind::InvalidInput);
    }
    assert_eq!(harness.vacation().unwrap(), Vacation::default());
    assert!(harness.drain().is_empty());
}

#[test]
fn the_host_follows_the_accounts_server() {
    let mut imap = imap_settings();
    assert_eq!(host(&ServerSettings::Imap(imap.clone()), None), Host::Local);
    imap.sieve = Some(Endpoint {
        host: "sieve.example.com".to_owned(),
        port: 4190,
        security: Security::StartTls,
    });
    assert_eq!(host(&ServerSettings::Imap(imap.clone()), None), Host::Sieve);
    let pop3 = ServerSettings::Pop3(Pop3Settings {
        incoming: imap.incoming,
        outgoing: imap.outgoing,
        username: imap.username,
        auth: imap.auth,
        retention: Pop3Retention::Keep,
        sieve: None,
    });
    assert_eq!(host(&pop3, None), Host::Local);
    let ServerSettings::Pop3(mut with_sieve) = pop3 else {
        panic!("not POP3");
    };
    with_sieve.sieve = imap.sieve.clone();
    let with_sieve = ServerSettings::Pop3(with_sieve);
    assert_eq!(host(&with_sieve, None), Host::Sieve);
    assert_eq!(with_sieve.sieve(), imap.sieve.as_ref());
    for store in stores() {
        assert_eq!(host(&store, None), Host::Server);
        assert_eq!(vacation_host(&store, None), Host::Server);
    }
}

fn stores() -> [ServerSettings; 3] {
    [
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.com/jmap".to_owned(),
            username: "ada@example.com".to_owned(),
            auth: Auth::Password,
            account_id: None,
        }),
        ServerSettings::Graph(fluxmail_proto::GraphSettings::default()),
    ]
}

#[test]
fn a_store_without_rules_or_replies_leaves_them_to_the_engine() {
    let both = StoreFeatures {
        rules: true,
        vacation: true,
        ..StoreFeatures::default()
    };
    let no_rules = StoreFeatures {
        rules: false,
        ..both
    };
    let no_vacation = StoreFeatures {
        vacation: false,
        ..both
    };
    for store in stores() {
        assert_eq!(host(&store, Some(both)), Host::Server);
        assert_eq!(vacation_host(&store, Some(both)), Host::Server);
        // Rules and the reply fall back one by one.
        assert_eq!(host(&store, Some(no_rules)), Host::Local);
        assert_eq!(vacation_host(&store, Some(no_rules)), Host::Server);
        assert_eq!(host(&store, Some(no_vacation)), Host::Server);
        assert_eq!(vacation_host(&store, Some(no_vacation)), Host::Local);
    }
    // An IMAP account does not care what a store offers.
    let imap = ServerSettings::Imap(imap_settings());
    assert_eq!(host(&imap, Some(no_rules)), Host::Local);
    assert_eq!(vacation_host(&imap, Some(both)), Host::Local);
}

#[test]
fn a_store_that_keeps_scripts_serves_the_script_commands_over_its_own_connection() {
    let scripts = Server::offering(EXTENSIONS);
    scripts.add("old", true, "keep;\r\n");
    let store = Store::new(true, true);
    store.state().scripts = Some(scripts.clone());
    let harness = start_store(&store);
    harness.drain();
    let script = |name: &str, active: bool| fluxmail_proto::SieveScript {
        name: name.to_owned(),
        active,
        content: "keep;\r\n".to_owned(),
    };

    let Response::SieveScripts(listed) = harness
        .engine
        .query(Query::SieveScripts {
            account: harness.account,
        })
        .unwrap()
    else {
        panic!("not scripts");
    };
    assert_eq!(listed, [script("old", true)]);

    let put = |script| {
        harness
            .engine
            .execute(Command::PutSieveScript {
                account: harness.account,
                script,
            })
            .unwrap();
    };
    put(script("extra", false));
    harness
        .engine
        .execute(Command::RenameSieveScript {
            account: harness.account,
            from: "extra".to_owned(),
            to: "spare".to_owned(),
        })
        .unwrap();
    harness.drain();
    harness
        .engine
        .execute(Command::ActivateSieveScript {
            account: harness.account,
            name: Some("spare".to_owned()),
        })
        .unwrap();
    assert!(harness.drain().contains(&Event::SieveScriptsChanged {
        account: harness.account,
        scripts: vec![script("old", false), script("spare", true)],
    }));
    harness
        .engine
        .execute(Command::DeleteSieveScript {
            account: harness.account,
            name: "old".to_owned(),
        })
        .unwrap();
    assert!(scripts.script("old").is_none());
    assert!(scripts.script("spare").unwrap().active);
    assert_eq!(
        scripts.calls(),
        [
            "check",
            "put extra",
            "rename extra spare",
            "activate spare",
            "delete old"
        ]
    );
}

#[test]
fn a_store_without_scripts_refuses_the_script_commands() {
    let store = Store::new(true, true);
    let harness = start_store(&store);
    harness.drain();
    let listed = harness
        .engine
        .query(Query::SieveScripts {
            account: harness.account,
        })
        .unwrap_err();
    assert_eq!(failure(listed).kind, FailureKind::Unsupported);
    let put = harness
        .engine
        .execute(Command::PutSieveScript {
            account: harness.account,
            script: fluxmail_proto::SieveScript {
                name: "main".to_owned(),
                active: true,
                content: "keep;\r\n".to_owned(),
            },
        })
        .unwrap_err();
    assert_eq!(failure(put).kind, FailureKind::Unsupported);
    assert!(harness.drain().is_empty());
}

#[test]
fn modified_utf7_names_decode_and_other_names_pass_through() {
    assert_eq!(sieve_name("&AOQ-pfel"), "äpfel");
    assert_eq!(sieve_name("Work/&ZeVnLIqe-"), "Work/日本語");
    assert_eq!(sieve_name("Tom &- Jerry"), "Tom & Jerry");
    assert_eq!(sieve_name("INBOX"), "INBOX");
    // Names a UTF8=ACCEPT session lists are UTF-8 already.
    assert_eq!(sieve_name("äpfel"), "äpfel");
    assert_eq!(sieve_name("R&D team"), "R&D team");
    assert_eq!(sieve_name("A&B-C"), "A&B-C");
}

// ------------------------------------------------------ a server's own rules

#[derive(Default)]
struct StoreState {
    features: StoreFeatures,
    rules: Vec<ServerRule>,
    vacation: Vacation,
    /// The rules and replies the server was asked to set, in order.
    set_rules_calls: Vec<Vec<ServerRule>>,
    set_vacation_calls: Vec<Vacation>,
    /// Refuses the next `set_rules` with this error.
    refusal: Option<RemoteError>,
    next_id: u32,
    gate: Option<GateReceiver<()>>,
    /// The scripts the server keeps for the account, when it keeps any.
    scripts: Option<Server>,
}

/// A JMAP-like server with an inbox, a folder `label-7` and a trash folder.
#[derive(Clone)]
struct Store(Arc<Mutex<StoreState>>);

impl Store {
    fn new(rules: bool, vacation: bool) -> Self {
        Self(Arc::new(Mutex::new(StoreState {
            features: StoreFeatures {
                rules,
                vacation,
                ..StoreFeatures::default()
            },
            ..StoreState::default()
        })))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.0.lock().unwrap()
    }
}

fn folder(id: &str, name: &str, role: Option<MailboxRole>) -> RemoteFolder {
    RemoteFolder {
        id: id.to_owned(),
        parent: None,
        name: name.to_owned(),
        role,
        total: 0,
        unread: 0,
        subscribed: true,
        color: None,
        shared: false,
        rights: None,
    }
}

fn unexpected<T>() -> Result<T, RemoteError> {
    Err(RemoteError::new(
        RemoteErrorKind::Protocol,
        "unexpected store operation",
    ))
}

impl StoreConnector for Store {
    fn connect(&self, _: &str, _: &Login<'_>) -> Result<Box<dyn StoreSession>, RemoteError> {
        let gate = self.state().gate.take();
        if let Some(gate) = gate {
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(Box::new(self.clone()))
    }
}

impl StoreSession for Store {
    fn features(&self) -> StoreFeatures {
        self.state().features
    }

    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        Ok(vec![
            folder("inbox", "Inbox", Some(MailboxRole::Inbox)),
            folder("label-7", "Label 7", None),
            folder("trash", "Trash", Some(MailboxRole::Trash)),
        ])
    }

    fn changes(&mut self, _: &str, _: Option<&str>, _: u32) -> Result<Delta, RemoteError> {
        Ok(Delta {
            state: "unchanged".into(),
            ..Delta::default()
        })
    }

    fn older(&mut self, _: &str, _: &str, _: u32) -> Result<BackfillPage, RemoteError> {
        unexpected()
    }

    fn fetch_raw(&mut self, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn fetch_part(&mut self, _: &str, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn set_flags(&mut self, _: &[crate::RemoteEdit]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn move_items(
        &mut self,
        _: &[String],
        _: &str,
        _: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn copy_items(&mut self, _: &[String], _: &str) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn destroy(&mut self, _: &[String], _: &str) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn unread_ids(&mut self, _: &str, _: i64) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn mark_read(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn create_folder(
        &mut self,
        _: Option<&str>,
        _: &str,
        _: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        unexpected()
    }

    fn rename_folder(&mut self, _: &str, _: Option<&str>, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn delete_folder(&mut self, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn set_subscribed(&mut self, _: &str, _: bool) -> Result<(), RemoteError> {
        unexpected()
    }

    fn append(
        &mut self,
        _: &str,
        _: &[u8],
        _: fluxmail_proto::MessageFlags,
        _: Option<i64>,
    ) -> Result<String, RemoteError> {
        unexpected()
    }

    fn submit(
        &mut self,
        _: &[u8],
        _: &crate::Envelope,
        _: Option<&str>,
    ) -> Result<(), RemoteError> {
        unexpected()
    }

    fn search(
        &mut self,
        _: Option<&str>,
        _: &fluxmail_proto::SearchCriteria,
        _: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        unexpected()
    }

    fn quota(&mut self) -> Result<Vec<fluxmail_proto::Quota>, RemoteError> {
        unexpected()
    }

    fn wait(&mut self, _: Duration) -> Result<IdleOutcome, RemoteError> {
        unexpected()
    }

    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        Ok(self.state().rules.clone())
    }

    fn set_rules(&mut self, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        let mut state = self.state();
        state.set_rules_calls.push(rules.to_vec());
        if let Some(refusal) = state.refusal.take() {
            return Err(refusal);
        }
        let mut stored = Vec::new();
        for rule in rules {
            let mut rule = rule.clone();
            if rule.id.is_none() {
                state.next_id += 1;
                rule.id = Some(format!("filter-{}", state.next_id));
            }
            stored.push(rule);
        }
        state.rules.clone_from(&stored);
        Ok(stored)
    }

    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        Ok(self.state().vacation.clone())
    }

    fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        let mut state = self.state();
        state.set_vacation_calls.push(vacation.clone());
        state.vacation = vacation.clone();
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn sieve(self: Box<Self>) -> Result<Box<dyn SieveSession>, RemoteError> {
        let scripts = self.state().scripts.clone();
        match scripts {
            Some(server) => Ok(server.session()),
            None => Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server keeps no Sieve scripts for the account",
            )),
        }
    }

    fn close(&mut self) {}
}

fn start_store(store: &Store) -> Harness {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    fx.storage
        .clone()
        .set_account_settings(
            account,
            &ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.com/jmap".to_owned(),
                username: "ada@example.com".to_owned(),
                auth: Auth::Password,
                account_id: None,
            }),
        )
        .unwrap();
    let (release, gate) = mpsc::channel();
    store.state().gate = Some(gate);
    let mut services = fx.services();
    services.jmap = Box::new(store.clone());
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    release.send(()).unwrap();
    let harness = Harness {
        _fx: fx,
        engine,
        events,
        account,
    };
    harness.until_idle();
    harness
}

fn filter(id: Option<&str>, name: &str, actions: Vec<RuleAction<String>>) -> ServerRule {
    Rule {
        id: id.map(str::to_owned),
        name: name.to_owned(),
        enabled: true,
        all: true,
        conditions: vec![RuleCondition::HasAttachment],
        actions,
        stop: false,
    }
}

#[test]
fn a_servers_rules_are_read_with_its_folder_ids_as_mailboxes() {
    let store = Store::new(true, true);
    store.state().rules = vec![filter(
        Some("filter-1"),
        "Labelled",
        vec![RuleAction::MoveTo("label-7".to_owned()), RuleAction::Delete],
    )];
    let harness = start_store(&store);
    let label = harness.mailbox("Label 7");

    assert_eq!(
        harness.rules(),
        RuleSet {
            host: RuleHost::Server,
            rules: vec![Rule {
                id: Some("filter-1".to_owned()),
                name: "Labelled".to_owned(),
                enabled: true,
                all: true,
                conditions: vec![RuleCondition::HasAttachment],
                actions: vec![RuleAction::MoveTo(label), RuleAction::Delete],
                stop: false,
            }],
            editable: true,
        }
    );
}

#[test]
fn set_rules_sends_the_servers_folder_ids_and_announces_what_the_server_stored() {
    let store = Store::new(true, true);
    let harness = start_store(&store);
    let label = harness.mailbox("Label 7");
    let trash = harness.mailbox("Trash");
    let rules = vec![
        rule("New", vec![RuleAction::MoveTo(label)]),
        Rule {
            id: Some("filter-old".to_owned()),
            ..rule("Old", vec![RuleAction::CopyTo(trash), RuleAction::MarkRead])
        },
    ];

    harness.set_rules(rules.clone()).unwrap();

    let sent = store.state().set_rules_calls.clone();
    assert_eq!(sent.len(), 1);
    let [new, old] = &sent[0][..] else {
        panic!("two rules were sent");
    };
    assert_eq!(new.id, None);
    assert_eq!(new.actions, [RuleAction::MoveTo("label-7".to_owned())]);
    assert_eq!(old.id.as_deref(), Some("filter-old"));
    assert_eq!(
        old.actions,
        [RuleAction::CopyTo("trash".to_owned()), RuleAction::MarkRead]
    );
    let stored = vec![
        Rule {
            id: Some("filter-1".to_owned()),
            ..rules[0].clone()
        },
        rules[1].clone(),
    ];
    assert!(
        harness
            .drain()
            .contains(&harness.rules_event(stored.clone(), RuleHost::Server))
    );
    assert_eq!(harness.rules().rules, stored);
}

#[test]
fn a_rule_naming_a_folder_the_account_lacks_is_refused_before_the_server_is_asked() {
    let store = Store::new(true, true);
    let harness = start_store(&store);

    let error = failure(
        harness
            .set_rules(vec![rule(
                "Lost",
                vec![RuleAction::MoveTo(MailboxId::new(9_999))],
            )])
            .unwrap_err(),
    );

    assert_eq!(error.kind, FailureKind::InvalidInput);
    assert!(store.state().set_rules_calls.is_empty());
}

#[test]
fn a_rule_the_server_cannot_express_is_unsupported_and_announces_nothing() {
    let store = Store::new(true, true);
    store.state().refusal = Some(RemoteError::new(
        RemoteErrorKind::Unsupported,
        "Gmail filters cannot hold a body test",
    ));
    let harness = start_store(&store);
    let label = harness.mailbox("Label 7");

    let error = failure(
        harness
            .set_rules(vec![rule("Body", vec![RuleAction::MoveTo(label)])])
            .unwrap_err(),
    );

    assert_eq!(error.kind, FailureKind::Unsupported);
    assert!(error.message.contains("body test"), "{}", error.message);
    assert!(
        !harness
            .drain()
            .iter()
            .any(|event| matches!(event, Event::RulesChanged { .. }))
    );
    assert!(harness.rules().rules.is_empty());
}

#[test]
fn a_server_rule_in_a_folder_this_device_has_not_synced_is_an_error_not_a_gap() {
    let store = Store::new(true, true);
    store.state().rules = vec![filter(
        Some("filter-1"),
        "Ghost",
        vec![RuleAction::MoveTo("ghost-folder".to_owned())],
    )];
    let harness = start_store(&store);

    let error = failure(
        harness
            .engine
            .query(Query::Rules {
                account: harness.account,
            })
            .unwrap_err(),
    );

    assert_eq!(error.kind, FailureKind::Unavailable);
    assert!(error.message.contains("ghost-folder"), "{}", error.message);
}

#[test]
fn a_servers_automatic_reply_is_read_set_and_announced() {
    let store = Store::new(true, true);
    let harness = start_store(&store);
    assert_eq!(harness.vacation().unwrap(), Vacation::default());

    harness.set_vacation(away()).unwrap();

    assert_eq!(store.state().set_vacation_calls, [away()]);
    assert!(harness.drain().contains(&Event::VacationChanged {
        account: harness.account,
        vacation: away(),
    }));
    assert_eq!(harness.vacation().unwrap(), away());
}

#[test]
fn a_store_without_rules_leaves_them_to_the_engine_and_asks_the_server_nothing() {
    let store = Store::new(false, true);
    let harness = start_store(&store);
    let label = harness.mailbox("Label 7");

    assert_eq!(harness.rules(), local_set(Vec::new()));
    let filing = rule("Filing", vec![RuleAction::MoveTo(label)]);
    harness.set_rules(vec![filing.clone()]).unwrap();
    assert_eq!(
        harness.drain(),
        vec![harness.rules_event(vec![filing.clone()], RuleHost::Local)]
    );
    assert_eq!(harness.rules(), local_set(vec![filing]));

    // The reply is the server's: only the rules fell back.
    harness.set_vacation(away()).unwrap();
    assert_eq!(harness.vacation().unwrap(), away());
    let state = store.state();
    assert!(state.set_rules_calls.is_empty());
    assert_eq!(state.set_vacation_calls, [away()]);
}

#[test]
fn a_store_without_automatic_replies_leaves_the_reply_to_the_engine() {
    let store = Store::new(true, false);
    let harness = start_store(&store);
    assert_eq!(harness.vacation().unwrap(), Vacation::default());

    harness.set_vacation(away()).unwrap();
    assert!(harness.drain().contains(&Event::VacationChanged {
        account: harness.account,
        vacation: away(),
    }));
    assert_eq!(harness.vacation().unwrap(), away());
    assert_eq!(
        harness
            ._fx
            .storage
            .clone()
            .local_rules(harness.account)
            .unwrap()
            .vacation,
        away()
    );

    // The rules are the server's: only the reply fell back.
    assert_eq!(harness.rules().host, RuleHost::Server);
    let state = store.state();
    assert!(state.set_vacation_calls.is_empty());
}

#[test]
fn a_store_without_either_runs_both_here() {
    let store = Store::new(false, false);
    let harness = start_store(&store);
    let label = harness.mailbox("Label 7");

    assert_eq!(harness.rules(), local_set(Vec::new()));
    harness
        .set_rules(vec![rule("Filing", vec![RuleAction::MoveTo(label)])])
        .unwrap();
    harness.set_vacation(away()).unwrap();
    assert_eq!(harness.vacation().unwrap(), away());
    let state = store.state();
    assert!(state.set_rules_calls.is_empty());
    assert!(state.set_vacation_calls.is_empty());
}
