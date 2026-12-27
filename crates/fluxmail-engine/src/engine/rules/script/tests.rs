use fluxmail_proto::EmailAddress;
use fluxmail_proto::{IdentityId, Rule};

use super::*;

const TRASH: &str = "Trash";

fn offered(extensions: &[&str]) -> SieveCapabilities {
    SieveCapabilities {
        version: Some("1.0".to_owned()),
        extensions: extensions.iter().map(|name| (*name).to_owned()).collect(),
        ..SieveCapabilities::default()
    }
}

/// A server with every extension the generator can use.
fn everything() -> SieveCapabilities {
    offered(&[
        "fileinto",
        "copy",
        "imap4flags",
        "body",
        "mime",
        "vacation",
        "date",
        "relational",
        "comparator-i;unicode-casemap",
    ])
}

/// A server with the fewest extensions that run every condition and action
/// but a copy: no `mime`, no Unicode comparator.
fn plain() -> SieveCapabilities {
    offered(&[
        "fileinto",
        "copy",
        "imap4flags",
        "body",
        "vacation",
        "date",
        "relational",
    ])
}

fn text(how: MatchKind, value: &str, negated: bool) -> TextMatch {
    TextMatch {
        how,
        value: value.to_owned(),
        negated,
    }
}

fn base() -> ServerRule {
    Rule {
        id: None,
        name: "Rule".to_owned(),
        enabled: true,
        all: true,
        conditions: Vec::new(),
        actions: vec![RuleAction::MarkRead],
        stop: false,
    }
}

fn script_of(rules: Vec<ServerRule>) -> Script {
    Script {
        rules,
        vacation: Vacation::default(),
    }
}

/// The identities of the account the tests write scripts for.
const IDENTITIES: [(IdentityId, &str); 2] = [
    (IdentityId::new(1), "ada@example.com"),
    (IdentityId::new(2), "alias@example.com"),
];

fn with_identities<T>(use_account: impl FnOnce(&Account<'_>) -> T) -> T {
    let identities: Vec<(IdentityId, String)> = IDENTITIES
        .iter()
        .map(|(id, address)| (*id, (*address).to_owned()))
        .collect();
    use_account(&Account {
        folders: &[],
        trash: Some(TRASH),
        identities: &identities,
    })
}

/// The account with trash and no identities.
fn account() -> Account<'static> {
    Account {
        folders: &[],
        trash: Some(TRASH),
        identities: &[],
    }
}

fn written(script: &Script, capabilities: &SieveCapabilities) -> String {
    generate(script, capabilities, &account()).unwrap()
}

fn read_back(script: &Script, capabilities: &SieveCapabilities) -> Script {
    let source = written(script, capabilities);
    parse(&source, &account()).unwrap_or_else(|| panic!("the script reads as foreign:\n{source}"))
}

fn refusal(script: &Script, capabilities: &SieveCapabilities) -> Refusal {
    generate(script, capabilities, &account()).unwrap_err()
}

fn address(text: &str) -> EmailAddress {
    EmailAddress::parse(text).unwrap()
}

fn every_condition() -> Vec<RuleCondition> {
    let mut conditions = Vec::new();
    for how in [MatchKind::Contains, MatchKind::Is] {
        for negated in [false, true] {
            conditions.push(RuleCondition::From(text(
                how,
                "billing@example.com",
                negated,
            )));
            conditions.push(RuleCondition::To(text(how, "ada@example.com", negated)));
            conditions.push(RuleCondition::Subject(text(
                how,
                "Rechnung \"März\"",
                negated,
            )));
            conditions.push(RuleCondition::Body(text(how, "unsubscribe", negated)));
            conditions.push(RuleCondition::Header {
                name: "X-Mailer".to_owned(),
                value: text(how, "Mailchimp", negated),
            });
        }
    }
    conditions.push(RuleCondition::LargerThan(100_000));
    conditions.push(RuleCondition::SmallerThan(2_048));
    conditions.push(RuleCondition::HasAttachment);
    conditions
}

#[test]
fn every_condition_reads_back_as_written() {
    for capabilities in [everything(), plain()] {
        for condition in every_condition() {
            let script = script_of(vec![Rule {
                conditions: vec![condition.clone()],
                ..base()
            }]);
            assert_eq!(read_back(&script, &capabilities), script, "{condition:?}");
        }
    }
}

#[test]
fn conditions_join_with_all_or_any() {
    for all in [true, false] {
        let script = script_of(vec![Rule {
            all,
            conditions: every_condition(),
            ..base()
        }]);
        assert_eq!(read_back(&script, &everything()), script);
    }
    let source = written(
        &script_of(vec![Rule {
            all: false,
            conditions: vec![RuleCondition::LargerThan(1), RuleCondition::SmallerThan(9)],
            ..base()
        }]),
        &everything(),
    );
    assert!(
        source.contains("if anyof (size :over 1, size :under 9) {"),
        "{source}"
    );
}

#[test]
fn a_rule_without_conditions_applies_to_every_message() {
    let script = script_of(vec![base()]);
    assert!(written(&script, &everything()).contains("if true {"));
    assert_eq!(read_back(&script, &everything()), script);
}

#[test]
fn every_action_reads_back_as_written() {
    let actions = vec![
        RuleAction::MarkRead,
        RuleAction::Flag,
        RuleAction::AddKeyword("$Label1".to_owned()),
        RuleAction::MoveTo("Rechnungen/Büro \"neu\" \\ alt".to_owned()),
        RuleAction::CopyTo("Archive".to_owned()),
        RuleAction::Forward(address("boss@example.com")),
        RuleAction::Delete,
    ];
    for stop in [false, true] {
        for action in &actions {
            let script = script_of(vec![Rule {
                actions: vec![action.clone()],
                stop,
                ..base()
            }]);
            assert_eq!(read_back(&script, &everything()), script, "{action:?}");
        }
        let script = script_of(vec![Rule {
            actions: actions.clone(),
            stop,
            ..base()
        }]);
        assert_eq!(read_back(&script, &everything()), script);
    }
}

#[test]
fn flags_are_set_before_the_message_is_filed() {
    let script = script_of(vec![Rule {
        actions: vec![
            RuleAction::MoveTo("Invoices".to_owned()),
            RuleAction::MarkRead,
            RuleAction::Forward(address("boss@example.com")),
            RuleAction::Flag,
        ],
        ..base()
    }]);
    let [read] = &read_back(&script, &everything()).rules[..] else {
        panic!("one rule");
    };
    assert_eq!(
        read.actions,
        [
            RuleAction::MarkRead,
            RuleAction::Flag,
            RuleAction::MoveTo("Invoices".to_owned()),
            RuleAction::Forward(address("boss@example.com")),
        ]
    );
}

#[test]
fn delete_and_a_move_to_the_trash_file_in_the_trash() {
    let script = script_of(vec![Rule {
        actions: vec![RuleAction::Delete],
        ..base()
    }]);
    assert!(written(&script, &everything()).contains("fileinto \"Trash\";"));
    let moved = script_of(vec![Rule {
        actions: vec![RuleAction::MoveTo(TRASH.to_owned())],
        ..base()
    }]);
    assert_eq!(read_back(&moved, &everything()), script);
}

#[test]
fn a_forward_keeps_the_message() {
    let script = script_of(vec![Rule {
        actions: vec![RuleAction::Forward(address("boss@example.com"))],
        stop: true,
        ..base()
    }]);
    let source = written(&script, &everything());
    assert!(
        source.contains("redirect :copy \"boss@example.com\";"),
        "{source}"
    );
}

#[test]
fn a_disabled_rule_is_kept_and_does_not_run() {
    let script = script_of(vec![
        Rule {
            enabled: false,
            conditions: vec![RuleCondition::LargerThan(5)],
            actions: vec![RuleAction::Flag, RuleAction::MoveTo("Big".to_owned())],
            stop: true,
            ..base()
        },
        Rule {
            enabled: false,
            ..base()
        },
        base(),
    ]);
    let source = written(&script, &everything());
    assert!(
        source.contains("if allof (false, allof (size :over 5)) {"),
        "{source}"
    );
    assert!(source.contains("if allof (false, true) {"), "{source}");
    assert_eq!(read_back(&script, &everything()), script);
}

#[test]
fn rules_keep_their_order_and_names() {
    let script = script_of(vec![
        Rule {
            name: "B".to_owned(),
            ..base()
        },
        Rule {
            name: String::new(),
            ..base()
        },
        Rule {
            name: "line\nbreak \"quoted\" \\ ünï".to_owned(),
            ..base()
        },
        Rule {
            name: "A".to_owned(),
            ..base()
        },
    ]);
    assert_eq!(read_back(&script, &plain()), script);
}

#[test]
fn text_with_quotes_backslashes_and_unicode_reads_back() {
    let script = script_of(vec![Rule {
        conditions: vec![RuleCondition::Subject(text(
            MatchKind::Contains,
            "a \"b\" \\ c; { } # 日本語 \u{1F600}",
            false,
        ))],
        ..base()
    }]);
    assert_eq!(read_back(&script, &everything()), script);
}

#[test]
fn a_sieve_comparator_is_used_where_the_server_has_it() {
    let script = script_of(vec![Rule {
        conditions: vec![
            RuleCondition::Subject(text(MatchKind::Contains, "invoice", false)),
            RuleCondition::Body(text(MatchKind::Contains, "paid", true)),
        ],
        ..base()
    }]);
    let unicode = written(&script, &everything());
    assert!(
        unicode
            .contains("header :comparator \"i;unicode-casemap\" :contains \"subject\" \"invoice\""),
        "{unicode}"
    );
    assert!(
        unicode.contains("not body :comparator \"i;unicode-casemap\" :contains :text \"paid\""),
        "{unicode}"
    );
    assert!(
        unicode.contains("\"comparator-i;unicode-casemap\""),
        "{unicode}"
    );
    let ascii = written(&script, &plain());
    assert!(
        ascii.contains("header :contains \"subject\" \"invoice\""),
        "{ascii}"
    );
    assert!(!ascii.contains("comparator"), "{ascii}");
}

#[test]
fn an_attachment_test_uses_mime_where_offered() {
    let script = script_of(vec![Rule {
        conditions: vec![RuleCondition::HasAttachment],
        ..base()
    }]);
    let mime = written(&script, &everything());
    assert!(
        mime.contains("header :mime :anychild :contains \"content-disposition\" \"attachment\""),
        "{mime}"
    );
    assert!(mime.contains("\"mime\""), "{mime}");
    let plain = written(&script, &plain());
    assert!(
        plain.contains("header :contains \"content-type\" \"multipart/mixed\""),
        "{plain}"
    );
    assert!(!plain.contains("\"mime\""), "{plain}");
}

#[test]
fn only_the_extensions_a_script_uses_are_required() {
    let script = script_of(vec![Rule {
        conditions: vec![RuleCondition::LargerThan(1)],
        actions: Vec::new(),
        stop: true,
        ..base()
    }]);
    assert!(!written(&script, &everything()).contains("require"));
    let script = script_of(vec![Rule {
        actions: vec![RuleAction::MarkRead],
        ..base()
    }]);
    assert!(
        written(&script, &everything()).contains("\r\nrequire [\"imap4flags\"];\r\n"),
        "{}",
        written(&script, &everything())
    );
}

#[test]
fn the_script_is_marked_as_flux_mail_s_and_uses_crlf() {
    let source = written(&script_of(vec![base()]), &everything());
    assert!(source.starts_with("# FluxMail rules v1\r\n# Written by FluxMail."));
    assert!(!source.replace("\r\n", "").contains('\n'));
    assert_eq!(
        written(&Script::default(), &everything()),
        format!("{HEADER}\r\n{NOTE}\r\n")
    );
}

#[test]
fn the_script_layout_is_what_the_documentation_shows() {
    let script = Script {
        rules: vec![Rule {
            name: "Invoices".to_owned(),
            conditions: vec![
                RuleCondition::Subject(text(MatchKind::Contains, "invoice", false)),
                RuleCondition::LargerThan(100_000),
            ],
            actions: vec![
                RuleAction::MarkRead,
                RuleAction::MoveTo("Invoices".to_owned()),
            ],
            stop: true,
            ..base()
        }],
        vacation: Vacation {
            enabled: true,
            subject: Some("Away".to_owned()),
            text: "Back on Monday.".to_owned(),
            ..Vacation::default()
        },
    };
    let expected = format!(
        "{HEADER}\n{NOTE}\n\n\
         require [\"fileinto\", \"imap4flags\", \"vacation\"];\n\n\
         # vacation\n\
         if true {{\n    vacation :days 1 :handle \"fluxmail\" :subject \"Away\" \"Back on Monday.\";\n}}\n\n\
         # rule \"Invoices\"\n\
         if allof (header :contains \"subject\" \"invoice\", size :over 100000) {{\n    \
         addflag \"\\\\Seen\";\n    fileinto \"Invoices\";\n    stop;\n}}\n"
    )
    .replace('\n', "\r\n");
    let capabilities = offered(&["fileinto", "imap4flags", "vacation"]);
    assert_eq!(written(&script, &capabilities), expected);
    assert_eq!(read_back(&script, &capabilities), script);
}

fn away() -> Vacation {
    Vacation {
        seconds: None,
        fcc: None,
        enabled: true,
        subject: Some("Away until \"Monday\"".to_owned()),
        text: "I am away.\nBack on Monday.".to_owned(),
        html: None,
        from: None,
        until: None,
        days: None,
        identity: None,
    }
}

#[test]
fn the_automatic_reply_reads_back_as_written() {
    let replies = [
        away(),
        Vacation {
            subject: None,
            ..away()
        },
        Vacation {
            enabled: false,
            ..away()
        },
        Vacation {
            from: Some(1_764_547_200),
            ..away()
        },
        Vacation {
            until: Some(1_765_152_000),
            ..away()
        },
        Vacation {
            from: Some(1_764_547_200),
            until: Some(1_765_152_000),
            ..away()
        },
        Vacation {
            html: Some("<p>I am <b>away</b>.</p>\n<p>Back on Monday.</p>".to_owned()),
            from: Some(1_764_547_200),
            ..away()
        },
        Vacation {
            seconds: None,
            fcc: None,
            enabled: false,
            subject: None,
            text: String::new(),
            html: None,
            from: None,
            until: Some(0),
            days: None,
            identity: None,
        },
    ];
    for vacation in replies {
        let script = Script {
            rules: vec![base()],
            vacation: vacation.clone(),
        };
        assert_eq!(read_back(&script, &everything()), script, "{vacation:?}");
    }
}

#[test]
fn the_automatic_reply_is_written_with_its_dates_and_days() {
    let script = Script {
        rules: Vec::new(),
        vacation: Vacation {
            from: Some(1_764_547_200),
            until: Some(1_765_152_000),
            html: Some("<p>Away</p>".to_owned()),
            ..away()
        },
    };
    let source = written(&script, &everything());
    assert!(
        source.contains("\r\nrequire [\"date\", \"relational\", \"vacation\"];\r\n"),
        "{source}"
    );
    assert!(
        source.contains(
            "currentdate :zone \"+0000\" :value \"ge\" \"iso8601\" \"2025-12-01T00:00:00+00:00\""
        ),
        "{source}"
    );
    assert!(
        source.contains(
            "currentdate :zone \"+0000\" :value \"lt\" \"iso8601\" \"2025-12-08T00:00:00+00:00\""
        ),
        "{source}"
    );
    assert!(
        source.contains(
            "vacation :days 1 :handle \"fluxmail\" :subject \"Away until \\\"Monday\\\"\" :mime "
        ),
        "{source}"
    );
    assert!(source.contains("multipart/alternative"), "{source}");
}

#[test]
fn the_reply_names_its_days_addresses_sender_and_handle() {
    with_identities(|account| {
        let script = Script {
            rules: Vec::new(),
            vacation: Vacation {
                days: Some(3),
                identity: Some(IDENTITIES[1].0),
                seconds: None,
                fcc: None,
                ..away()
            },
        };
        let source = generate(&script, &everything(), account).unwrap();
        assert!(
            source.contains(
                "vacation :days 3 :addresses [\"ada@example.com\", \"alias@example.com\"] :from \"alias@example.com\" :handle \"fluxmail\" :subject "
            ),
            "{source}"
        );
        assert_eq!(parse(&source, account), Some(script));

        // The default is one day, and writes and reads back as none.
        let script = Script {
            rules: Vec::new(),
            vacation: away(),
        };
        let source = generate(&script, &everything(), account).unwrap();
        assert!(source.contains("vacation :days 1 :addresses ["), "{source}");
        assert!(!source.contains(":from"), "{source}");
        assert_eq!(parse(&source, account), Some(script));
    });
}

#[test]
fn a_sender_that_is_no_identity_any_more_reads_back_as_none() {
    let script = Script {
        rules: Vec::new(),
        vacation: Vacation {
            identity: Some(IDENTITIES[1].0),
            ..away()
        },
    };
    let source = with_identities(|account| generate(&script, &everything(), account).unwrap());
    let read = parse(&source, &account()).unwrap();
    assert_eq!(read.vacation.identity, None);
}

#[test]
fn a_reply_as_an_identity_the_account_lacks_is_refused() {
    let script = Script {
        rules: Vec::new(),
        vacation: Vacation {
            identity: Some(IdentityId::new(99)),
            ..away()
        },
    };
    with_identities(|account| {
        let Refusal::Invalid(message) = generate(&script, &everything(), account).unwrap_err()
        else {
            panic!("an unknown identity is not refused as invalid");
        };
        assert!(message.contains("identity"), "{message}");
    });
}

#[test]
fn folders_are_created_where_the_server_has_the_mailbox_extension() {
    let script = script_of(vec![
        Rule {
            name: "Move".to_owned(),
            actions: vec![RuleAction::MoveTo("Bills".to_owned())],
            ..base()
        },
        Rule {
            name: "Copy".to_owned(),
            actions: vec![RuleAction::CopyTo("Archive".to_owned())],
            ..base()
        },
    ]);
    let mut capabilities = everything();
    capabilities.extensions.push("mailbox".to_owned());
    let source = written(&script, &capabilities);
    assert!(
        source.contains("require [\"copy\", \"fileinto\", \"mailbox\"];"),
        "{source}"
    );
    assert!(source.contains("fileinto :create \"Bills\";"), "{source}");
    assert!(
        source.contains("fileinto :copy :create \"Archive\";"),
        "{source}"
    );
    assert_eq!(parse(&source, &account()), Some(script.clone()));

    let source = written(&script, &everything());
    assert!(!source.contains("mailbox"), "{source}");
    assert!(!source.contains(":create"), "{source}");
}

#[test]
fn a_blank_reply_writes_nothing() {
    let source = written(&Script::default(), &everything());
    assert!(!source.contains("vacation"), "{source}");
    assert_eq!(
        parse(
            &source,
            &Account {
                folders: &[],
                trash: None,
                identities: &[],
            }
        ),
        Some(Script::default())
    );
}

#[test]
fn a_reply_that_quotes_the_mime_boundary_still_reads_back() {
    let script = Script {
        rules: Vec::new(),
        vacation: Vacation {
            html: Some("<p>--fluxmail-alternative</p>".to_owned()),
            text: "--fluxmail-alternative\n--fluxmail-alternative-1".to_owned(),
            ..away()
        },
    };
    assert_eq!(read_back(&script, &everything()), script);
}

#[test]
fn a_server_without_an_extension_refuses_the_rule_that_needs_it() {
    let needs = [
        (
            "fileinto",
            RuleAction::MoveTo("Archive".to_owned()),
            offered(&["copy", "imap4flags"]),
        ),
        (
            "copy",
            RuleAction::CopyTo("Archive".to_owned()),
            offered(&["fileinto", "imap4flags"]),
        ),
        (
            "copy",
            RuleAction::Forward(address("boss@example.com")),
            offered(&["fileinto"]),
        ),
        (
            "imap4flags",
            RuleAction::MarkRead,
            offered(&["fileinto", "copy"]),
        ),
        (
            "imap4flags",
            RuleAction::Flag,
            offered(&["fileinto", "copy"]),
        ),
        (
            "imap4flags",
            RuleAction::AddKeyword("$Label1".to_owned()),
            offered(&["fileinto", "copy"]),
        ),
        (
            "fileinto",
            RuleAction::Delete,
            offered(&["copy", "imap4flags"]),
        ),
    ];
    for (extension, action, capabilities) in needs {
        let script = script_of(vec![Rule {
            name: "Needy".to_owned(),
            actions: vec![action.clone()],
            ..base()
        }]);
        let Refusal::Unsupported(message) = refusal(&script, &capabilities) else {
            panic!("{action:?} is not refused as unsupported");
        };
        assert!(message.contains(extension), "{action:?}: {message}");
        assert!(message.contains("Needy"), "{action:?}: {message}");
    }
    let body = script_of(vec![Rule {
        conditions: vec![RuleCondition::Body(text(MatchKind::Contains, "x", false))],
        ..base()
    }]);
    let Refusal::Unsupported(message) = refusal(&body, &offered(&["imap4flags"])) else {
        panic!("a body test is not refused");
    };
    assert!(message.contains("\"body\""), "{message}");
}

#[test]
fn a_server_without_the_vacation_or_date_extensions_refuses_the_reply() {
    let script = Script {
        rules: Vec::new(),
        vacation: away(),
    };
    let Refusal::Unsupported(message) = refusal(&script, &offered(&["fileinto"])) else {
        panic!("a reply is not refused");
    };
    assert!(message.contains("\"vacation\""), "{message}");
    let dated = Script {
        rules: Vec::new(),
        vacation: Vacation {
            until: Some(1_765_152_000),
            ..away()
        },
    };
    let Refusal::Unsupported(message) = refusal(&dated, &offered(&["vacation"])) else {
        panic!("a dated reply is not refused");
    };
    assert!(message.contains("\"date\""), "{message}");
    let Refusal::Unsupported(message) = refusal(&dated, &offered(&["vacation", "date"])) else {
        panic!("a dated reply is not refused");
    };
    assert!(message.contains("\"relational\""), "{message}");
}

#[test]
fn a_rule_that_forwards_more_than_the_server_allows_is_refused() {
    let mut capabilities = everything();
    capabilities.max_redirects = Some(1);
    let forward = |address_text: &str| RuleAction::Forward(address(address_text));
    let script = script_of(vec![Rule {
        actions: vec![forward("a@example.com"), forward("b@example.com")],
        ..base()
    }]);
    let Refusal::Unsupported(message) = refusal(&script, &capabilities) else {
        panic!("two forwards are not refused");
    };
    assert!(message.contains("1 times at most"), "{message}");
    let one = script_of(vec![Rule {
        actions: vec![forward("a@example.com")],
        ..base()
    }]);
    assert!(generate(&one, &capabilities, &account()).is_ok());
}

#[test]
fn what_sieve_cannot_say_is_refused_as_invalid() {
    let invalid = |rule: ServerRule, trash: Option<&str>| match generate(
        &script_of(vec![rule]),
        &everything(),
        &Account {
            folders: &[],
            trash,
            identities: &[],
        },
    )
    .unwrap_err()
    {
        Refusal::Invalid(message) => message,
        other => panic!("not refused as invalid: {other:?}"),
    };
    assert!(
        invalid(
            Rule {
                actions: vec![RuleAction::Delete],
                ..base()
            },
            None
        )
        .contains("no trash folder")
    );
    assert!(
        invalid(
            Rule {
                actions: vec![RuleAction::AddKeyword("a b".to_owned())],
                ..base()
            },
            Some(TRASH)
        )
        .contains("not a valid keyword")
    );
    assert!(
        invalid(
            Rule {
                conditions: vec![RuleCondition::LargerThan(u64::from(u32::MAX) + 1)],
                ..base()
            },
            Some(TRASH)
        )
        .contains("more than Sieve can compare")
    );
    assert!(
        invalid(
            Rule {
                conditions: vec![RuleCondition::Header {
                    name: "X Bad".to_owned(),
                    value: text(MatchKind::Is, "x", false),
                }],
                ..base()
            },
            Some(TRASH)
        )
        .contains("not a header name")
    );
    assert!(
        invalid(
            Rule {
                conditions: vec![RuleCondition::Subject(text(
                    MatchKind::Is,
                    "bell\u{7}",
                    false
                ))],
                ..base()
            },
            Some(TRASH)
        )
        .contains("control character")
    );
}

#[test]
fn a_script_with_something_rules_cannot_say_has_no_reading() {
    for source in [
        "keep;\r\n",
        "# FluxMail rules v10\r\nkeep;\r\n",
        "# FluxMail rules v1\r\nkeep;\r\n",
        "require [\"variables\"];\r\nset \"folder\" \"X\";\r\nfileinto \"${folder}\";\r\n",
        // Written back without the `require`, `${tag}` would be literal text.
        "require [\"variables\"];\r\nif header :contains \"subject\" \"[${tag}]\" { discard; }\r\n",
        "require [\"Encoded-Character\"];\r\nif header :contains \"subject\" \"${hex: 40}\" { discard; }\r\n",
        "if exists \"x-spam\" { discard; }\r\n",
        "if header :contains \"subject\" \"x\" { fileinto \"X\"; keep; }\r\n",
        "if header :contains \"subject\" \"x\" { stop; discard; }\r\n",
        "if header :count \"ge\" :comparator \"i;ascii-numeric\" \"received\" \"5\" { discard; }\r\n",
        "if header :contains :comparator \"i;octet\" \"subject\" \"x\" { discard; }\r\n",
        // A member that always holds settles the choice: left out, the test
        // would be narrower and its `else` wider.
        "if anyof (header :contains \"subject\" \"x\", not false) { stop; } else { discard; }\r\n",
        "if anyof (header :contains \"subject\" \"x\", allof (true)) { stop; } else { discard; }\r\n",
        "if not allof (header :contains \"subject\" \"x\", not true) { stop; } else { discard; }\r\n",
        // Never true, so not the rule without conditions, which always is.
        "if anyof (false, false) { discard; }\r\n",
        "if not allof (true) { discard; }\r\n",
        "if header :contains \"subject\" \"x\" { discard; } elsif true { fileinto \"X\"; }\r\n",
        "else { discard; }\r\n",
        "if allof (anyof (header :contains \"subject\" \"a\", size :over 1), anyof (size :under 9, header :contains \"subject\" \"b\")) { discard; }\r\n",
        "if header :contains \"subject\" \"x\" { addflag \"\\\\Seen\"; fileinto \"X\"; addflag \"\\\\Flagged\"; }\r\n",
        "if header :contains \"subject\" \"x\" { redirect \"not an address\"; }\r\n",
        "if header :contains \"subject\" \"x\" { vacation \"Away\"; }\r\n",
        "if header :contains \"subject\" \"x\" { vacation \"Away\"; discard; }\r\n",
        "if true { discard; stop; } vacation \"Away\";\r\n",
        "vacation :days 2 \"Away\"; vacation :days 3 \"Again\";\r\n",
        "vacation :days 1 :seconds 20 \"Away\";\r\n",
        "vacation :seconds 0 \"Away\";\r\n",
        "vacation :fcc \"Nowhere\" \"Away\";\r\n",
        "notify \"xmpp:ada@example.com\";\r\n",
        "notify \"mailto:ada@example.com?subject=x\";\r\n",
        "if header :contains \"subject\" \"x { discard; }\r\n",
        "discard\r\n",
        "/* never closed\r\n",
        "if spamtest :value \"ge\" \"5\" { discard; }\r\n",
        "if spamtest :comparator \"i;ascii-numeric\" :value \"ge\" \"11\" { discard; }\r\n",
        "if virustest :comparator \"i;ascii-numeric\" :value \"ge\" \"3\" { discard; }\r\n",
    ] {
        assert_eq!(parse(source, &account()), None, "{source}");
    }
}

/// An extension that only changes strings holding `${` changes nothing in a
/// script whose strings hold none, whatever other `$` it has.
#[test]
fn a_string_extension_with_no_string_it_could_change_is_read() {
    let script = parse(
        "require [\"imap4flags\", \"variables\", \"encoded-character\"];\r\n# $5 or ${more}\r\nif header :contains \"subject\" \"$5\" { addflag \"$label1\"; }\r\n",
        &account(),
    )
    .unwrap();
    assert_eq!(script.rules.len(), 1);
}

/// A rule as a hand-written script says it: no name and no id.
fn said(
    all: bool,
    conditions: Vec<RuleCondition>,
    actions: Vec<RuleAction<String>>,
    stop: bool,
) -> ServerRule {
    Rule {
        all,
        conditions,
        actions,
        stop,
        name: String::new(),
        ..base()
    }
}

fn subject(value: &str) -> RuleCondition {
    RuleCondition::Subject(text(MatchKind::Contains, value, false))
}

fn rules_of(source: &str) -> Vec<ServerRule> {
    parse(source, &account())
        .unwrap_or_else(|| panic!("no reading:\n{source}"))
        .rules
}

#[test]
fn a_script_somebody_else_wrote_reads_as_the_rules_it_says() {
    assert_eq!(
        rules_of(
            "require [\"fileinto\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"X\"; }\r\n"
        ),
        [said(
            true,
            vec![subject("x")],
            vec![RuleAction::MoveTo("X".to_owned())],
            false
        )]
    );
    // A name comes from the comment before the `if`, whoever wrote it.
    let [named] = &rules_of("# rule \"Mine\"\r\nif true { discard; }\r\n")[..] else {
        panic!("one rule");
    };
    assert_eq!(named.name, "Mine");
    assert_eq!(named.actions, [RuleAction::Discard]);
    // A plain comment is no name.
    let [plain] = &rules_of("# rule Mine\r\n# more\r\nif true { discard; }\r\n")[..] else {
        panic!("one rule");
    };
    assert_eq!(plain.name, "");
    // Commands outside any `if` are a rule for every message.
    assert_eq!(
        rules_of("redirect \"a@example.com\";\r\n"),
        [said(
            true,
            Vec::new(),
            vec![RuleAction::Redirect(address("a@example.com"))],
            false
        )]
    );
    // Comments, case, `text:` strings and numbers with a quantifier.
    assert_eq!(
        rules_of(
            "/* mine */ # also mine\r\nIF HEADER :CONTAINS \"Subject\" text: # lines\r\nfoo\r\n..bar\r\n.\r\n {\r\n  Discard;\r\n}\r\nif size :over 2K { discard; }\r\n"
        ),
        [
            said(
                true,
                vec![subject("foo\n.bar\n")],
                vec![RuleAction::Discard],
                false
            ),
            said(
                true,
                vec![RuleCondition::LargerThan(2_048)],
                vec![RuleAction::Discard],
                false
            ),
        ]
    );
}

#[test]
fn a_scripts_tests_and_nesting_read_as_conditions() {
    // `elsif` and `else` read as rules after the `if` when its branch stops.
    assert_eq!(
        rules_of(
            "if header :contains \"subject\" \"a\" { fileinto \"A\"; stop; }\r\nelsif header :contains \"subject\" \"b\" { fileinto \"B\"; stop; }\r\nelse { fileinto \"C\"; }\r\n"
        ),
        [
            said(
                true,
                vec![subject("a")],
                vec![RuleAction::MoveTo("A".to_owned())],
                true
            ),
            said(
                true,
                vec![subject("b")],
                vec![RuleAction::MoveTo("B".to_owned())],
                true
            ),
            said(
                true,
                Vec::new(),
                vec![RuleAction::MoveTo("C".to_owned())],
                false
            ),
        ]
    );
    // An `if` in an `if` is both tests.
    assert_eq!(
        rules_of("if header :contains \"subject\" \"a\" { if size :over 10 { discard; } }\r\n"),
        [said(
            true,
            vec![subject("a"), RuleCondition::LargerThan(10)],
            vec![RuleAction::Discard],
            false
        )]
    );
    // `not` turns `anyof` into `allof` of negations, and the other way round.
    let denied = |how: MatchKind, value: &str| RuleCondition::Subject(text(how, value, true));
    assert_eq!(
        rules_of(
            "if not anyof (header :contains \"subject\" \"a\", header :contains \"subject\" \"b\") { discard; }\r\n"
        ),
        [said(
            true,
            vec![
                denied(MatchKind::Contains, "a"),
                denied(MatchKind::Contains, "b")
            ],
            vec![RuleAction::Discard],
            false
        )]
    );
    assert_eq!(
        rules_of(
            "if not allof (header :is \"subject\" \"a\", header :is \"subject\" \"b\") { discard; }\r\n"
        ),
        [said(
            false,
            vec![denied(MatchKind::Is, "a"), denied(MatchKind::Is, "b")],
            vec![RuleAction::Discard],
            false
        )]
    );
    // A test with several keys or names is a choice among conditions, and
    // a test that is only `true` or `false` settles nothing.
    assert_eq!(
        rules_of("if header :contains [\"subject\", \"x-note\"] [\"a\", \"b\"] { discard; }\r\n"),
        [said(
            false,
            vec![
                subject("a"),
                subject("b"),
                RuleCondition::Header {
                    name: "x-note".to_owned(),
                    value: text(MatchKind::Contains, "a", false),
                },
                RuleCondition::Header {
                    name: "x-note".to_owned(),
                    value: text(MatchKind::Contains, "b", false),
                },
            ],
            vec![RuleAction::Discard],
            false
        )]
    );
    assert_eq!(
        rules_of("if allof (true, size :over 1) { discard; }\r\n"),
        [said(
            true,
            vec![RuleCondition::LargerThan(1)],
            vec![RuleAction::Discard],
            false
        )]
    );
    // Written back as it reads, it says the same.
    let script = parse(
        "if anyof (size :over 1, size :under 9) { discard; }\r\n",
        &account(),
    )
    .unwrap();
    assert_eq!(
        parse(&written(&script, &everything()), &account()),
        Some(script)
    );
}

#[test]
fn an_address_that_contains_a_text_has_no_reading_as_a_rule() {
    // `From` and `To` look for a text in the whole header, names included:
    // written back, this script would file mail it does not file now.
    for test in [
        "address :contains \"from\" \"boss\"",
        "address :all :contains [\"to\", \"cc\"] \"boss\"",
    ] {
        let source = format!("if {test} {{ fileinto \"VIP\"; }}\r\n");
        assert_eq!(parse(&source, &account()), None, "{source}");
    }
    // What the address must be, or look like, is written back as it was.
    let script = parse(
        "if address :is \"from\" \"boss@example.com\" { discard; }\r\nif address :matches \"from\" \"boss@*\" { discard; }\r\n",
        &account(),
    )
    .unwrap();
    let source = written(&script, &plain());
    assert!(source.contains("address :is \"from\""), "{source}");
    assert!(source.contains("address :matches \"from\""), "{source}");
}

#[test]
fn a_disabled_rule_reads_as_off_whoever_wrote_it() {
    let [off, also_off] = &rules_of(
        "if allof (false, header :contains \"subject\" \"a\") { discard; }\r\nif false { discard; }\r\n",
    )[..] else {
        panic!("two rules");
    };
    assert!(!off.enabled);
    assert_eq!(off.conditions, [subject("a")]);
    assert!(!also_off.enabled);
    assert!(also_off.conditions.is_empty());
}

#[test]
fn a_hand_written_automatic_reply_reads_as_the_reply() {
    let read = |source: &str| {
        with_identities(|account| parse(source, account))
            .unwrap_or_else(|| panic!("no reading:\n{source}"))
            .vacation
    };
    assert_eq!(
        read("vacation \"Back on Monday.\";\r\n"),
        Vacation {
            enabled: true,
            text: "Back on Monday.".to_owned(),
            // RFC 5230: a week when the script says no more.
            days: Some(7),
            ..Vacation::default()
        }
    );
    assert_eq!(
        read("vacation :days 3 :subject \"Away\" :from \"alias@example.com\" \"Back.\";\r\n"),
        Vacation {
            enabled: true,
            subject: Some("Away".to_owned()),
            text: "Back.".to_owned(),
            days: Some(3),
            identity: Some(IdentityId::new(2)),
            ..Vacation::default()
        }
    );
    assert_eq!(
        read(
            "if currentdate :zone \"+0000\" :value \"ge\" \"iso8601\" \"2025-12-01T00:00:00+00:00\" { vacation :seconds 3600 \"Back.\"; }\r\n"
        ),
        Vacation {
            enabled: true,
            text: "Back.".to_owned(),
            from: Some(1_764_547_200),
            seconds: Some(3_600),
            ..Vacation::default()
        }
    );
    // A reply with other rules around it keeps them.
    let both = parse(
        "vacation :days 1 \"Away\";\r\n# rule \"Junk\"\r\nif true { discard; stop; }\r\n",
        &account(),
    )
    .unwrap();
    assert_eq!(both.vacation.text, "Away");
    assert_eq!(both.rules.len(), 1);
    // A `:fcc` names a folder the account has, or is no reading.
    let folders = [(MailboxId::new(5), "Sent".to_owned())];
    let with_folders = Account {
        folders: &folders,
        ..account()
    };
    let sent = "vacation :fcc \"Sent\" \"Away\";\r\n";
    assert_eq!(
        parse(sent, &with_folders).unwrap().vacation.fcc,
        Some(MailboxId::new(5))
    );
    assert_eq!(parse(sent, &account()), None);
}

#[test]
fn a_script_edited_after_flux_mail_wrote_it_reads_as_it_stands() {
    let script = script_of(vec![Rule {
        conditions: vec![RuleCondition::LargerThan(10)],
        actions: vec![RuleAction::Flag],
        ..base()
    }]);
    let source = written(&script, &everything());
    assert_eq!(parse(&source, &account()), Some(script.clone()));

    // An edit that still says something rules can say is the new rules.
    let edited = parse(
        &source.replace("    addflag", "    discard;\r\n    addflag"),
        &account(),
    )
    .unwrap();
    assert_eq!(
        edited.rules[0].actions,
        [RuleAction::Discard, RuleAction::Flag]
    );
    let extra = parse(
        &format!("{source}\r\n# rule \"extra\"\r\nif true {{\r\n    discard;\r\n}}\r\n"),
        &account(),
    )
    .unwrap();
    assert_eq!(extra.rules.len(), 2);
    assert_eq!(extra.rules[1].name, "extra");

    // One that does not leaves the script read-only.
    for edited in [
        format!("{source}keep;\r\n"),
        format!("{source}\r\n# rule \"extra\"\r\nif true {{\r\n    keep;\r\n}}\r\n"),
        source.replace("size :over 10", "size :over 10 :comparator \"i;octet\""),
        source.replace("size :over 10", "exists \"x-flux\""),
    ] {
        assert_eq!(parse(&edited, &account()), None, "{edited}");
    }
}

/// A server with every extension the generator can use, and `mailboxid`.
fn with_mailbox_ids() -> SieveCapabilities {
    let mut capabilities = everything();
    capabilities.extensions.push("mailboxid".to_owned());
    capabilities
}

const TRASH_ID: &str = "mb-trash";

/// The account of a server that names folders by id: no identities.
fn account_by_id() -> Account<'static> {
    Account {
        folders: &[],
        trash: Some(TRASH_ID),
        identities: &[],
    }
}

fn written_by_id(script: &Script, capabilities: &SieveCapabilities) -> Result<String, Refusal> {
    generate_with(script, capabilities, &account_by_id(), Naming::MailboxId)
}

#[test]
fn folders_named_by_id_are_filed_by_mailbox_id_and_read_back() {
    let script = script_of(vec![Rule {
        actions: vec![
            RuleAction::MarkRead,
            RuleAction::MoveTo("mb7".to_owned()),
            RuleAction::CopyTo("mb\"8\\".to_owned()),
            RuleAction::Delete,
        ],
        stop: true,
        ..base()
    }]);
    let source = written_by_id(&script, &with_mailbox_ids()).unwrap();
    assert!(source.contains("require [\"copy\", \"fileinto\", \"imap4flags\", \"mailboxid\"];"));
    assert!(source.contains("    fileinto :mailboxid \"mb7\" \"mb7\";\r\n"));
    assert!(source.contains("    fileinto :copy :mailboxid \"mb\\\"8\\\\\" \"mb\\\"8\\\\\";\r\n"));
    assert!(source.contains("    fileinto :mailboxid \"mb-trash\" \"mb-trash\";\r\n"));
    assert_eq!(
        parse_with(&source, &account_by_id(), Naming::MailboxId),
        Some(script)
    );
}

#[test]
fn a_server_without_mailboxid_refuses_only_the_rules_that_file_mail() {
    let files = script_of(vec![Rule {
        actions: vec![RuleAction::MoveTo("mb7".to_owned())],
        ..base()
    }]);
    match written_by_id(&files, &everything()).unwrap_err() {
        Refusal::Unsupported(message) => assert!(message.contains("mailboxid"), "{message}"),
        other => panic!("not refused as unsupported: {other:?}"),
    }
    // Names need no such extension.
    assert!(generate(&files, &everything(), &account()).is_ok());
    // A rule that files nothing needs none either.
    let flags = script_of(vec![base()]);
    let source = written_by_id(&flags, &everything()).unwrap();
    assert!(!source.contains("mailboxid"));
}

#[test]
fn a_script_naming_folders_one_way_is_foreign_to_the_other() {
    let script = script_of(vec![Rule {
        actions: vec![RuleAction::MoveTo("mb7".to_owned())],
        ..base()
    }]);
    let by_id = written_by_id(&script, &with_mailbox_ids()).unwrap();
    let by_name = written(&script, &with_mailbox_ids());
    assert_eq!(parse(&by_id, &account()), None);
    assert_eq!(parse_with(&by_name, &account(), Naming::MailboxId), None);
    assert_eq!(parse(&by_name, &account()), Some(script.clone()));
    assert_eq!(
        parse_with(&by_id, &account_by_id(), Naming::MailboxId),
        Some(script)
    );
}

/// A server with every extension a rule or the reply can need.
fn everything_and_more() -> SieveCapabilities {
    let mut capabilities = everything();
    for extension in [
        "envelope",
        "regex",
        "spamtest",
        "virustest",
        "comparator-i;ascii-numeric",
        "duplicate",
        "reject",
        "ereject",
        "editheader",
        "enotify",
        "vacation-seconds",
        "fcc",
    ] {
        capabilities.extensions.push(extension.to_owned());
    }
    capabilities.notify = vec!["mailto".to_owned()];
    capabilities
}

fn read_everything(script: &Script) -> Script {
    let source = written(script, &everything_and_more());
    parse(&source, &account()).unwrap_or_else(|| panic!("the script reads as foreign:\n{source}"))
}

#[test]
fn the_wildcard_and_regular_expression_matches_read_back_as_written() {
    for how in [MatchKind::Matches, MatchKind::Regex] {
        for negated in [false, true] {
            for condition in [
                RuleCondition::From(text(how, "*@example.com", negated)),
                RuleCondition::To(text(how, "ada?@example.com", negated)),
                RuleCondition::Subject(text(how, "^Re: (.*)$", negated)),
                RuleCondition::Body(text(how, "inv*", negated)),
                RuleCondition::Header {
                    name: "X-Mailer".to_owned(),
                    value: text(how, "Mail.*", negated),
                },
                RuleCondition::EnvelopeFrom(text(how, "bounce*@example.com", negated)),
                RuleCondition::EnvelopeTo(text(how, "list-.*@example.com", negated)),
            ] {
                let script = script_of(vec![Rule {
                    conditions: vec![condition.clone()],
                    ..base()
                }]);
                assert_eq!(read_everything(&script), script, "{condition:?}");
            }
        }
    }
    let source = written(
        &script_of(vec![Rule {
            conditions: vec![
                RuleCondition::Subject(text(MatchKind::Matches, "a*", false)),
                RuleCondition::Subject(text(MatchKind::Regex, "^a", false)),
                RuleCondition::From(text(MatchKind::Matches, "*@example.com", false)),
            ],
            ..base()
        }]),
        &everything_and_more(),
    );
    // A regular expression is matched with the default comparator, the one
    // `:regex` is defined for; a wildcard with the Unicode one.
    assert!(
        source.contains("header :comparator \"i;unicode-casemap\" :matches \"subject\" \"a*\""),
        "{source}"
    );
    assert!(
        source.contains("header :regex \"subject\" \"^a\""),
        "{source}"
    );
    assert!(
        source.contains(
            "address :comparator \"i;unicode-casemap\" :matches \"from\" \"*@example.com\""
        ),
        "{source}"
    );
    assert!(source.contains("\"regex\""), "{source}");
}

#[test]
fn the_envelope_score_and_duplicate_conditions_read_back_as_written() {
    let mut conditions = Vec::new();
    for how in [MatchKind::Contains, MatchKind::Is] {
        for negated in [false, true] {
            conditions.push(RuleCondition::EnvelopeFrom(text(
                how,
                "bounce@example.com",
                negated,
            )));
            conditions.push(RuleCondition::EnvelopeTo(text(
                how,
                "list@example.com",
                negated,
            )));
        }
    }
    for negated in [false, true] {
        for at_least in [1, 5, 10] {
            conditions.push(RuleCondition::SpamScore { at_least, negated });
        }
        conditions.push(RuleCondition::Virus { negated });
        for (header, seconds) in [
            (None, None),
            (Some("X-Request-Id".to_owned()), None),
            (None, Some(3_600)),
            (Some("List-Id".to_owned()), Some(86_400)),
        ] {
            conditions.push(RuleCondition::Duplicate {
                header,
                seconds,
                negated,
            });
        }
    }
    for condition in conditions {
        let script = script_of(vec![Rule {
            conditions: vec![condition.clone()],
            ..base()
        }]);
        assert_eq!(read_everything(&script), script, "{condition:?}");
    }
    let script = script_of(vec![Rule {
        all: false,
        conditions: vec![
            RuleCondition::SpamScore {
                at_least: 7,
                negated: false,
            },
            RuleCondition::Virus { negated: false },
            RuleCondition::Duplicate {
                header: None,
                seconds: Some(60),
                negated: true,
            },
        ],
        ..base()
    }]);
    let source = written(&script, &everything_and_more());
    assert!(
        source.contains(
            "anyof (spamtest :comparator \"i;ascii-numeric\" :value \"ge\" \"7\", virustest :comparator \"i;ascii-numeric\" :value \"ge\" \"2\", not duplicate :seconds 60)"
        ),
        "{source}"
    );
    assert_eq!(read_everything(&script), script);
}

fn every_new_action() -> Vec<RuleAction<String>> {
    vec![
        RuleAction::Discard,
        RuleAction::Redirect(address("boss@example.com")),
        RuleAction::Reject("No longer reachable here.\nTry the new address.".to_owned()),
        RuleAction::Ereject("Mailbox closed".to_owned()),
        RuleAction::AddHeader {
            name: "X-Filed-By".to_owned(),
            value: "FluxMail \"rules\"".to_owned(),
            last: false,
        },
        RuleAction::AddHeader {
            name: "X-Trace".to_owned(),
            value: "end".to_owned(),
            last: true,
        },
        RuleAction::DeleteHeader {
            name: "X-Spam-Status".to_owned(),
            value: None,
        },
        RuleAction::DeleteHeader {
            name: "Received".to_owned(),
            value: Some(text(MatchKind::Contains, "internal", false)),
        },
        RuleAction::DeleteHeader {
            name: "X-Tag".to_owned(),
            value: Some(text(MatchKind::Matches, "old-*", false)),
        },
        RuleAction::DeleteHeader {
            name: "X-Tag".to_owned(),
            value: Some(text(MatchKind::Regex, "^[0-9]+$", false)),
        },
        RuleAction::Notify {
            to: address("ops+pager@example.com"),
            message: None,
        },
        RuleAction::Notify {
            to: address("ops@example.com"),
            message: Some("New mail: \"urgent\"".to_owned()),
        },
    ]
}

#[test]
fn every_new_action_reads_back_as_written() {
    for stop in [false, true] {
        for action in every_new_action() {
            let script = script_of(vec![Rule {
                actions: vec![action.clone()],
                stop,
                ..base()
            }]);
            assert_eq!(read_everything(&script), script, "{action:?}");
        }
    }
    // Without a refusal and a drop in one rule: flags first, then the rest
    // in order.
    let script = script_of(vec![Rule {
        actions: vec![
            RuleAction::Discard,
            RuleAction::MarkRead,
            RuleAction::AddHeader {
                name: "X-Seen".to_owned(),
                value: "yes".to_owned(),
                last: false,
            },
            RuleAction::Notify {
                to: address("ops@example.com"),
                message: None,
            },
        ],
        stop: true,
        ..base()
    }]);
    let [rule] = &read_everything(&script).rules[..] else {
        panic!("one rule");
    };
    assert_eq!(
        rule.actions,
        [
            RuleAction::MarkRead,
            RuleAction::Discard,
            RuleAction::AddHeader {
                name: "X-Seen".to_owned(),
                value: "yes".to_owned(),
                last: false,
            },
            RuleAction::Notify {
                to: address("ops@example.com"),
                message: None,
            },
        ]
    );
}

#[test]
fn the_new_actions_are_written_as_sieve_says_them() {
    // A refusal cannot share a rule with an action that decides the message.
    let (refusals, others): (Vec<_>, Vec<_>) = every_new_action()
        .into_iter()
        .partition(|action| matches!(action, RuleAction::Reject(_) | RuleAction::Ereject(_)));
    let mut rules = vec![Rule {
        actions: others,
        ..base()
    }];
    rules.extend(refusals.into_iter().map(|refusal| Rule {
        actions: vec![refusal],
        ..base()
    }));
    let source = written(&script_of(rules), &everything_and_more());
    for expected in [
        "    discard;\r\n",
        "    redirect \"boss@example.com\";\r\n",
        "    reject \"No longer reachable here.\nTry the new address.\";\r\n",
        "    ereject \"Mailbox closed\";\r\n",
        "    addheader \"X-Filed-By\" \"FluxMail \\\"rules\\\"\";\r\n",
        "    addheader :last \"X-Trace\" \"end\";\r\n",
        "    deleteheader \"X-Spam-Status\";\r\n",
        "    notify \"mailto:ops+pager@example.com\";\r\n",
        "    notify :message \"New mail: \\\"urgent\\\"\" \"mailto:ops@example.com\";\r\n",
    ] {
        // The generator ends lines with CRLF, a reason's own line break too.
        let expected = expected.replace('\n', "\r\n").replace("\r\r\n", "\r\n");
        assert!(source.contains(&expected), "{expected:?} not in\n{source}");
    }
    for extension in ["editheader", "enotify", "ereject", "reject", "regex"] {
        assert!(
            source.contains(&format!("\"{extension}\"")),
            "{extension} not required:\n{source}"
        );
    }
    // A redirect without `:copy` leaves no copy; a `Forward` keeps one.
    assert!(!source.contains("redirect :copy"), "{source}");
}

#[test]
fn a_reply_that_waits_seconds_and_files_a_copy_reads_back() {
    let folders = [
        (MailboxId::new(5), "Sent".to_owned()),
        (MailboxId::new(6), "Archive/2025 \"old\"".to_owned()),
    ];
    let with_folders = Account {
        folders: &folders,
        ..account()
    };
    for reply in [
        Vacation {
            seconds: Some(90),
            ..away()
        },
        Vacation {
            fcc: Some(MailboxId::new(5)),
            ..away()
        },
        Vacation {
            fcc: Some(MailboxId::new(6)),
            seconds: Some(3_600),
            enabled: false,
            ..away()
        },
    ] {
        let script = Script {
            rules: Vec::new(),
            vacation: reply.clone(),
        };
        let source = generate(&script, &everything_and_more(), &with_folders).unwrap();
        assert_eq!(parse(&source, &with_folders), Some(script), "{source}");
    }
    let source = generate(
        &Script {
            rules: Vec::new(),
            vacation: Vacation {
                seconds: Some(90),
                fcc: Some(MailboxId::new(5)),
                ..away()
            },
        },
        &everything_and_more(),
        &with_folders,
    )
    .unwrap();
    assert!(
        source.contains("vacation :seconds 90 :handle \"fluxmail\" :subject \"Away until \\\"Monday\\\"\" :fcc \"Sent\""),
        "{source}"
    );
    assert!(!source.contains(":days"), "{source}");
    assert!(source.contains("\"vacation-seconds\""), "{source}");
    assert!(source.contains("\"fcc\""), "{source}");
}

/// The refusal of `script` on `capabilities`, which must be for a missing
/// extension that the message names.
fn lacks(script: &Script, capabilities: &SieveCapabilities, what: &str) {
    match generate(script, capabilities, &account()).unwrap_err() {
        Refusal::Unsupported(message) => assert!(message.contains(what), "{message}"),
        other => panic!("not refused as unsupported: {other:?}"),
    }
}

#[test]
fn a_server_without_an_extension_refuses_the_new_condition_or_action_that_needs_it() {
    let rule_with = |conditions: Vec<RuleCondition>, actions: Vec<RuleAction<String>>| {
        script_of(vec![Rule {
            conditions,
            actions,
            ..base()
        }])
    };
    let when = |condition: RuleCondition| rule_with(vec![condition], vec![RuleAction::MarkRead]);
    let then = |action: RuleAction<String>| rule_with(Vec::new(), vec![action]);
    let nothing = SieveCapabilities {
        version: Some("1.0".to_owned()),
        extensions: vec!["imap4flags".to_owned(), "vacation".to_owned()],
        ..SieveCapabilities::default()
    };
    let cases: Vec<(Script, &str)> = vec![
        (
            when(RuleCondition::EnvelopeFrom(text(MatchKind::Is, "a", false))),
            "envelope",
        ),
        (
            when(RuleCondition::EnvelopeTo(text(MatchKind::Is, "a", false))),
            "envelope",
        ),
        (
            when(RuleCondition::Subject(text(MatchKind::Regex, "a", false))),
            "regex",
        ),
        (
            when(RuleCondition::From(text(MatchKind::Regex, "a", false))),
            "regex",
        ),
        (
            when(RuleCondition::SpamScore {
                at_least: 5,
                negated: false,
            }),
            "spamtest",
        ),
        (when(RuleCondition::Virus { negated: false }), "virustest"),
        (
            when(RuleCondition::Duplicate {
                header: None,
                seconds: None,
                negated: false,
            }),
            "duplicate",
        ),
        (then(RuleAction::Reject("no".to_owned())), "reject"),
        (then(RuleAction::Ereject("no".to_owned())), "ereject"),
        (
            then(RuleAction::AddHeader {
                name: "X-A".to_owned(),
                value: "b".to_owned(),
                last: false,
            }),
            "editheader",
        ),
        (
            then(RuleAction::DeleteHeader {
                name: "X-A".to_owned(),
                value: None,
            }),
            "editheader",
        ),
        (
            then(RuleAction::Notify {
                to: address("a@example.com"),
                message: None,
            }),
            "mailto",
        ),
    ];
    for (script, what) in &cases {
        lacks(script, &nothing, what);
        assert!(
            generate(script, &everything_and_more(), &account()).is_ok(),
            "{script:?}"
        );
    }
    // A condition on the score needs the numeric comparator too, and
    // `relational` for the comparison.
    let score = when(RuleCondition::SpamScore {
        at_least: 5,
        negated: false,
    });
    let mut capabilities = offered(&["imap4flags", "spamtest", "relational"]);
    lacks(&score, &capabilities, "comparator-i;ascii-numeric");
    capabilities = offered(&["imap4flags", "spamtest", "comparator-i;ascii-numeric"]);
    lacks(&score, &capabilities, "relational");
    // The reply needs the extensions of `:seconds` and `:fcc`.
    let folders = [(MailboxId::new(5), "Sent".to_owned())];
    let with_folders = Account {
        folders: &folders,
        ..account()
    };
    for (vacation, what) in [
        (
            Vacation {
                seconds: Some(30),
                ..away()
            },
            "vacation-seconds",
        ),
        (
            Vacation {
                fcc: Some(MailboxId::new(5)),
                ..away()
            },
            "fcc",
        ),
    ] {
        let script = Script {
            rules: Vec::new(),
            vacation,
        };
        match generate(&script, &plain(), &with_folders).unwrap_err() {
            Refusal::Unsupported(message) => assert!(message.contains(what), "{message}"),
            other => panic!("not refused as unsupported: {other:?}"),
        }
    }
}

#[test]
fn a_server_that_notifies_by_other_methods_refuses_a_mailto_notification() {
    let script = script_of(vec![Rule {
        actions: vec![RuleAction::Notify {
            to: address("a@example.com"),
            message: None,
        }],
        ..base()
    }]);
    let mut capabilities = everything_and_more();
    capabilities.notify = vec!["xmpp".to_owned(), "sms".to_owned()];
    lacks(&script, &capabilities, "mailto");
    // A server that announces no methods takes the one that is asked for.
    capabilities.notify.clear();
    assert!(generate(&script, &capabilities, &account()).is_ok());
}

#[test]
fn what_sieve_cannot_say_about_the_new_conditions_and_actions_is_refused() {
    let invalid = |rule: Rule<String>| match generate(
        &script_of(vec![rule]),
        &everything_and_more(),
        &account(),
    )
    .unwrap_err()
    {
        Refusal::Invalid(message) => message,
        other => panic!("not refused as invalid: {other:?}"),
    };
    let spam = |at_least: u8| Rule {
        conditions: vec![RuleCondition::SpamScore {
            at_least,
            negated: false,
        }],
        ..base()
    };
    assert!(invalid(spam(0)).contains("not one from 1 to 10"));
    assert!(invalid(spam(11)).contains("not one from 1 to 10"));
    for other in [
        RuleAction::Discard,
        RuleAction::Redirect(address("a@example.com")),
        RuleAction::Forward(address("a@example.com")),
        RuleAction::MoveTo("X".to_owned()),
        RuleAction::CopyTo("X".to_owned()),
        RuleAction::Delete,
        RuleAction::Ereject("no".to_owned()),
    ] {
        assert!(
            invalid(Rule {
                actions: vec![RuleAction::Reject("no".to_owned()), other],
                ..base()
            })
            .contains("refuses a message"),
        );
    }
    // A refusal that leaves the mail where it was alongside flags is fine.
    assert!(
        generate(
            &script_of(vec![Rule {
                actions: vec![RuleAction::MarkRead, RuleAction::Reject("no".to_owned())],
                ..base()
            }]),
            &everything_and_more(),
            &account(),
        )
        .is_ok()
    );
    assert!(
        invalid(Rule {
            actions: vec![RuleAction::AddHeader {
                name: "X Bad".to_owned(),
                value: "v".to_owned(),
                last: false,
            }],
            ..base()
        })
        .contains("not a header name")
    );
    assert!(
        invalid(Rule {
            actions: vec![RuleAction::DeleteHeader {
                name: "X-A".to_owned(),
                value: Some(text(MatchKind::Is, "v", true)),
            }],
            ..base()
        })
        .contains("by a value it matches")
    );
    assert!(
        invalid(Rule {
            conditions: vec![RuleCondition::Duplicate {
                header: Some("Bad Name".to_owned()),
                seconds: None,
                negated: false,
            }],
            ..base()
        })
        .contains("not a header name")
    );
    // Sieve has no way to send a message on as an attachment.
    match generate(
        &script_of(vec![Rule {
            actions: vec![RuleAction::ForwardAsAttachment(address("a@example.com"))],
            ..base()
        }]),
        &everything_and_more(),
        &account(),
    )
    .unwrap_err()
    {
        Refusal::Unsupported(message) => assert!(message.contains("attachment"), "{message}"),
        other => panic!("not refused as unsupported: {other:?}"),
    }
    // Forwarding and redirecting both count against the server's limit.
    let mut capabilities = everything_and_more();
    capabilities.max_redirects = Some(1);
    lacks(
        &script_of(vec![Rule {
            actions: vec![
                RuleAction::Forward(address("a@example.com")),
                RuleAction::Redirect(address("b@example.com")),
            ],
            ..base()
        }]),
        &capabilities,
        "1 times at most",
    );
}

#[test]
fn the_new_reply_settings_that_cannot_be_written_are_refused() {
    let folders = [(MailboxId::new(5), "Sent".to_owned())];
    let with_folders = Account {
        folders: &folders,
        ..account()
    };
    let reply = |vacation: Vacation| Script {
        rules: Vec::new(),
        vacation,
    };
    for vacation in [
        Vacation {
            seconds: Some(30),
            days: Some(2),
            ..away()
        },
        Vacation {
            seconds: Some(0),
            ..away()
        },
        Vacation {
            fcc: Some(MailboxId::new(99)),
            ..away()
        },
    ] {
        match generate(&reply(vacation), &everything_and_more(), &with_folders).unwrap_err() {
            Refusal::Invalid(_) => {}
            other => panic!("not refused as invalid: {other:?}"),
        }
    }
    // A server that names folders by id has no folder name to give `:fcc`.
    match generate_with(
        &reply(Vacation {
            fcc: Some(MailboxId::new(5)),
            ..away()
        }),
        &with_mailbox_ids_and_more(),
        &with_folders,
        Naming::MailboxId,
    )
    .unwrap_err()
    {
        Refusal::Unsupported(message) => assert!(message.contains("by id"), "{message}"),
        other => panic!("not refused as unsupported: {other:?}"),
    }
}

fn with_mailbox_ids_and_more() -> SieveCapabilities {
    let mut capabilities = everything_and_more();
    capabilities.extensions.push("mailboxid".to_owned());
    capabilities
}

#[test]
fn the_new_actions_and_conditions_read_back_with_folders_named_by_id() {
    let script = script_of(vec![Rule {
        conditions: vec![
            RuleCondition::EnvelopeTo(text(MatchKind::Matches, "list-*@example.com", false)),
            RuleCondition::SpamScore {
                at_least: 6,
                negated: true,
            },
        ],
        actions: vec![
            RuleAction::MoveTo("mb7".to_owned()),
            RuleAction::Notify {
                to: address("ops@example.com"),
                message: None,
            },
        ],
        ..base()
    }]);
    let source = written_by_id(&script, &with_mailbox_ids_and_more()).unwrap();
    assert_eq!(
        parse_with(&source, &account_by_id(), Naming::MailboxId),
        Some(script)
    );
}
