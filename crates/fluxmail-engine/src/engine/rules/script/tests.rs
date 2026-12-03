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
        trash: Some(TRASH),
        identities: &identities,
    })
}

/// The account with trash and no identities.
fn account() -> Account<'static> {
    Account {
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
                trash: None,
                identities: &[]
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
fn a_script_that_flux_mail_did_not_write_is_foreign() {
    for source in [
        "keep;\r\n",
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"X\"; }\r\n",
        "# FluxMail rules v10\r\nkeep;\r\n",
        "# FluxMail rules v1\r\nkeep;\r\n",
        "# FluxMail rules v1\r\nredirect \"a@example.com\";\r\n",
        "# FluxMail rules v1\r\n# rule \"x\"\r\nif true {\r\n    discard;\r\n}\r\n",
    ] {
        assert_eq!(parse(source, &account()), None, "{source}");
    }
}

#[test]
fn a_script_edited_after_flux_mail_wrote_it_is_foreign() {
    let script = script_of(vec![Rule {
        conditions: vec![RuleCondition::LargerThan(10)],
        actions: vec![RuleAction::Flag],
        ..base()
    }]);
    let source = written(&script, &everything());
    assert_eq!(parse(&source, &account()), Some(script));
    for edited in [
        source.replace("    addflag", "    discard;\r\n    addflag"),
        format!("{source}keep;\r\n"),
        format!("{source}\r\n# rule \"extra\"\r\nif true {{\r\n    keep;\r\n}}\r\n"),
        source.replace("size :over 10", "size :over 10 :comparator \"i;octet\""),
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
