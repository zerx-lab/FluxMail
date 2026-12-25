//! The extensions beyond IMAP4rev1: OAuth sign-in, compression, QRESYNC,
//! MOVE and its fallback, APPEND, ESEARCH, BINARY, Gmail, NOTIFY, QUOTA and
//! the mailbox writes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    BearerMechanism, BodyPart, CopyUid, Namespace, Namespaces, Notified, PartEncoding,
    QresyncSelect, QresyncState, sasl,
};
use fluxmail_proto::{OtherQuota, QuotaResource};

use super::*;

const TOKEN: &str = "ya29.token";
const HOST: &str = "imap.example.org";

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn open_bearer(server: &FakeServer) -> Result<ImapSession, RemoteError> {
    login::open(
        server.connect(),
        Credentials::bearer(USERNAME, TOKEN, HOST, 993).unwrap(),
    )
}

/// A login to a server that offers no UIDPLUS.
fn login_without_uidplus(extensions: &str) -> Vec<Step> {
    vec![
        capability("AUTH=PLAIN"),
        expect("AUTHENTICATE PLAIN", "+ \r\n"),
        expect(PLAIN_RESPONSE, "<TAG> OK Authenticated\r\n"),
        capability(extensions),
    ]
}

fn part(section: &str, mime_type: &str, encoding: PartEncoding) -> BodyPart {
    BodyPart {
        section: section.to_owned(),
        mime_type: mime_type.to_owned(),
        params: Vec::new(),
        disposition: None,
        content_id: None,
        encoding,
        size: 0,
        parts: Vec::new(),
    }
}

mod oauth {
    use super::*;

    #[test]
    fn xoauth2_goes_out_with_the_initial_response() {
        let steps = vec![
            capability("AUTH=XOAUTH2 SASL-IR"),
            expect(
                &format!(
                    "AUTHENTICATE XOAUTH2 {}",
                    b64(&sasl::xoauth2(USERNAME, TOKEN))
                ),
                "<TAG> OK Authenticated\r\n",
            ),
            capability("UIDPLUS"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let session = open_bearer(&server).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn oauthbearer_is_preferred_when_both_are_offered() {
        let steps = vec![
            capability("AUTH=XOAUTH2 AUTH=OAUTHBEARER SASL-IR"),
            expect(
                &format!(
                    "AUTHENTICATE OAUTHBEARER {}",
                    b64(&sasl::oauthbearer(USERNAME, HOST, 993, TOKEN))
                ),
                "<TAG> OK Authenticated\r\n",
            ),
            capability("UIDPLUS"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let session = open_bearer(&server).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_provider_that_names_its_mechanism_overrides_the_usual_order() {
        let open = |server: &FakeServer, order| {
            login::open(
                server.connect(),
                Credentials::bearer(USERNAME, TOKEN, HOST, 993)
                    .unwrap()
                    .with_mechanisms(order),
            )
        };
        let steps = vec![
            capability("AUTH=XOAUTH2 AUTH=OAUTHBEARER SASL-IR"),
            expect(
                &format!(
                    "AUTHENTICATE XOAUTH2 {}",
                    b64(&sasl::xoauth2(USERNAME, TOKEN))
                ),
                "<TAG> OK Authenticated\r\n",
            ),
            capability("UIDPLUS"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        drop(open(&server, &[BearerMechanism::XOAuth2]).unwrap());
        server.finish();

        // A mechanism the server lacks is an error, not a fallback.
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![capability("AUTH=XOAUTH2 SASL-IR")],
        );
        let error = open(&server, &[BearerMechanism::OAuthBearer])
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("AUTH=OAUTHBEARER"), "{error}");
        assert_eq!(server.finish(), ["CAPABILITY"]);
    }

    #[test]
    fn without_sasl_ir_the_response_follows_the_go_ahead() {
        let steps = vec![
            capability("AUTH=XOAUTH2"),
            expect("AUTHENTICATE XOAUTH2", "+ \r\n"),
            expect(
                &b64(&sasl::xoauth2(USERNAME, TOKEN)),
                "<TAG> OK Authenticated\r\n",
            ),
            capability("UIDPLUS"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let session = open_bearer(&server).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_refused_token_is_rejected_after_the_error_is_acknowledged() {
        let steps = vec![
            capability("AUTH=XOAUTH2 SASL-IR"),
            expect(
                &format!(
                    "AUTHENTICATE XOAUTH2 {}",
                    b64(&sasl::xoauth2(USERNAME, TOKEN))
                ),
                // The JSON error of Google's XOAUTH2: the client answers
                // with an empty line, then the server says `NO`.
                "+ eyJzdGF0dXMiOiI0MDEifQ==\r\n",
            ),
            expect("", "<TAG> NO [AUTHENTICATIONFAILED] Invalid token\r\n"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let error = open_bearer(&server).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("Invalid token"), "{error}");
        server.finish();
    }

    #[test]
    fn a_server_without_oauth_mechanisms_is_a_protocol_error_before_any_login() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![capability("AUTH=PLAIN SASL-IR")],
        );
        let error = open_bearer(&server).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("OAuth"), "{error}");
        assert_eq!(server.finish(), ["CAPABILITY"]);
    }
}

mod compression {
    use super::*;

    #[test]
    fn everything_after_the_answer_is_compressed_in_both_directions() {
        // Larger than any buffer on the way, and repetitive enough to
        // compress: the decompressor has to hand the literal out in pieces.
        let body = "a line of the message\r\n".repeat(20_000);
        let mut steps = vec![
            capability("AUTH=PLAIN"),
            expect("AUTHENTICATE PLAIN", "+ \r\n"),
            expect(PLAIN_RESPONSE, "<TAG> OK Authenticated\r\n"),
            capability("COMPRESS=DEFLATE"),
            expect("COMPRESS DEFLATE", "<TAG> OK DEFLATE active\r\n"),
            Step::Compress,
        ];
        steps.extend(select_inbox(4));
        steps.push(expect(
            "UID FETCH 101 BODY.PEEK[]",
            &format!(
                "* 1 FETCH (UID 101 BODY[] {})\r\n<TAG> OK Fetch completed\r\n",
                literal(&body)
            ),
        ));
        steps.push(expect(
            "UID SEARCH UID 101:104",
            "* SEARCH 101\r\n<TAG> OK Search completed\r\n",
        ));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_of(&server);
        assert!(session.features().compress);
        session.select("INBOX").unwrap();
        assert_eq!(session.fetch_raw(101).unwrap().unwrap(), body.as_bytes());
        // And another round trip after the large answer.
        assert_eq!(session.search_uids(101..=104).unwrap(), [101]);
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_refuses_compression_is_still_logged_in() {
        let mut steps = login_without_uidplus("COMPRESS=DEFLATE");
        steps.push(expect("COMPRESS DEFLATE", "<TAG> NO Not now\r\n"));
        steps.extend(select_inbox(4));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_of(&server);
        assert!(!session.features().compress);
        assert_eq!(session.select("INBOX").unwrap().exists, 4);
        drop(session);
        server.finish();
    }
}

mod qresync {
    use super::*;

    const ENABLE: &str = "ENABLE QRESYNC";

    fn enabled() -> Step {
        expect(ENABLE, "* ENABLED QRESYNC\r\n<TAG> OK Enabled\r\n")
    }

    #[test]
    fn qresync_is_enabled_after_login() {
        after_login_with("QRESYNC", vec![enabled()], |session| {
            let features = session.features();
            assert!(features.qresync);
            // QRESYNC implies CONDSTORE.
            assert!(features.condstore);
        });
    }

    #[test]
    fn a_server_that_does_not_enable_it_has_no_qresync() {
        after_login_with(
            "QRESYNC",
            vec![expect(ENABLE, "<TAG> NO Not now\r\n")],
            |session| {
                assert!(!session.features().qresync);
                let known = QresyncState {
                    uid_validity: 1,
                    mod_seq: 1,
                    known_uids: None,
                };
                let error = session.select_qresync("INBOX", &known).unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
            },
        );
    }

    #[test]
    fn select_qresync_reports_vanished_earlier_and_changed_messages() {
        let reply = crlf(&[
            r"* FLAGS (\Answered \Flagged \Deleted \Seen \Draft)",
            "* 4 EXISTS",
            "* OK [UIDVALIDITY 3857529045] UIDs valid",
            "* OK [UIDNEXT 110] Predicted next UID",
            "* OK [HIGHESTMODSEQ 715194045020] Highest",
            "* VANISHED (EARLIER) 102:103,105",
            r"* 1 FETCH (UID 101 MODSEQ (715194045015) FLAGS (\Seen $Junk))",
            "* 3 FETCH (UID 104 MODSEQ (715194045018) FLAGS ())",
            "<TAG> OK [READ-WRITE] Select completed (QRESYNC)",
        ]);
        let command = "SELECT \"INBOX\" (QRESYNC (3857529045 715194045007 101:104))";
        let seen = after_login_with(
            "QRESYNC",
            vec![enabled(), expect(command, &reply)],
            |session| {
                let known = QresyncState {
                    uid_validity: 3_857_529_045,
                    mod_seq: 715_194_045_007,
                    known_uids: Some(101..=104),
                };
                let QresyncSelect {
                    mailbox,
                    vanished,
                    changed,
                } = session.select_qresync("INBOX", &known).unwrap();
                assert_eq!(
                    mailbox,
                    SelectedMailbox {
                        uid_validity: 3_857_529_045,
                        exists: 4,
                        uid_next: Some(110),
                        highest_mod_seq: Some(715_194_045_020),
                    }
                );
                assert_eq!(vanished, [102..=103, 105..=105]);
                let junk = FlagState {
                    uid: 101,
                    flags: flags(true, false),
                    keywords: vec!["$Junk".to_owned()],
                    mod_seq: Some(715_194_045_015),
                };
                let plain = FlagState {
                    uid: 104,
                    mod_seq: Some(715_194_045_018),
                    ..FlagState::default()
                };
                assert_eq!(changed, [junk, plain]);
                // The mailbox is selected for what follows.
                assert_eq!(session.enter("INBOX").unwrap(), 3_857_529_045);
            },
        );
        assert_eq!(seen.last().unwrap(), command);
    }

    #[test]
    fn news_of_the_mailbox_left_does_not_count_for_the_one_entered() {
        let command = "SELECT \"INBOX\" (QRESYNC (3857529045 5))";
        let reply = format!(
            "* VANISHED 5\r\n* 9 EXISTS\r\n* 2 FETCH (UID 7 FLAGS (\\Seen))\r\n\
* OK [CLOSED] Previous mailbox is now closed\r\n\
* VANISHED (EARLIER) 11\r\n{}",
            select_reply(2)
        );
        after_login_with(
            "QRESYNC",
            vec![enabled(), expect(command, &reply)],
            |session| {
                let known = QresyncState {
                    uid_validity: 3_857_529_045,
                    mod_seq: 5,
                    known_uids: None,
                };
                let resync = session.select_qresync("INBOX", &known).unwrap();
                let vanished: Vec<_> = resync.vanished.iter().cloned().flatten().collect();
                assert_eq!(vanished, [11]);
                assert!(resync.changed.is_empty(), "{:?}", resync.changed);
                assert_eq!(resync.mailbox.exists, 2);
            },
        );
    }

    #[test]
    fn a_server_that_forgot_the_validity_answers_like_a_plain_select() {
        let command = "SELECT \"INBOX\" (QRESYNC (1 5))";
        after_login_with(
            "QRESYNC",
            vec![enabled(), expect(command, &select_reply(2))],
            |session| {
                let known = QresyncState {
                    uid_validity: 1,
                    mod_seq: 5,
                    known_uids: None,
                };
                let resync = session.select_qresync("INBOX", &known).unwrap();
                assert_eq!(resync.mailbox.uid_validity, 3_857_529_045);
                assert!(resync.vanished.is_empty());
                assert!(resync.changed.is_empty());
            },
        );
    }
}

mod moving {
    use super::*;

    fn selected_session(mut script: Vec<Step>, steps: Vec<Step>) -> FakeServer {
        script.extend(select_inbox(4));
        script.extend(steps);
        FakeServer::start(Transport::Plain, GREETING, script)
    }

    #[test]
    fn move_without_uidplus_reports_the_new_uids() {
        let reply = "* OK [COPYUID 42 101:102 7:8] Moved\r\n* 1 EXPUNGE\r\n* 1 EXPUNGE\r\n\
<TAG> OK Move completed\r\n";
        let server = selected_session(
            login_without_uidplus("MOVE"),
            vec![expect("UID MOVE 101:102 \"Archive\"", reply)],
        );
        let mut session = session_of(&server);
        session.select("INBOX").unwrap();
        assert_eq!(
            session.move_messages(&[101, 102], "Archive").unwrap(),
            Some(CopyUid {
                uid_validity: 42,
                pairs: vec![(101, 7), (102, 8)],
            })
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn without_move_the_messages_are_copied_then_expunged_by_uid() {
        let steps = vec![
            expect(
                "UID COPY 101,103 \"Archive\"",
                "<TAG> OK [COPYUID 42 101,103 7:8] Copied\r\n",
            ),
            expect(
                "UID STORE 101,103 +FLAGS.SILENT (\\Deleted)",
                "<TAG> OK Store completed\r\n",
            ),
            expect("UID EXPUNGE 101,103", "<TAG> OK Expunge completed\r\n"),
        ];
        after_login(steps, |session| {
            assert_eq!(
                session.move_messages(&[103, 101], "Archive").unwrap(),
                Some(CopyUid {
                    uid_validity: 42,
                    pairs: vec![(101, 7), (103, 8)],
                })
            );
        });
    }

    const OTHER_DELETED: &str = "* SEARCH 5 9\r\n<TAG> OK Search completed\r\n";

    #[test]
    fn without_exact_expunge_other_deleted_messages_refuse_before_any_mutation() {
        let server = selected_session(
            login_without_uidplus(""),
            vec![
                expect("UID SEARCH DELETED", OTHER_DELETED),
                expect("UID SEARCH DELETED", OTHER_DELETED),
            ],
        );
        let mut session = session_of(&server);
        session.select("INBOX").unwrap();
        session.expunge(&[]).unwrap();
        assert!(session.move_messages(&[], "Archive").unwrap().is_none());
        // Message 9 is marked \Deleted too: a plain EXPUNGE would take it.
        let error = session.expunge(&[5]).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("UID EXPUNGE"));
        let error = session.move_messages(&[5], "Archive").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("UID EXPUNGE"));
        drop(session);
        server.finish();
    }

    #[test]
    fn without_exact_expunge_a_plain_expunge_runs_when_only_the_targets_are_marked() {
        let server = selected_session(
            login_without_uidplus(""),
            vec![
                expect(
                    "UID SEARCH DELETED",
                    "* SEARCH 5\r\n<TAG> OK Search completed\r\n",
                ),
                expect(
                    "UID STORE 5 +FLAGS.SILENT (\\Deleted)",
                    "<TAG> OK Store completed\r\n",
                ),
                expect("EXPUNGE", "* 3 EXPUNGE\r\n<TAG> OK Expunged\r\n"),
                // A move: copy first, then the same safeguard and the plain
                // expunge of the copied message.
                expect("UID SEARCH DELETED", "<TAG> OK Search completed\r\n"),
                expect(
                    "UID COPY 6 \"Archive\"",
                    "* OK [COPYUID 42 6 7] Copied\r\n<TAG> OK Copy completed\r\n",
                ),
                expect(
                    "UID STORE 6 +FLAGS.SILENT (\\Deleted)",
                    "<TAG> OK Store completed\r\n",
                ),
                expect("EXPUNGE", "* 4 EXPUNGE\r\n<TAG> OK Expunged\r\n"),
            ],
        );
        let mut session = session_of(&server);
        session.select("INBOX").unwrap();
        session.expunge(&[5]).unwrap();
        assert_eq!(
            session.move_messages(&[6], "Archive").unwrap(),
            Some(CopyUid {
                uid_validity: 42,
                pairs: vec![(6, 7)],
            })
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn rev2_supplies_native_move_and_uid_expunge() {
        let mut rev2_only = login_without_uidplus("");
        rev2_only.pop();
        rev2_only.push(expect(
            "CAPABILITY",
            "* CAPABILITY IMAP4rev2\r\n<TAG> OK Capability completed\r\n",
        ));
        let mut dual = login_without_uidplus("IMAP4rev2");
        dual.push(expect(
            "ENABLE IMAP4rev2",
            "* ENABLED IMAP4rev2\r\n<TAG> OK Enabled\r\n",
        ));

        for script in [rev2_only, dual] {
            let server = selected_session(
                script,
                vec![
                    expect(
                        "UID MOVE 101 \"Archive\"",
                        "* OK [COPYUID 42 101 7] Moved\r\n* 1 EXPUNGE\r\n<TAG> OK Moved\r\n",
                    ),
                    expect(
                        "UID STORE 103 +FLAGS.SILENT (\\Deleted)",
                        "<TAG> OK Store completed\r\n",
                    ),
                    expect("UID EXPUNGE 103", "* 2 EXPUNGE\r\n<TAG> OK Expunged\r\n"),
                ],
            );
            let mut session = session_of(&server);
            session.select("INBOX").unwrap();
            assert_eq!(
                session.move_messages(&[101], "Archive").unwrap(),
                Some(CopyUid {
                    uid_validity: 42,
                    pairs: vec![(101, 7)],
                })
            );
            session.expunge(&[103]).unwrap();
            drop(session);
            server.finish();
        }
    }

    #[test]
    fn rev2_refusal_leaves_targeted_operations_unsupported() {
        let mut script = login_without_uidplus("IMAP4rev2");
        script.push(expect("ENABLE IMAP4rev2", "<TAG> OK Nothing enabled\r\n"));
        let server = selected_session(
            script,
            vec![
                expect("UID SEARCH DELETED", OTHER_DELETED),
                expect("UID SEARCH DELETED", OTHER_DELETED),
            ],
        );
        let mut session = session_of(&server);
        session.select("INBOX").unwrap();
        let error = session.expunge(&[5]).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        let error = session.move_messages(&[5], "Archive").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        drop(session);
        server.finish();
    }

    #[test]
    fn a_failed_copy_deletes_nothing() {
        let steps = vec![expect("UID COPY 5 \"Archive\"", "<TAG> NO Copy failed\r\n")];
        after_login(steps, |session| {
            let error = session.move_messages(&[5], "Archive").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
    }

    #[test]
    fn a_copyuid_that_names_billions_of_messages_maps_no_more_than_were_sent() {
        let steps = vec![expect(
            "UID COPY 1:2 \"Backup\"",
            "<TAG> OK [COPYUID 1 1:4294967295 1:4294967295] Copied\r\n",
        )];
        after_login(steps, |session| {
            assert_eq!(
                session.copy_messages(&[1, 2], "Backup").unwrap(),
                Some(CopyUid {
                    uid_validity: 1,
                    pairs: vec![(1, 1), (2, 2)],
                })
            );
        });
    }

    #[test]
    fn copy_reports_the_new_uids_and_expunge_removes_only_those_messages() {
        let steps = vec![
            expect(
                "UID COPY 3 \"Backup\"",
                "<TAG> OK [COPYUID 9 3 40] Copied\r\n",
            ),
            expect(
                "UID STORE 7 +FLAGS.SILENT (\\Deleted)",
                "<TAG> OK Store completed\r\n",
            ),
            expect(
                "UID EXPUNGE 7",
                "* 2 EXPUNGE\r\n<TAG> OK Expunge completed\r\n",
            ),
        ];
        after_login(steps, |session| {
            assert_eq!(
                session.copy_messages(&[3], "Backup").unwrap(),
                Some(CopyUid {
                    uid_validity: 9,
                    pairs: vec![(3, 40)],
                })
            );
            session.expunge(&[7]).unwrap();
        });
    }
}

mod appending {
    use super::*;

    #[test]
    fn append_waits_for_the_go_ahead_and_reports_appenduid() {
        let steps = vec![
            expect(
                "APPEND \"Sent\" (\\Seen $Forwarded $label1) {5}",
                "+ Ready for literal data\r\n",
            ),
            expect("Hello", "<TAG> OK [APPENDUID 42 107] Appended\r\n"),
        ];
        after_login(steps, |session| {
            let flags = MessageFlags {
                seen: true,
                forwarded: true,
                ..MessageFlags::default()
            };
            let stored = session
                .append("Sent", b"Hello", flags, &["$label1".to_owned()], None)
                .unwrap();
            assert_eq!(stored, Some((42, 107)));
        });
    }

    #[test]
    fn literal_plus_sends_the_message_without_waiting() {
        let steps = vec![
            // The server sends no continuation: the literal follows at once.
            expect("APPEND \"Sent\" {5+}", ""),
            expect("Hello", "<TAG> OK [APPENDUID 42 108] Appended\r\n"),
        ];
        after_login_with("LITERAL+", steps, |session| {
            let stored = session
                .append("Sent", b"Hello", MessageFlags::default(), &[], None)
                .unwrap();
            assert_eq!(stored, Some((42, 108)));
        });
    }

    #[test]
    fn a_server_without_uidplus_reports_nothing() {
        let mut script = login_without_uidplus("IMAP4rev1");
        script.extend([
            expect("APPEND \"Drafts\" (\\Draft) {5}", "+ go\r\n"),
            expect("Hello", "<TAG> OK Appended\r\n"),
        ]);
        let server = FakeServer::start(Transport::Plain, GREETING, script);
        let mut session = session_of(&server);
        let draft = MessageFlags {
            draft: true,
            ..MessageFlags::default()
        };
        assert_eq!(
            session
                .append("Drafts", b"Hello", draft, &[], None)
                .unwrap(),
            None
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn a_keyword_that_is_not_an_atom_is_refused_unsent() {
        let seen = after_login(vec![], |session| {
            let error = session
                .append(
                    "Sent",
                    b"Hello",
                    MessageFlags::default(),
                    &["two words".to_owned()],
                    None,
                )
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
        assert_eq!(seen.len(), 4);
    }
}

mod flags {
    use super::*;

    #[test]
    fn a_conditional_store_reports_the_uids_the_server_skipped() {
        let steps = vec![expect(
            "UID STORE 5:6 (UNCHANGEDSINCE 9000) +FLAGS.SILENT ($Junk)",
            "<TAG> OK [MODIFIED 6] Conditional STORE failed\r\n",
        )];
        after_login_with("CONDSTORE", steps, |session| {
            let junk = |uid| FlagUpdate {
                uid,
                add_keywords: vec!["$Junk".to_owned()],
                unchanged_since: Some(9000),
                ..FlagUpdate::default()
            };
            let left = session.store_flags(&[junk(5), junk(6)]).unwrap();
            assert_eq!(left.changed, [6]);
        });
    }

    #[test]
    fn conditional_clear_skips_refused_uids_when_adding_other_keywords() {
        let steps = vec![
            expect(
                "UID STORE 5:6 (UNCHANGEDSINCE 9000) -FLAGS.SILENT ($junk)",
                "<TAG> OK [MODIFIED 6] Conditional STORE failed\r\n",
            ),
            expect(
                "UID STORE 5 +FLAGS.SILENT ($NotJunk)",
                "<TAG> OK Store completed\r\n",
            ),
        ];
        after_login_with("CONDSTORE", steps, |session| {
            let retag = |uid| FlagUpdate {
                uid,
                add_keywords: ["$Junk", "$NotJunk", "$notjunk"].map(str::to_owned).into(),
                remove_keywords: ["$junk", "$JUNK"].map(str::to_owned).into(),
                unchanged_since: Some(9000),
                ..FlagUpdate::default()
            };
            let left = session.store_flags(&[retag(5), retag(6)]).unwrap();
            assert_eq!(left.changed, [6]);
        });
    }

    #[test]
    fn without_condstore_the_condition_is_left_out() {
        let steps = vec![expect(
            "UID STORE 5 +FLAGS.SILENT ($Junk)",
            "<TAG> OK Store completed\r\n",
        )];
        after_login(steps, |session| {
            let update = FlagUpdate {
                uid: 5,
                add_keywords: vec!["$Junk".to_owned()],
                unchanged_since: Some(9000),
                ..FlagUpdate::default()
            };
            assert!(session.store_flags(&[update]).unwrap().changed.is_empty());
        });
    }

    #[test]
    fn keywords_are_cleared_before_others_are_set() {
        let ok = "<TAG> OK Store completed\r\n";
        let steps = vec![
            expect("UID STORE 5 -FLAGS.SILENT (\\Draft $Junk)", ok),
            expect("UID STORE 5 +FLAGS.SILENT ($Forwarded $NotJunk)", ok),
        ];
        after_login(steps, |session| {
            let update = FlagUpdate {
                uid: 5,
                draft: Some(false),
                forwarded: Some(true),
                add_keywords: vec!["$NotJunk".to_owned()],
                remove_keywords: vec!["$Junk".to_owned()],
                ..FlagUpdate::default()
            };
            session.store_flags(&[update]).unwrap();
        });
    }
}

mod searching {
    use super::*;

    #[test]
    fn esearch_answers_are_read_as_uid_sets() {
        let steps = vec![expect(
            "UID SEARCH RETURN (ALL) UID 101:110",
            "* ESEARCH (TAG \"x\") UID ALL 101:103,105\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH", steps, |session| {
            assert_eq!(
                session.search_uids(101..=110).unwrap(),
                [101, 102, 103, 105]
            );
        });
    }

    #[test]
    fn an_empty_esearch_answer_finds_nothing() {
        let steps = vec![expect(
            "UID SEARCH RETURN (ALL) UID 101:110",
            "* ESEARCH (TAG \"x\") UID\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH", steps, |session| {
            assert!(session.search_uids(101..=110).unwrap().is_empty());
        });
    }

    #[test]
    fn fetch_older_fetches_the_highest_uids_below_the_page() {
        let steps = vec![
            expect(
                "UID SEARCH RETURN (ALL) UID 1:103",
                "* ESEARCH (TAG \"x\") UID ALL 1:50,98:103\r\n<TAG> OK Search completed\r\n",
            ),
            expect(
                &format!("UID FETCH 101:103 {ENVELOPE_QUERY}"),
                &format!(
                    "{}{}{}<TAG> OK Fetch completed\r\n",
                    envelope(3, 103, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
                    envelope(
                        1,
                        101,
                        "\\Seen",
                        "05-Feb-2024 21:52:25 +0100",
                        10,
                        HEADER_104
                    ),
                    envelope(2, 102, "", "06-Feb-2024 21:52:25 +0100", 20, HEADER_104),
                ),
            ),
        ];
        after_login_with("ESEARCH", steps, |session| {
            let older = session.fetch_older(104, 3).unwrap();
            let uids: Vec<u32> = older.iter().map(|message| message.uid).collect();
            assert_eq!(uids, [101, 102, 103]);
            // Nothing is asked below the first uid, or for no messages.
            assert!(session.fetch_older(1, 3).unwrap().is_empty());
            assert!(session.fetch_older(104, 0).unwrap().is_empty());
        });
    }

    #[test]
    fn fetch_older_without_esearch_reads_a_plain_search_answer() {
        let steps = vec![
            expect(
                "UID SEARCH UID 1:50",
                "* SEARCH 7 3 40 41 42\r\n<TAG> OK Search completed\r\n",
            ),
            expect(
                &format!("UID FETCH 41:42 {ENVELOPE_QUERY}"),
                &format!(
                    "{}<TAG> OK Fetch completed\r\n",
                    envelope(5, 42, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
                ),
            ),
        ];
        after_login(steps, |session| {
            let older = session.fetch_older(51, 2).unwrap();
            assert_eq!(older.len(), 1);
            assert_eq!(older[0].uid, 42);
        });
    }

    #[test]
    fn fetch_uids_asks_for_exactly_those_uids_and_skips_the_missing() {
        let steps = vec![expect(
            &format!("UID FETCH 41:42,50 {ENVELOPE_QUERY}"),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                envelope(7, 50, "", "08-Feb-2024 21:52:25 +0100", 40, HEADER_104),
                envelope(5, 42, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
            ),
        )];
        after_login(steps, |session| {
            let found = session.fetch_uids(&[50, 42, 41]).unwrap();
            let uids: Vec<u32> = found.iter().map(|message| message.uid).collect();
            assert_eq!(uids, [42, 50]);
            // Nothing is asked for no uids.
            assert!(session.fetch_uids(&[]).unwrap().is_empty());
        });
    }
}

mod bodies {
    use super::*;

    const STRUCTURE: &str = "* 1 FETCH (UID 104 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" (\"CHARSET\" \
\"UTF-8\") NIL NIL \"QUOTED-PRINTABLE\" 100 5)(\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") \
\"<cid1>\" NIL \"BASE64\" 2000 NIL (\"ATTACHMENT\" (\"FILENAME\" \"a.pdf\")) NIL) \"MIXED\"))\r\n\
<TAG> OK Fetch completed\r\n";

    #[test]
    fn the_structure_carries_sections_types_and_dispositions() {
        let steps = vec![expect("UID FETCH 104 BODYSTRUCTURE", STRUCTURE)];
        after_login(steps, |session| {
            let root = session.fetch_structure(104).unwrap().unwrap();
            assert_eq!(root.mime_type, "multipart/mixed");
            assert_eq!(root.section, "");
            assert_eq!(root.parts.len(), 2);

            let text = &root.parts[0];
            assert_eq!(text.section, "1");
            assert_eq!(text.mime_type, "text/plain");
            assert_eq!(text.param("charset"), Some("UTF-8"));
            assert_eq!(text.encoding, PartEncoding::QuotedPrintable);
            assert_eq!(text.size, 100);

            let pdf = &root.parts[1];
            assert_eq!(pdf.section, "2");
            assert_eq!(pdf.mime_type, "application/pdf");
            assert_eq!(pdf.content_id.as_deref(), Some("cid1"));
            assert_eq!(pdf.encoding, PartEncoding::Base64);
            assert_eq!(pdf.size, 2000);
            assert_eq!(pdf.disposition.as_ref().unwrap().kind, "attachment");
            assert_eq!(pdf.param("filename"), Some("a.pdf"));
            assert!(root.has_attachments());
        });
    }

    #[test]
    fn structures_are_asked_for_together_and_an_unreadable_one_is_left_out() {
        let answer = "* 1 FETCH (UID 7 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 4 1))\r\n\
* 2 FETCH (UID 8 BODYSTRUCTURE (\"TEXT\" (())\r\n\
* 4 FETCH (UID 20 BODYSTRUCTURE (\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 8))\r\n\
<TAG> OK Fetch completed\r\n";
        let steps = vec![expect("UID FETCH 7:9,20 BODYSTRUCTURE", answer)];
        after_login(steps, |session| {
            let found = session.fetch_structures(&[20, 9, 8, 7]).unwrap();
            let read: Vec<(u32, &str)> = found
                .iter()
                .map(|(uid, root)| (*uid, root.mime_type.as_str()))
                .collect();
            assert_eq!(read, [(7, "text/plain"), (20, "application/pdf")]);
            // Nothing is asked for no uids.
            assert!(session.fetch_structures(&[]).unwrap().is_empty());
        });
    }

    #[test]
    fn a_message_that_is_gone_has_no_structure() {
        let steps = vec![expect(
            "UID FETCH 999 BODYSTRUCTURE",
            "<TAG> OK Fetch completed\r\n",
        )];
        after_login(steps, |session| {
            assert!(session.fetch_structure(999).unwrap().is_none());
        });
    }

    #[test]
    fn binary_lets_the_server_decode() {
        let steps = vec![expect(
            "UID FETCH 104 (BINARY.PEEK[1])",
            &format!(
                "* 1 FETCH (UID 104 BINARY[1] {})\r\n<TAG> OK Fetch completed\r\n",
                literal("hello")
            ),
        )];
        after_login_with("BINARY", steps, |session| {
            let text = part("1", "text/plain", PartEncoding::Base64);
            let contents = session.fetch_sections(104, &[&text]).unwrap();
            assert_eq!(contents, [Some(b"hello".to_vec())]);
        });
    }

    #[test]
    fn a_flag_change_beside_the_content_does_not_replace_it() {
        let flags = "* 1 FETCH (UID 104 FLAGS (\\Seen))\r\n";
        let content = format!("* 1 FETCH (UID 104 BODY[1] {})\r\n", literal("aGVsbG8="));
        for lines in [format!("{flags}{content}"), format!("{content}{flags}")] {
            let steps = vec![expect(
                "UID FETCH 104 (BODY.PEEK[1])",
                &format!("{lines}<TAG> OK Fetch completed\r\n"),
            )];
            after_login(steps, |session| {
                let text = part("1", "text/plain", PartEncoding::Base64);
                let contents = session.fetch_sections(104, &[&text]).unwrap();
                assert_eq!(contents, [Some(b"hello".to_vec())], "{lines}");
            });
        }
    }

    #[test]
    fn without_binary_the_content_is_decoded_here() {
        let steps = vec![expect(
            "UID FETCH 104 (BODY.PEEK[1] BODY.PEEK[2.1])",
            &format!(
                "* 1 FETCH (UID 104 BODY[1] {} BODY[2.1] {})\r\n<TAG> OK Fetch completed\r\n",
                literal("aGVsbG8="),
                literal("caf=C3=A9=\r\n!"),
            ),
        )];
        after_login(steps, |session| {
            let base64 = part("1", "text/plain", PartEncoding::Base64);
            let quoted = part("2.1", "text/plain", PartEncoding::QuotedPrintable);
            let contents = session.fetch_sections(104, &[&base64, &quoted]).unwrap();
            assert_eq!(
                contents,
                [Some(b"hello".to_vec()), Some("café!".as_bytes().to_vec())]
            );
        });
    }

    #[test]
    fn a_part_the_server_cannot_decode_is_fetched_as_stored() {
        let steps = vec![
            expect(
                "UID FETCH 104 (BINARY.PEEK[1])",
                "<TAG> NO [UNKNOWN-CTE] Cannot decode\r\n",
            ),
            expect(
                "UID FETCH 104 (BODY.PEEK[1])",
                &format!(
                    "* 1 FETCH (UID 104 BODY[1] {})\r\n<TAG> OK Fetch completed\r\n",
                    literal("aGVsbG8=")
                ),
            ),
        ];
        after_login_with("BINARY", steps, |session| {
            let text = part("1", "text/plain", PartEncoding::Base64);
            let contents = session.fetch_sections(104, &[&text]).unwrap();
            assert_eq!(contents, [Some(b"hello".to_vec())]);
        });
    }
}

mod gmail {
    use super::*;

    #[test]
    fn thread_labels_modseq_and_attachments_come_with_the_listing() {
        let query = ENVELOPE_QUERY.replace(")])", ")] MODSEQ X-GM-THRID X-GM-LABELS)");
        let reply = format!(
            "* 4 FETCH (UID 104 FLAGS (\\Seen $Junk) INTERNALDATE \"05-Mar-2024 08:30:00 -0500\" \
RFC822.SIZE 512 MODSEQ (9001) X-GM-THRID 1234567890123 X-GM-LABELS (\"\\\\Inbox\" Work) \
BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" 100 5)\
(\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") NIL NIL \"BASE64\" 2000 NIL \
(\"ATTACHMENT\" (\"FILENAME\" \"a.pdf\")) NIL) \"MIXED\") \
BODY[HEADER.FIELDS (DATE FROM)] {})\r\n<TAG> OK Fetch completed\r\n",
            literal(HEADER_104)
        );
        let steps = vec![expect(&format!("UID FETCH 104:* {query}"), &reply)];
        after_login_with("CONDSTORE X-GM-EXT-1", steps, |session| {
            let messages = session.fetch_from(104).unwrap();
            assert_eq!(messages.len(), 1);
            let message = &messages[0];
            assert_eq!(message.gmail_thread, Some(1_234_567_890_123));
            assert_eq!(message.gmail_labels, ["\\Inbox", "Work"]);
            assert_eq!(message.keywords, ["$Junk"]);
            assert_eq!(message.mod_seq, Some(9001));
            assert!(message.has_attachments);
            assert_eq!(message.header, HEADER_104.as_bytes());
        });
    }

    #[test]
    fn labels_are_written_with_x_gm_labels_and_the_rest_as_flags() {
        let mut steps = select_inbox(4);
        steps.extend([
            expect(
                "UID STORE 101:102 -X-GM-LABELS (\"Old\")",
                "<TAG> OK Store completed\r\n",
            ),
            expect(
                "UID STORE 101:102 +X-GM-LABELS (\"$Two Words\" \"Work Review\" \"Z\\\\Q\")",
                "<TAG> OK Store completed\r\n",
            ),
            expect(
                "UID STORE 101:102 +FLAGS.SILENT (\\Seen $Junk)",
                "<TAG> OK Store completed\r\n",
            ),
        ]);
        after_login_with("X-GM-EXT-1", steps, |session| {
            session.select("INBOX").unwrap();
            let update = |uid| FlagUpdate {
                uid,
                seen: Some(true),
                add_keywords: vec![
                    "Work Review".to_owned(),
                    "$Junk".to_owned(),
                    "$Two Words".to_owned(),
                    "Z\\Q".to_owned(),
                ],
                remove_keywords: vec!["Old".to_owned()],
                ..FlagUpdate::default()
            };
            let left = session.store_flags(&[update(101), update(102)]).unwrap();
            assert!(left.changed.is_empty() && left.failed.is_empty());
        });
    }

    #[test]
    fn the_important_system_label_is_written_back_as_important() {
        let mut steps = select_inbox(1);
        steps.push(expect(
            "UID STORE 101 +X-GM-LABELS (\"\\\\Important\")",
            "<TAG> OK Store completed\r\n",
        ));
        after_login_with("X-GM-EXT-1", steps, |session| {
            session.select("INBOX").unwrap();
            let update = FlagUpdate {
                uid: 101,
                add_keywords: vec!["IMPORTANT".to_owned()],
                ..FlagUpdate::default()
            };
            session.store_flags(&[update]).unwrap();
        });
    }

    #[test]
    fn the_flags_of_a_gmail_message_carry_its_labels_as_keywords() {
        let mut steps = select_inbox(4);
        steps.push(expect(
            "UID FETCH 101:102 (UID FLAGS X-GM-LABELS)",
            "* 1 FETCH (UID 101 FLAGS (\\Seen $Junk) X-GM-LABELS (\"\\\\Inbox\" Work \"Two Words\" \"\\\\Important\"))\r\n\
* 2 FETCH (UID 102 FLAGS () X-GM-LABELS ())\r\n<TAG> OK Fetch completed\r\n",
        ));
        after_login_with("X-GM-EXT-1", steps, |session| {
            session.select("INBOX").unwrap();
            let states = session.fetch_flags(101..=102, None).unwrap();
            assert_eq!(
                states[0].keywords,
                ["$Junk", "IMPORTANT", "Two Words", "Work"]
            );
            assert!(states[1].keywords.is_empty());
        });
    }

    #[test]
    fn other_servers_are_not_asked_for_gmail_items() {
        let steps = vec![expect(
            &format!("UID FETCH 104:* {ENVELOPE_QUERY}"),
            "<TAG> OK Fetch completed\r\n",
        )];
        after_login(steps, |session| {
            assert!(session.fetch_from(104).unwrap().is_empty());
        });
    }
}

mod notifying {
    use super::*;

    const MESSAGES: &str = "(selected (MessageNew (UID FLAGS) MessageExpunge FlagChange)) \
(mailboxes (\"Archive\") (MessageNew MessageExpunge FlagChange))";
    const SET: &str = "NOTIFY SET (selected (MessageNew (UID FLAGS) MessageExpunge FlagChange)) \
(mailboxes (\"Archive\") (MessageNew MessageExpunge FlagChange)) \
(personal (MailboxName SubscriptionChange))";

    fn notifying(news: Option<&str>) -> Vec<Step> {
        let mut steps = select_inbox(4);
        steps.push(expect(SET, "<TAG> OK NOTIFY completed\r\n"));
        if let Some(news) = news {
            steps.push(Step::Send(news.to_owned()));
        }
        steps
    }

    fn notify(session: &mut ImapSession) {
        session
            .notify(Some("INBOX"), &["Archive".to_owned()])
            .unwrap();
    }

    #[test]
    fn a_status_names_the_mailbox_that_changed() {
        let steps = notifying(Some("* STATUS \"Archive\" (MESSAGES 3 UIDNEXT 9)\r\n"));
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
            assert_eq!(changed.mailboxes, ["Archive"]);
            assert!(!changed.folders);
        });
    }

    #[test]
    fn news_of_the_selected_mailbox_names_it() {
        let steps = notifying(Some("* 5 EXISTS\r\n"));
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
            assert_eq!(changed.mailboxes, ["INBOX"]);
        });
    }

    #[test]
    fn a_quiet_wait_times_out_with_no_changes() {
        let steps = notifying(None);
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_millis(150)).unwrap();
            assert!(changed.is_empty());
        });
    }

    #[test]
    fn a_mailbox_listed_unasked_is_a_change_of_the_folder_tree() {
        // A mailbox made or subscribed, one deleted, one renamed (RFC 5465).
        for news in [
            "* LIST () \"/\" \"Projects\"\r\n",
            "* LIST (\\Subscribed) \"/\" \"Projects\"\r\n",
            "* LIST (\\NonExistent) \"/\" \"Projects\"\r\n",
            "* LIST () \"/\" \"Plans\" (\"OLDNAME\" (\"Projects\"))\r\n",
        ] {
            let steps = notifying(Some(news));
            after_login_with("NOTIFY", steps, |session| {
                notify(session);
                let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
                assert_eq!(
                    changed,
                    Notified {
                        mailboxes: Vec::new(),
                        folders: true
                    },
                    "{news}"
                );
            });
        }
    }

    #[test]
    fn folder_news_and_mailbox_news_in_one_burst_are_one_answer() {
        let steps = notifying(Some(
            "* LIST () \"/\" \"Projects\"\r\n* STATUS \"Archive\" (MESSAGES 3 UIDNEXT 9)\r\n",
        ));
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
            assert_eq!(
                changed,
                Notified {
                    mailboxes: vec!["Archive".to_owned()],
                    folders: true
                }
            );
            let quiet = session.wait_changes(Duration::from_millis(100)).unwrap();
            assert!(quiet.is_empty());
        });
    }

    #[test]
    fn a_server_without_the_folder_events_is_asked_again_for_the_message_events() {
        let mut steps = select_inbox(4);
        steps.push(expect(
            SET,
            "<TAG> NO [BADEVENT (MailboxName SubscriptionChange)] not supported\r\n",
        ));
        steps.push(expect(
            &format!("NOTIFY SET {MESSAGES}"),
            "<TAG> OK NOTIFY completed\r\n",
        ));
        steps.push(Step::Send("* 5 EXISTS\r\n".to_owned()));
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
            assert_eq!(changed.mailboxes, ["INBOX"]);
            assert!(!changed.folders);
        });
    }

    #[test]
    fn a_server_that_refuses_the_request_for_any_other_reason_is_an_error() {
        let mut steps = select_inbox(4);
        steps.push(expect(SET, "<TAG> NO [SERVERBUG] try later\r\n"));
        after_login_with("NOTIFY", steps, |session| {
            assert!(
                session
                    .notify(Some("INBOX"), &["Archive".to_owned()])
                    .is_err()
            );
            let error = session.wait_changes(Duration::from_millis(50)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
    }

    #[test]
    fn waiting_without_a_request_or_without_support_is_a_protocol_error() {
        after_login_with("NOTIFY", vec![], |session| {
            let error = session.wait_changes(Duration::from_millis(50)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
        after_login(vec![], |session| {
            let error = session.notify(None, &["Archive".to_owned()]).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
    }
}

mod account {
    use super::*;

    #[test]
    fn namespaces_are_read_when_the_server_has_them() {
        let steps = vec![expect(
            "NAMESPACE",
            "* NAMESPACE ((\"\" \"/\")) ((\"Other Users/\" \"/\")) NIL\r\n<TAG> OK Namespace completed\r\n",
        )];
        after_login_with("NAMESPACE", steps, |session| {
            assert_eq!(
                session.namespace().unwrap(),
                Namespaces {
                    personal: vec![Namespace {
                        prefix: String::new(),
                        delimiter: Some('/'),
                    }],
                    other_users: vec![Namespace {
                        prefix: "Other Users/".to_owned(),
                        delimiter: Some('/'),
                    }],
                    shared: Vec::new(),
                }
            );
        });
    }

    #[test]
    fn without_namespace_the_listing_delimiter_is_the_personal_namespace() {
        let steps = vec![expect(
            "LIST \"\" \"\"",
            "* LIST (\\Noselect) \".\" \"\"\r\n<TAG> OK List completed\r\n",
        )];
        after_login(steps, |session| {
            assert_eq!(
                session.namespace().unwrap().personal,
                [Namespace {
                    prefix: String::new(),
                    delimiter: Some('.'),
                }]
            );
        });
    }

    #[test]
    fn quota_is_reported_in_bytes_and_messages() {
        let steps = vec![expect(
            "GETQUOTAROOT \"INBOX\"",
            "* QUOTAROOT INBOX \"\"\r\n* QUOTA \"\" (STORAGE 10 512 MESSAGE 3 100)\r\n\
<TAG> OK Getquotaroot completed\r\n",
        )];
        after_login_with("QUOTA", steps, |session| {
            let quotas = session.quota_roots("INBOX").unwrap().remove(0).quotas;
            assert_eq!(quotas.len(), 2);
            assert_eq!(quotas[0].resource, QuotaResource::Storage);
            assert_eq!(
                (quotas[0].used, quotas[0].limit),
                (10 * 1024, Some(512 * 1024))
            );
            assert_eq!(quotas[1].resource, QuotaResource::Messages);
            assert_eq!((quotas[1].used, quotas[1].limit), (3, Some(100)));
        });
    }

    #[test]
    fn quota_is_refused_without_the_extension() {
        let seen = after_login(vec![], |session| {
            let error = session.quota_roots("INBOX").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn mailbox_names_are_sent_in_modified_utf7() {
        let ok = "<TAG> OK Done\r\n";
        let steps = vec![
            expect("CREATE \"Arbeit/&AMQ-pfel\"", ok),
            expect("RENAME \"Arbeit/&AMQ-pfel\" \"Work/&XfJT0ZAB-\"", ok),
            expect("SUBSCRIBE \"Work/&XfJT0ZAB-\"", ok),
            expect("UNSUBSCRIBE \"Work/&XfJT0ZAB-\"", ok),
            expect("DELETE \"Work/&XfJT0ZAB-\"", ok),
        ];
        after_login(steps, |session| {
            assert_eq!(session.create("Arbeit/Äpfel").unwrap(), "Arbeit/&AMQ-pfel");
            let renamed = session.rename("Arbeit/&AMQ-pfel", "Work/已发送").unwrap();
            assert_eq!(renamed, "Work/&XfJT0ZAB-");
            session.subscribe(&renamed).unwrap();
            session.unsubscribe(&renamed).unwrap();
            session.delete(&renamed).unwrap();
        });
    }

    #[test]
    fn deleting_the_selected_mailbox_forgets_the_selection() {
        let mut steps = select_inbox(4);
        steps.push(expect("DELETE \"INBOX\"", "<TAG> OK Done\r\n"));
        steps.extend(select_inbox(0));
        let seen = after_login(steps, |session| {
            session.select("INBOX").unwrap();
            session.delete("INBOX").unwrap();
            session.enter("INBOX").unwrap();
        });
        assert_eq!(seen.len(), 4 + 3);
    }
}

mod criteria {
    use fluxmail_proto::SearchCriteria;

    use super::*;

    #[test]
    fn esearch_returns_the_matching_uids() {
        let steps = vec![expect(
            "UID SEARCH RETURN (ALL) UNSEEN",
            "* ESEARCH (TAG \"x\") UID ALL 4,9:10\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH", steps, |session| {
            let criteria = SearchCriteria {
                unread: Some(true),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search(&criteria).unwrap(), [4, 9, 10]);
        });
    }

    #[test]
    fn text_outside_ascii_is_sent_as_a_literal_under_utf8() {
        let steps = vec![
            expect("UID SEARCH CHARSET UTF-8 SUBJECT {7}", "+ go\r\n"),
            expect("Grüße", "* SEARCH 3\r\n<TAG> OK Search completed\r\n"),
        ];
        after_login(steps, |session| {
            let criteria = SearchCriteria {
                subject: Some("Grüße".to_owned()),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search(&criteria).unwrap(), [3]);
        });
    }

    #[test]
    fn gmail_searches_text_with_its_own_syntax() {
        let steps = vec![expect(
            "UID SEARCH X-GM-RAW \"from:ann has:attachment\"",
            "* SEARCH 8\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("X-GM-EXT-1", steps, |session| {
            let criteria = SearchCriteria {
                text: Some("from:ann".to_owned()),
                has_attachments: Some(true),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search(&criteria).unwrap(), [8]);
        });
    }

    #[test]
    fn attachments_are_filtered_from_the_structures_when_the_server_cannot() {
        let with = "* 1 FETCH (UID 5 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)\
(\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") NIL NIL \"BASE64\" 20 NIL \
(\"ATTACHMENT\" (\"FILENAME\" \"a.pdf\")) NIL) \"MIXED\"))\r\n";
        let without =
            "* 2 FETCH (UID 6 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1))\r\n";
        let steps = vec![
            expect(
                "UID SEARCH ALL",
                "* SEARCH 5 6\r\n<TAG> OK Search completed\r\n",
            ),
            expect(
                "UID FETCH 5:6 BODYSTRUCTURE",
                &format!("{with}{without}<TAG> OK Fetch completed\r\n"),
            ),
        ];
        after_login(steps, |session| {
            let criteria = SearchCriteria {
                has_attachments: Some(true),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search(&criteria).unwrap(), [5]);
        });
    }
}

mod utf8 {
    use super::*;

    #[test]
    fn utf8_accept_is_enabled_and_names_then_go_out_unencoded() {
        let steps = vec![
            expect(
                "ENABLE UTF8=ACCEPT",
                "* ENABLED UTF8=ACCEPT\r\n<TAG> OK Enabled\r\n",
            ),
            expect("CREATE \"Arbeit/Äpfel\"", "<TAG> OK Done\r\n"),
        ];
        after_login_with("UTF8=ACCEPT", steps, |session| {
            assert!(session.features().utf8_accept);
            assert_eq!(session.create("Arbeit/Äpfel").unwrap(), "Arbeit/Äpfel");
        });
    }

    #[test]
    fn a_server_that_does_not_enable_it_keeps_modified_utf7() {
        let steps = vec![
            expect("ENABLE UTF8=ACCEPT", "<TAG> NO Not now\r\n"),
            expect("CREATE \"&AMQ-pfel\"", "<TAG> OK Done\r\n"),
        ];
        after_login_with("UTF8=ACCEPT", steps, |session| {
            assert!(!session.features().utf8_accept);
            assert_eq!(session.create("Äpfel").unwrap(), "&AMQ-pfel");
        });
    }
}

mod revisions {
    use super::*;

    #[test]
    fn enabling_imap4rev2_brings_what_it_folds_in_without_it_being_offered() {
        let mut script = login_without_uidplus("IMAP4rev2");
        script.push(expect(
            "ENABLE IMAP4rev2",
            "* ENABLED IMAP4rev2\r\n<TAG> OK Enabled\r\n",
        ));
        let server = FakeServer::start(Transport::Plain, GREETING, script);
        let session = session_of(&server);
        let features = session.features();
        assert!(features.uid_move && features.uidplus && features.list_extended);
        assert!(features.list_status && features.special_use && features.namespace);
        assert!(features.esearch && features.idle && features.binary);
        assert!(features.unselect && features.literal_minus && features.status_size);
        // What rev2 leaves to extensions stays with them.
        assert!(!features.condstore && !features.literal_plus && !features.quota);
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_keeps_rev1_has_only_what_it_offers() {
        let mut script = login_without_uidplus("IMAP4rev2 UNSELECT");
        script.push(expect("ENABLE IMAP4rev2", "<TAG> NO Not now\r\n"));
        let server = FakeServer::start(Transport::Plain, GREETING, script);
        let session = session_of(&server);
        let features = session.features();
        assert!(features.unselect);
        assert!(!features.literal_minus && !features.status_size && !features.uid_move);
        drop(session);
        server.finish();
    }
}

mod literals {
    use super::*;

    #[test]
    fn literal_minus_sends_a_small_literal_without_waiting() {
        let steps = vec![
            expect("APPEND \"Sent\" {5+}", ""),
            expect("Hello", "<TAG> OK [APPENDUID 42 109] Appended\r\n"),
        ];
        after_login_with("LITERAL-", steps, |session| {
            assert!(session.features().literal_minus);
            let stored = session
                .append("Sent", b"Hello", MessageFlags::default(), &[], None)
                .unwrap();
            assert_eq!(stored, Some((42, 109)));
        });
    }

    #[test]
    fn literal_minus_waits_for_the_go_ahead_of_a_literal_over_4096_bytes() {
        let big = "x".repeat(4097);
        let steps = vec![
            expect("APPEND \"Sent\" {4097}", "+ go\r\n"),
            expect(&big, "<TAG> OK [APPENDUID 42 110] Appended\r\n"),
        ];
        after_login_with("LITERAL-", steps, |session| {
            let stored = session
                .append("Sent", big.as_bytes(), MessageFlags::default(), &[], None)
                .unwrap();
            assert_eq!(stored, Some((42, 110)));
        });
    }

    #[test]
    fn literal_minus_sends_a_literal_of_4096_bytes_without_waiting() {
        let edge = "y".repeat(4096);
        let steps = vec![
            expect("APPEND \"Sent\" {4096+}", ""),
            expect(&edge, "<TAG> OK Appended\r\n"),
        ];
        after_login_with("LITERAL-", steps, |session| {
            session
                .append("Sent", edge.as_bytes(), MessageFlags::default(), &[], None)
                .unwrap();
        });
    }
}

mod unselecting {
    use super::*;

    #[test]
    fn the_selected_mailbox_is_unselected_before_it_is_deleted() {
        let mut steps = select_inbox(4);
        steps.extend([
            expect("UNSELECT", "<TAG> OK Unselected\r\n"),
            expect("DELETE \"INBOX\"", "<TAG> OK Done\r\n"),
        ]);
        after_login_with("UNSELECT", steps, |session| {
            session.select("INBOX").unwrap();
            session.delete("INBOX").unwrap();
        });
    }

    #[test]
    fn the_selected_mailbox_is_unselected_before_it_is_renamed() {
        let mut steps = select_inbox(4);
        steps.extend([
            expect("UNSELECT", "<TAG> OK Unselected\r\n"),
            expect("RENAME \"INBOX\" \"Old\"", "<TAG> OK Done\r\n"),
        ]);
        after_login_with("UNSELECT", steps, |session| {
            session.select("INBOX").unwrap();
            assert_eq!(session.rename("INBOX", "Old").unwrap(), "Old");
        });
    }

    #[test]
    fn another_mailbox_is_deleted_without_leaving_the_selection() {
        let mut steps = select_inbox(4);
        steps.push(expect("DELETE \"Archive\"", "<TAG> OK Done\r\n"));
        after_login_with("UNSELECT", steps, |session| {
            session.select("INBOX").unwrap();
            session.delete("Archive").unwrap();
        });
    }

    #[test]
    fn without_unselect_the_mailbox_is_deleted_as_it_is() {
        let mut steps = select_inbox(4);
        steps.push(expect("DELETE \"INBOX\"", "<TAG> OK Done\r\n"));
        let seen = after_login(steps, |session| {
            session.select("INBOX").unwrap();
            session.delete("INBOX").unwrap();
        });
        assert!(seen.iter().all(|command| command != "UNSELECT"));
    }
}

mod sizes {
    use super::*;

    #[test]
    fn status_asks_for_the_size_when_the_server_offers_it() {
        let steps = vec![expect(
            "STATUS \"INBOX\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN SIZE)",
            "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2 SIZE 90210)\r\n\
<TAG> OK Status completed\r\n",
        )];
        after_login_with("STATUS=SIZE", steps, |session| {
            assert_eq!(
                session.status("INBOX").unwrap(),
                MailboxStatus {
                    size: Some(90_210),
                    ..status(3_857_529_045, Some(105), 4, 2, None)
                }
            );
        });
    }

    #[test]
    fn without_the_extension_status_reports_no_size() {
        let steps = vec![expect(
            "STATUS \"INBOX\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
            "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2)\r\n\
<TAG> OK Status completed\r\n",
        )];
        after_login(steps, |session| {
            assert_eq!(session.status("INBOX").unwrap().size, None);
        });
    }
}

mod append_limits {
    use super::*;

    #[test]
    fn a_message_over_the_limit_is_refused_before_any_of_it_is_sent() {
        let seen = after_login_with("APPENDLIMIT=4", Vec::new(), |session| {
            assert_eq!(session.features().max_upload, Some(4));
            assert_eq!(session.append_limit("Sent").unwrap(), Some(4));
            let error = session
                .append("Sent", b"Hello", MessageFlags::default(), &[], None)
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert!(error.message.contains("5 bytes"));
        });
        assert_eq!(seen.len(), 4, "nothing but the login went out");
    }

    #[test]
    fn a_message_within_the_limit_is_sent() {
        let steps = vec![
            expect("APPEND \"Sent\" {5}", "+ go\r\n"),
            expect("Hello", "<TAG> OK [APPENDUID 42 111] Appended\r\n"),
        ];
        after_login_with("APPENDLIMIT=5", steps, |session| {
            let stored = session
                .append("Sent", b"Hello", MessageFlags::default(), &[], None)
                .unwrap();
            assert_eq!(stored, Some((42, 111)));
        });
    }

    #[test]
    fn a_server_without_a_limit_states_none() {
        after_login(Vec::new(), |session| {
            assert_eq!(session.features().max_upload, None);
            assert_eq!(session.append_limit("Sent").unwrap(), None);
        });
    }

    #[test]
    fn a_limit_stated_per_mailbox_is_asked_once_for_each() {
        let steps = vec![
            expect(
                "STATUS \"Sent\" (APPENDLIMIT)",
                "* STATUS Sent (APPENDLIMIT 4)\r\n<TAG> OK Status completed\r\n",
            ),
            expect(
                "STATUS \"Drafts\" (APPENDLIMIT)",
                "* STATUS Drafts (APPENDLIMIT 100)\r\n<TAG> OK Status completed\r\n",
            ),
            expect("APPEND \"Drafts\" {5}", "+ go\r\n"),
            expect("Hello", "<TAG> OK [APPENDUID 42 112] Appended\r\n"),
        ];
        after_login_with("APPENDLIMIT", steps, |session| {
            assert_eq!(session.features().max_upload, None);
            assert_eq!(session.append_limit("Sent").unwrap(), Some(4));
            // The second ask and the check of the append use what was said.
            let error = session
                .append("Sent", b"Hello", MessageFlags::default(), &[], None)
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert_eq!(session.append_limit("Drafts").unwrap(), Some(100));
            session
                .append("Drafts", b"Hello", MessageFlags::default(), &[], None)
                .unwrap();
        });
    }
}

mod appending_together {
    use fluxmail_engine::AppendMessage;

    use super::*;

    fn message<'a>(raw: &'a [u8], flags: MessageFlags) -> AppendMessage<'a> {
        AppendMessage {
            raw,
            flags,
            keywords: &[],
            internal_date: None,
        }
    }

    #[test]
    fn multiappend_sends_every_message_in_one_command() {
        let steps = vec![
            expect("APPEND \"Sent\" (\\Seen) {5}", "+ go\r\n"),
            expect("Hello {5}", "+ go\r\n"),
            expect("World", "<TAG> OK [APPENDUID 42 300:301] Appended\r\n"),
        ];
        after_login_with("MULTIAPPEND", steps, |session| {
            let seen = MessageFlags {
                seen: true,
                ..MessageFlags::default()
            };
            let appended = session
                .append_many(
                    "Sent",
                    &[
                        message(b"Hello", seen),
                        message(b"World", MessageFlags::default()),
                    ],
                )
                .unwrap();
            assert_eq!(appended.stored, [Some((42, 300)), Some((42, 301))]);
            assert!(appended.failure.is_none());
        });
    }

    #[test]
    fn multiappend_stores_all_or_none() {
        let steps = vec![
            expect("APPEND \"Sent\" {5}", "+ go\r\n"),
            expect("Hello {5}", "+ go\r\n"),
            expect("World", "<TAG> NO [OVERQUOTA] Over quota\r\n"),
        ];
        after_login_with("MULTIAPPEND", steps, |session| {
            let appended = session
                .append_many(
                    "Sent",
                    &[
                        message(b"Hello", MessageFlags::default()),
                        message(b"World", MessageFlags::default()),
                    ],
                )
                .unwrap();
            assert!(appended.stored.is_empty());
            assert_eq!(appended.failure.unwrap().kind, RemoteErrorKind::OverQuota);
        });
    }

    #[test]
    fn without_multiappend_the_messages_go_one_after_the_other() {
        let steps = vec![
            expect("APPEND \"Sent\" {5}", "+ go\r\n"),
            expect("Hello", "<TAG> OK [APPENDUID 42 300] Appended\r\n"),
            expect("APPEND \"Sent\" {5}", "+ go\r\n"),
            expect("World", "<TAG> OK [APPENDUID 42 301] Appended\r\n"),
        ];
        after_login(steps, |session| {
            let appended = session
                .append_many(
                    "Sent",
                    &[
                        message(b"Hello", MessageFlags::default()),
                        message(b"World", MessageFlags::default()),
                    ],
                )
                .unwrap();
            assert_eq!(appended.stored, [Some((42, 300)), Some((42, 301))]);
            assert!(appended.failure.is_none());
        });
    }

    #[test]
    fn without_multiappend_a_refusal_keeps_what_came_before_it() {
        let steps = vec![
            expect("APPEND \"Sent\" {5}", "+ go\r\n"),
            expect("Hello", "<TAG> OK [APPENDUID 42 300] Appended\r\n"),
            expect("APPEND \"Sent\" {5}", "<TAG> NO [OVERQUOTA] Over quota\r\n"),
        ];
        after_login(steps, |session| {
            let appended = session
                .append_many(
                    "Sent",
                    &[
                        message(b"Hello", MessageFlags::default()),
                        message(b"World", MessageFlags::default()),
                    ],
                )
                .unwrap();
            assert_eq!(appended.stored, [Some((42, 300))]);
            assert_eq!(appended.failure.unwrap().kind, RemoteErrorKind::OverQuota);
        });
    }

    #[test]
    fn a_message_over_the_limit_refuses_the_whole_command_unsent() {
        let seen = after_login_with("MULTIAPPEND APPENDLIMIT=5", Vec::new(), |session| {
            let appended = session
                .append_many(
                    "Sent",
                    &[
                        message(b"Hello", MessageFlags::default()),
                        message(b"Too long", MessageFlags::default()),
                    ],
                )
                .unwrap();
            assert!(appended.stored.is_empty());
            assert_eq!(appended.failure.unwrap().kind, RemoteErrorKind::Protocol);
        });
        assert_eq!(seen.len(), 4, "nothing but the login went out");
    }

    #[test]
    fn replace_swaps_a_message_of_the_selected_mailbox_in_one_command() {
        let mut steps = select_inbox(4);
        steps.extend([
            expect("UID REPLACE 101 \"Drafts\" (\\Draft) {5}", "+ go\r\n"),
            expect(
                "Hello",
                "* 1 EXPUNGE\r\n<TAG> OK [APPENDUID 42 108] Replace completed\r\n",
            ),
        ]);
        after_login_with("REPLACE", steps, |session| {
            session.select("INBOX").unwrap();
            let draft = MessageFlags {
                draft: true,
                ..MessageFlags::default()
            };
            let stored = session
                .replace(101, "Drafts", &message(b"Hello", draft))
                .unwrap();
            assert_eq!(stored, Some((42, 108)));
        });
    }

    #[test]
    fn replace_is_unsupported_without_the_extension() {
        let seen = after_login(Vec::new(), |session| {
            let error = session
                .replace(101, "Drafts", &message(b"Hello", MessageFlags::default()))
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        });
        assert_eq!(seen.len(), 4, "nothing but the login went out");
    }
}

mod previews {
    use super::*;

    fn with_preview(envelope: String, preview: &str) -> String {
        format!(
            "{} PREVIEW {preview})\r\n",
            envelope.trim_end_matches(")\r\n")
        )
    }

    #[test]
    fn the_server_preview_is_fetched_with_the_envelope() {
        let query = format!("{} PREVIEW (LAZY))", ENVELOPE_QUERY.trim_end_matches(')'));
        let mut steps = select_inbox(4);
        steps.push(expect(
            &format!("FETCH 3:* {query}"),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                with_preview(envelope_104(), "\"Hello there\""),
                with_preview(envelope_103(), "NIL"),
            ),
        ));
        after_login_with("PREVIEW", steps, |session| {
            session.select("INBOX").unwrap();
            let messages = session.fetch_newest(2).unwrap();
            assert_eq!(messages[0].uid, 103);
            assert_eq!(messages[0].preview, None);
            assert_eq!(messages[1].uid, 104);
            assert_eq!(messages[1].preview.as_deref(), Some("Hello there"));
        });
    }

    #[test]
    fn without_the_extension_no_preview_is_asked_for() {
        let mut steps = select_inbox(4);
        steps.push(expect(
            &format!("FETCH 3:* {ENVELOPE_QUERY}"),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                envelope_104(),
                envelope_103()
            ),
        ));
        after_login(steps, |session| {
            session.select("INBOX").unwrap();
            let messages = session.fetch_newest(2).unwrap();
            assert!(messages.iter().all(|message| message.preview.is_none()));
        });
    }
}

mod quotas {
    use super::*;

    #[test]
    fn every_resource_of_every_root_of_the_mailbox_is_reported() {
        let steps = vec![
            expect(
                "GETQUOTAROOT \"INBOX\"",
                "* QUOTAROOT INBOX \"\" \"user\"\r\n\
* QUOTA \"\" (STORAGE 10 512 MESSAGE 3 100 X-OTHER 1 2)\r\n\
<TAG> OK Getquotaroot completed\r\n",
            ),
            // `user` was named without being reported.
            expect(
                "GETQUOTA \"user\"",
                "* QUOTA \"user\" (MAILBOX 2 10 ANNOTATION-STORAGE 4 8)\r\n\
<TAG> OK Getquota completed\r\n",
            ),
        ];
        after_login_with("QUOTA", steps, |session| {
            let roots = session.quota_roots("INBOX").unwrap();
            // A resource without a name here is told apart, not dropped.
            assert_eq!(
                roots[0].others,
                [OtherQuota {
                    resource: "X-OTHER".to_owned(),
                    used: 1,
                    limit: 2,
                }]
            );
            let quotas: Vec<_> = roots
                .into_iter()
                .flat_map(|root| root.quotas)
                .map(|quota| (quota.root, quota.resource, quota.used, quota.limit))
                .collect();
            assert_eq!(
                quotas,
                [
                    (
                        String::new(),
                        QuotaResource::Storage,
                        10 * 1024,
                        Some(512 * 1024)
                    ),
                    (String::new(), QuotaResource::Messages, 3, Some(100)),
                    ("user".to_owned(), QuotaResource::Mailboxes, 2, Some(10)),
                    (
                        "user".to_owned(),
                        QuotaResource::AnnotationStorage,
                        4 * 1024,
                        Some(8 * 1024)
                    ),
                ]
            );
        });
    }

    #[test]
    fn the_account_quota_is_asked_for_when_the_mailbox_roots_lack_it() {
        let steps = vec![
            expect(
                "GETQUOTAROOT \"INBOX\"",
                "* QUOTAROOT INBOX \"user\"\r\n* QUOTA \"user\" (STORAGE 1 2)\r\n\
<TAG> OK Getquotaroot completed\r\n",
            ),
            expect(
                "GETQUOTA \"\"",
                "* QUOTA \"\" (MESSAGE 5 50)\r\n<TAG> OK Getquota completed\r\n",
            ),
        ];
        after_login_with("QUOTA", steps, |session| {
            let roots = session.quota_roots("INBOX").unwrap();
            assert_eq!(roots.len(), 2);
            assert_eq!(roots[0].root, "user");
            assert_eq!(roots[1].root, "");
            let quota = &roots[1].quotas[0];
            assert_eq!(quota.resource, QuotaResource::Messages);
            assert_eq!((quota.used, quota.limit), (5, Some(50)));
        });
    }

    #[test]
    fn a_root_the_server_refuses_to_report_is_left_out() {
        let steps = vec![
            expect(
                "GETQUOTAROOT \"INBOX\"",
                "* QUOTAROOT INBOX \"\" \"user\"\r\n* QUOTA \"\" (STORAGE 10 512)\r\n\
<TAG> OK Getquotaroot completed\r\n",
            ),
            expect("GETQUOTA \"user\"", "<TAG> NO Permission denied\r\n"),
        ];
        after_login_with("QUOTA", steps, |session| {
            assert_eq!(session.quota_roots("INBOX").unwrap().len(), 1);
        });
    }
}

mod object_ids {
    use super::*;

    /// `envelope` with the object ids OBJECTID adds to a `FETCH` answer.
    fn with_ids(envelope: String, email: &str, thread: &str) -> String {
        envelope.replacen(
            " BODY[",
            &format!(" EMAILID ({email}) THREADID {thread} BODY["),
            1,
        )
    }

    /// `ENVELOPE_QUERY` with the object ids a server with OBJECTID is asked.
    fn query_with_ids() -> String {
        let query = ENVELOPE_QUERY.strip_suffix(')').unwrap();
        format!("{query} EMAILID THREADID)")
    }

    #[test]
    fn a_server_with_objectid_is_asked_for_and_gives_the_email_and_thread_ids() {
        let steps = vec![expect(
            &format!("UID FETCH 41:42 {}", query_with_ids()),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                with_ids(
                    envelope(4, 41, "", "06-Feb-2024 21:52:25 +0100", 20, HEADER_104),
                    "M41",
                    "NIL"
                ),
                with_ids(
                    envelope(5, 42, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
                    "M42",
                    "(T9)"
                ),
            ),
        )];
        after_login_with("OBJECTID", steps, |session| {
            assert!(session.features().objectid);
            let found = session.fetch_uids(&[41, 42]).unwrap();
            assert_eq!(found.len(), 2);
            assert_eq!(found[0].email_id.as_deref(), Some("M41"));
            // `THREADID NIL`: the server cannot say.
            assert_eq!(found[0].thread_id, None);
            assert_eq!(found[1].email_id.as_deref(), Some("M42"));
            assert_eq!(found[1].thread_id.as_deref(), Some("T9"));
        });
    }

    #[test]
    fn a_server_without_objectid_is_not_asked_and_messages_carry_no_ids() {
        let steps = vec![expect(
            &format!("UID FETCH 42 {ENVELOPE_QUERY}"),
            &format!(
                "{}<TAG> OK Fetch completed\r\n",
                envelope(5, 42, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
            ),
        )];
        after_login(steps, |session| {
            assert!(!session.features().objectid);
            let found = session.fetch_uids(&[42]).unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].email_id, None);
            assert_eq!(found[0].thread_id, None);
        });
    }
}

mod part_ranges {
    use super::*;

    fn fetched(section: &str, window: u32, data: &str) -> String {
        format!(
            "* 1 FETCH (UID 104 BINARY[{section}]<{window}> {})\r\n<TAG> OK Fetch completed\r\n",
            literal(data)
        )
    }

    #[test]
    fn binary_cuts_and_decodes_on_the_server() {
        let steps = vec![expect(
            "UID FETCH 104 (BINARY.PEEK[2]<6.5>)",
            &fetched("2", 6, "world"),
        )];
        after_login_with("BINARY", steps, |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 6, 5).unwrap(),
                Some(b"world".to_vec())
            );
        });
    }

    #[test]
    fn a_flag_change_beside_a_range_is_not_its_end() {
        let flags = "* 1 FETCH (UID 104 FLAGS (\\Seen))\r\n";
        let range = "UID FETCH 104 (BINARY.PEEK[2]<6.5>)";
        let steps = vec![
            expect(range, &format!("{flags}{}", fetched("2", 6, "world"))),
            // Only the flags: the message went before its content was read.
            expect(range, &format!("{flags}<TAG> OK Fetch completed\r\n")),
        ];
        after_login_with("BINARY", steps, |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 6, 5).unwrap(),
                Some(b"world".to_vec())
            );
            assert_eq!(session.fetch_section_range(104, &pdf, 6, 5).unwrap(), None);
        });
    }

    #[test]
    fn a_part_in_no_encoding_is_cut_by_body_peek_even_with_binary() {
        let steps = vec![expect(
            "UID FETCH 104 (BODY.PEEK[1]<2.3>)",
            &format!(
                "* 1 FETCH (UID 104 BODY[1]<2> {})\r\n<TAG> OK Fetch completed\r\n",
                literal("llo")
            ),
        )];
        after_login_with("BINARY", steps, |session| {
            let text = part("1", "text/plain", PartEncoding::SevenBit);
            assert_eq!(
                session.fetch_section_range(104, &text, 2, 3).unwrap(),
                Some(b"llo".to_vec())
            );
        });
    }

    #[test]
    fn without_binary_an_encoded_part_is_read_whole_decoded_and_cut_here() {
        let steps = vec![expect(
            "UID FETCH 104 (BODY.PEEK[2])",
            &format!(
                "* 1 FETCH (UID 104 BODY[2] {})\r\n<TAG> OK Fetch completed\r\n",
                literal("aGVsbG8gd29ybGQ=")
            ),
        )];
        after_login(steps, |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 6, 5).unwrap(),
                Some(b"world".to_vec())
            );
        });
    }

    #[test]
    fn a_part_the_server_cannot_decode_is_read_whole_and_cut_here() {
        let steps = vec![
            expect(
                "UID FETCH 104 (BINARY.PEEK[2]<6.5>)",
                "<TAG> NO [UNKNOWN-CTE] Cannot decode\r\n",
            ),
            expect(
                "UID FETCH 104 (BODY.PEEK[2])",
                &format!(
                    "* 1 FETCH (UID 104 BODY[2] {})\r\n<TAG> OK Fetch completed\r\n",
                    literal("aGVsbG8gd29ybGQ=")
                ),
            ),
        ];
        after_login_with("BINARY", steps, |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 6, 5).unwrap(),
                Some(b"world".to_vec())
            );
        });
    }

    #[test]
    fn a_range_past_the_end_is_empty_and_a_missing_message_has_none() {
        let steps = vec![
            expect(
                "UID FETCH 104 (BINARY.PEEK[2]<500.5>)",
                &fetched("2", 500, ""),
            ),
            expect(
                "UID FETCH 999 (BINARY.PEEK[2]<0.5>)",
                "<TAG> OK Fetch completed\r\n",
            ),
        ];
        after_login_with("BINARY", steps, |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 500, 5).unwrap(),
                Some(Vec::new())
            );
            assert_eq!(session.fetch_section_range(999, &pdf, 0, 5).unwrap(), None);
        });
    }

    #[test]
    fn an_empty_range_asks_nothing() {
        after_login_with("BINARY", Vec::new(), |session| {
            let pdf = part("2", "application/pdf", PartEncoding::Base64);
            assert_eq!(
                session.fetch_section_range(104, &pdf, 0, 0).unwrap(),
                Some(Vec::new())
            );
        });
    }
}

mod newest_hits {
    use fluxmail_proto::SearchCriteria;

    use super::*;

    fn unread() -> SearchCriteria {
        SearchCriteria {
            unread: Some(true),
            ..SearchCriteria::default()
        }
    }

    #[test]
    fn partial_esearch_returns_only_the_newest_window() {
        let steps = vec![expect(
            "UID SEARCH RETURN (COUNT PARTIAL -1:-2) UNSEEN",
            "* ESEARCH (TAG \"x\") UID COUNT 5 PARTIAL (-1:-2 104:105)\r\n\
<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH PARTIAL SORT", steps, |session| {
            assert_eq!(session.search_newest(&unread(), 2).unwrap(), [104, 105]);
        });
    }

    #[test]
    fn a_partial_window_with_no_hits_is_empty() {
        let steps = vec![expect(
            "UID SEARCH RETURN (COUNT PARTIAL -1:-2) UNSEEN",
            "* ESEARCH (TAG \"x\") UID COUNT 0 PARTIAL (-1:-2 NIL)\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH PARTIAL", steps, |session| {
            assert!(session.search_newest(&unread(), 2).unwrap().is_empty());
        });
    }

    #[test]
    fn sort_by_date_keeps_the_newest_and_hands_them_back_ascending() {
        let steps = vec![expect(
            "UID SORT (REVERSE DATE) UTF-8 UNSEEN",
            "* SORT 9 4 7 2\r\n<TAG> OK Sort completed\r\n",
        )];
        // ESEARCH without PARTIAL cannot cut: SORT does.
        after_login_with("ESEARCH SORT", steps, |session| {
            assert_eq!(session.search_newest(&unread(), 3).unwrap(), [4, 7, 9]);
        });
    }

    #[test]
    fn a_server_with_neither_cuts_a_full_search_here() {
        let steps = vec![expect(
            "UID SEARCH UNSEEN",
            "* SEARCH 2 4 9 10\r\n<TAG> OK Search completed\r\n",
        )];
        after_login(steps, |session| {
            assert_eq!(session.search_newest(&unread(), 2).unwrap(), [9, 10]);
            assert!(session.search_newest(&unread(), 0).unwrap().is_empty());
        });
    }

    #[test]
    fn a_filter_the_server_cannot_apply_runs_before_the_cut() {
        let with = |uid: u32| {
            format!(
                "* {uid} FETCH (UID {uid} BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)\
(\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") NIL NIL \"BASE64\" 20 NIL \
(\"ATTACHMENT\" (\"FILENAME\" \"a.pdf\")) NIL) \"MIXED\"))\r\n"
            )
        };
        let steps = vec![
            expect(
                "UID SEARCH RETURN (ALL) ALL",
                "* ESEARCH (TAG \"x\") UID ALL 5:6\r\n<TAG> OK Search completed\r\n",
            ),
            expect(
                "UID FETCH 5:6 BODYSTRUCTURE",
                &format!("{}{}<TAG> OK Fetch completed\r\n", with(5), with(6)),
            ),
        ];
        after_login_with("ESEARCH PARTIAL SORT", steps, |session| {
            let criteria = SearchCriteria {
                has_attachments: Some(true),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search_newest(&criteria, 1).unwrap(), [6]);
        });
    }

    fn envelopes() -> String {
        format!(
            "{}{}<TAG> OK Fetch completed\r\n",
            envelope(8, 105, "", "08-Feb-2024 21:52:25 +0100", 40, HEADER_104),
            envelope(7, 104, "", "07-Feb-2024 21:52:25 +0100", 30, HEADER_104),
        )
    }

    #[test]
    fn searchres_chains_the_search_into_the_fetch_without_a_uid_list() {
        let steps = vec![
            expect(
                "UID SEARCH RETURN (SAVE PARTIAL -1:-2) UNSEEN",
                "* ESEARCH (TAG \"x\") UID PARTIAL (-1:-2 104:105)\r\n<TAG> OK Search completed\r\n",
            ),
            expect(&format!("UID FETCH $ {ENVELOPE_QUERY}"), &envelopes()),
        ];
        after_login_with("ESEARCH PARTIAL SEARCHRES", steps, |session| {
            let found = session.search_fetch(&unread(), 2).unwrap().unwrap();
            let uids: Vec<u32> = found.iter().map(|message| message.uid).collect();
            assert_eq!(uids, [104, 105]);
            assert!(
                session
                    .search_fetch(&unread(), 0)
                    .unwrap()
                    .unwrap()
                    .is_empty()
            );
        });
    }

    #[test]
    fn without_searchres_partial_or_esearch_nothing_is_chained() {
        for extensions in [
            "",
            "ESEARCH PARTIAL",
            "ESEARCH SEARCHRES",
            "PARTIAL SEARCHRES",
        ] {
            after_login_with(extensions, Vec::new(), |session| {
                assert!(session.search_fetch(&unread(), 2).unwrap().is_none());
            });
        }
    }

    #[test]
    fn a_filter_the_server_cannot_apply_is_not_chained() {
        after_login_with("ESEARCH PARTIAL SEARCHRES", Vec::new(), |session| {
            let criteria = SearchCriteria {
                has_attachments: Some(false),
                ..SearchCriteria::default()
            };
            assert!(session.search_fetch(&criteria, 2).unwrap().is_none());
        });
    }
}

mod shared_mailboxes {
    use fluxmail_proto::MailboxRights;

    use super::*;

    const LISTING: &str = "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
* LIST (\\Noselect \\HasChildren) \"/\" \"Other Users\"\r\n\
* LIST (\\HasNoChildren) \"/\" \"Other Users/bob\"\r\n\
* LIST (\\HasNoChildren) \"/\" \"Shared/Team\"\r\n\
<TAG> OK List completed\r\n";
    const NAMESPACES: &str = "* NAMESPACE ((\"\" \"/\")) ((\"Other Users/\" \"/\")) \
((\"Shared/\" \"/\"))\r\n<TAG> OK Namespace completed\r\n";

    /// The `STATUS` of each selectable mailbox of [`LISTING`].
    fn statuses() -> [Step; 3] {
        [
            refused_status("\"INBOX\""),
            refused_status("\"Other Users/bob\""),
            refused_status("\"Shared/Team\""),
        ]
    }

    fn listing() -> Vec<Step> {
        let mut steps = vec![
            expect("LIST \"\" \"*\"", LISTING),
            expect("LSUB \"\" \"*\"", "<TAG> OK Lsub completed\r\n"),
        ];
        steps.extend(statuses());
        steps.push(expect("NAMESPACE", NAMESPACES));
        steps
    }

    fn named<'a>(mailboxes: &'a [RemoteMailbox], remote: &str) -> &'a RemoteMailbox {
        mailboxes
            .iter()
            .find(|mailbox| mailbox.remote == remote)
            .unwrap()
    }

    #[test]
    fn what_the_list_carries_finds_mailboxes_by_the_name_the_server_sent() {
        let sent = "Shared/&XfJT0ZAB-";
        let listing = format!(
            "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
* METADATA \"Inbox\" (/private/vendor/fluxmail/color \"ink,paper\")\r\n\
* LIST (\\HasNoChildren) \"/\" \"{sent}\"\r\n\
* MYRIGHTS \"{sent}\" lr\r\n\
* METADATA \"{sent}\" (/private/vendor/fluxmail/color \"ink,sand\")\r\n\
<TAG> OK List completed\r\n"
        );
        let steps = vec![
            expect(
                "LIST \"\" \"*\" RETURN (SUBSCRIBED METADATA (/private/vendor/fluxmail/color \
/private/color) MYRIGHTS)",
                &listing,
            ),
            refused_status("\"INBOX\""),
            refused_status(&format!("\"{sent}\"")),
            expect("NAMESPACE", NAMESPACES),
        ];
        after_login_with(
            "LIST-EXTENDED NAMESPACE ACL METADATA LIST-METADATA LIST-MYRIGHTS",
            steps,
            |session| {
                let mailboxes = session.list().unwrap();
                let background = |remote| {
                    let color = named(&mailboxes, remote).color.as_ref();
                    color.map(|color| color.background.as_str())
                };
                assert_eq!(background("INBOX"), Some("paper"));
                assert_eq!(background(sent), Some("sand"));
                let sent = named(&mailboxes, sent);
                assert_eq!(sent.path, ["Shared", "已发送"]);
                assert_eq!(
                    sent.rights,
                    Some(MailboxRights {
                        read: true,
                        ..MailboxRights::default()
                    })
                );
            },
        );
    }

    #[test]
    fn the_list_itself_carries_colors_and_rights_where_the_server_can() {
        let listing = "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
* METADATA \"INBOX\" (/private/vendor/fluxmail/color \"#ffffff,#336699\")\r\n\
* LIST (\\Noselect \\HasChildren) \"/\" \"Other Users\"\r\n\
* LIST (\\HasNoChildren) \"/\" \"Other Users/bob\"\r\n\
* MYRIGHTS \"Other Users/bob\" lr\r\n\
* METADATA \"Other Users/bob\" (/private/color NIL)\r\n\
* LIST (\\HasNoChildren) \"/\" \"Shared/Team\"\r\n\
* MYRIGHTS \"Shared/Team\" lrswipkxtea\r\n\
<TAG> OK List completed\r\n";
        // One LIST, the statuses it lacks, then NAMESPACE: no `MYRIGHTS` or
        // `GETMETADATA` for each mailbox.
        let mut steps = vec![expect(
            "LIST \"\" \"*\" RETURN (SUBSCRIBED METADATA (/private/vendor/fluxmail/color \
/private/color) MYRIGHTS)",
            listing,
        )];
        steps.extend(statuses());
        steps.push(expect("NAMESPACE", NAMESPACES));
        after_login_with(
            "LIST-EXTENDED NAMESPACE ACL METADATA LIST-METADATA LIST-MYRIGHTS",
            steps,
            |session| {
                let mailboxes = session.list().unwrap();
                let inbox = named(&mailboxes, "INBOX");
                assert_eq!(inbox.color.as_ref().unwrap().background, "#336699");
                // Rights are the shared mailboxes' alone, as without it.
                assert_eq!(inbox.rights, None);
                let bob = named(&mailboxes, "Other Users/bob");
                assert!(bob.shared && bob.color.is_none());
                assert_eq!(
                    bob.rights,
                    Some(MailboxRights {
                        read: true,
                        ..MailboxRights::default()
                    })
                );
                assert_eq!(
                    named(&mailboxes, "Shared/Team").rights,
                    Some(MailboxRights::ALL)
                );
            },
        );
    }

    #[test]
    fn other_users_and_shared_mailboxes_are_marked_with_their_rights() {
        let mut steps = listing();
        steps.push(expect(
            "MYRIGHTS \"Other Users/bob\"",
            "* MYRIGHTS \"Other Users/bob\" lr\r\n<TAG> OK Myrights completed\r\n",
        ));
        steps.push(expect(
            "MYRIGHTS \"Shared/Team\"",
            "* MYRIGHTS \"Shared/Team\" lrswipkxtea\r\n<TAG> OK Myrights completed\r\n",
        ));
        after_login_with("NAMESPACE ACL", steps, |session| {
            let mailboxes = session.list().unwrap();

            let inbox = named(&mailboxes, "INBOX");
            assert!(!inbox.shared);
            assert_eq!(inbox.rights, None);

            // The folder that only holds the namespace is not asked about.
            let container = named(&mailboxes, "Other Users");
            assert!(container.shared);
            assert_eq!(container.rights, None);

            let bob = named(&mailboxes, "Other Users/bob");
            assert!(bob.shared);
            assert_eq!(
                bob.rights,
                Some(MailboxRights {
                    read: true,
                    ..MailboxRights::default()
                })
            );
            let team = named(&mailboxes, "Shared/Team");
            assert!(team.shared);
            assert_eq!(team.rights, Some(MailboxRights::ALL));
        });
    }

    #[test]
    fn without_acl_the_mailboxes_are_marked_and_no_right_is_known() {
        let seen = after_login_with("NAMESPACE", listing(), |session| {
            let mailboxes = session.list().unwrap();
            let bob = named(&mailboxes, "Other Users/bob");
            assert!(bob.shared);
            assert_eq!(bob.rights, None);
        });
        assert!(!seen.iter().any(|command| command.contains("MYRIGHTS")));
    }

    #[test]
    fn a_server_that_refuses_myrights_leaves_the_rights_unknown() {
        let mut steps = listing();
        steps.push(expect(
            "MYRIGHTS \"Other Users/bob\"",
            "<TAG> NO Permission denied\r\n",
        ));
        steps.push(expect(
            "MYRIGHTS \"Shared/Team\"",
            "* MYRIGHTS \"Shared/Team\" lr\r\n<TAG> OK Myrights completed\r\n",
        ));
        after_login_with("NAMESPACE ACL", steps, |session| {
            let mailboxes = session.list().unwrap();
            let bob = named(&mailboxes, "Other Users/bob");
            assert!(bob.shared);
            assert_eq!(bob.rights, None);
            assert!(named(&mailboxes, "Shared/Team").rights.is_some());
        });
    }

    #[test]
    fn without_namespace_nothing_is_shared() {
        let mut steps = vec![
            expect("LIST \"\" \"*\"", LISTING),
            expect("LSUB \"\" \"*\"", "<TAG> OK Lsub completed\r\n"),
        ];
        steps.extend(statuses());
        after_login_with("ACL", steps, |session| {
            let mailboxes = session.list().unwrap();
            assert!(mailboxes.iter().all(|mailbox| !mailbox.shared));
            assert!(mailboxes.iter().all(|mailbox| mailbox.rights.is_none()));
        });
    }
}

mod access_lists {
    use super::*;

    #[test]
    fn before_rfc_4314_c_creates_and_d_deletes() {
        let steps = vec![
            expect(
                "GETACL \"INBOX\"",
                "* ACL INBOX bob lrswipcda\r\n<TAG> OK Getacl completed\r\n",
            ),
            expect(
                "LISTRIGHTS \"INBOX\" \"bob\"",
                "* LISTRIGHTS INBOX bob \"\" l r s w i p c d a\r\n<TAG> OK Listrights completed\r\n",
            ),
            // Down to `lr`: what creates and deletes goes too.
            expect(
                "SETACL \"INBOX\" \"bob\" \"-swipcda\"",
                "<TAG> OK Setacl completed\r\n",
            ),
            expect(
                "SETACL \"INBOX\" \"bob\" \"+cd\"",
                "<TAG> OK Setacl completed\r\n",
            ),
        ];
        after_login_with("ACL", steps, |session| {
            assert_eq!(session.acl("INBOX").unwrap()[0].rights, "lrswipkxtea");
            let offered = session.list_rights("INBOX", "bob").unwrap();
            assert_eq!(offered.required, "");
            assert_eq!(
                offered.optional,
                ["l", "r", "s", "w", "i", "p", "kx", "te", "a"]
            );
            session.set_acl("INBOX", "bob", "-swipkxtea").unwrap();
            session.set_acl("INBOX", "bob", "+kxte").unwrap();
        });
    }

    #[test]
    fn a_server_that_lists_its_rights_gets_and_gives_them_as_they_are() {
        let steps = vec![
            expect(
                "GETACL \"INBOX\"",
                "* ACL INBOX bob lrkxtecd\r\n<TAG> OK Getacl completed\r\n",
            ),
            expect(
                "SETACL \"INBOX\" \"bob\" \"-kxte\"",
                "<TAG> OK Setacl completed\r\n",
            ),
        ];
        after_login_with("ACL RIGHTS=kxte", steps, |session| {
            assert_eq!(session.acl("INBOX").unwrap()[0].rights, "lrkxtecd");
            session.set_acl("INBOX", "bob", "-kxte").unwrap();
        });
    }
}

mod setting_quotas {
    use super::*;
    use fluxmail_proto::QuotaLimit;

    #[test]
    fn limits_go_in_the_units_the_server_counts() {
        let steps = vec![
            expect(
                "GETQUOTA \"user\"",
                "* QUOTA \"user\" (STORAGE 0 9)\r\n<TAG> OK Getquota completed\r\n",
            ),
            expect(
                "SETQUOTA \"user\" (STORAGE 3 MESSAGE 100)",
                "* QUOTA \"user\" (STORAGE 0 3 MESSAGE 0 100)\r\n<TAG> OK Setquota completed\r\n",
            ),
        ];
        after_login_with("QUOTA", steps, |session| {
            session
                .set_quota(
                    "user",
                    &[
                        QuotaLimit {
                            resource: QuotaResource::Storage,
                            limit: 2049,
                        },
                        QuotaLimit {
                            resource: QuotaResource::Messages,
                            limit: 100,
                        },
                    ],
                )
                .unwrap();
        });
    }

    #[test]
    fn a_refusal_keeps_its_kind_and_a_server_without_quota_is_not_asked() {
        let steps = vec![
            expect(
                "GETQUOTA \"\"",
                "* QUOTA \"\" ()\r\n<TAG> OK Getquota completed\r\n",
            ),
            expect(
                "SETQUOTA \"\" (MESSAGE 5)",
                "<TAG> NO [NOPERM] Only an administrator may\r\n",
            ),
        ];
        let limits = [QuotaLimit {
            resource: QuotaResource::Messages,
            limit: 5,
        }];
        after_login_with("QUOTA", steps, |session| {
            let error = session.set_quota("", &limits).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Denied);
        });
        after_login(Vec::new(), |session| {
            let error = session.set_quota("", &limits).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
    }

    #[test]
    fn limits_without_a_name_here_are_sent_back_as_they_are() {
        let steps = vec![
            expect(
                "GETQUOTA \"user\"",
                "* QUOTA \"user\" (STORAGE 1 9 X-FILES 4 70 MESSAGE 2 8)\r\n\
<TAG> OK Getquota completed\r\n",
            ),
            expect(
                "SETQUOTA \"user\" (MESSAGE 5 X-FILES 70)",
                "<TAG> OK Setquota completed\r\n",
            ),
        ];
        after_login_with("QUOTA", steps, |session| {
            session
                .set_quota(
                    "user",
                    &[QuotaLimit {
                        resource: QuotaResource::Messages,
                        limit: 5,
                    }],
                )
                .unwrap();
        });
    }

    #[test]
    fn nothing_is_set_when_the_other_limits_are_not_known_or_cannot_be_sent() {
        for answer in [
            "<TAG> NO Not yours to ask\r\n",
            "<TAG> OK Getquota completed\r\n",
            "* QUOTA \"user\" (\"X FILES\" 4 70)\r\n<TAG> OK Getquota completed\r\n",
        ] {
            let steps = vec![expect("GETQUOTA \"user\"", answer)];
            after_login_with("QUOTA", steps, |session| {
                let error = session.set_quota("user", &[]).unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol, "{answer}");
            });
        }
    }
}

mod multisearch {
    use fluxmail_proto::SearchCriteria;

    use super::*;

    fn criteria() -> SearchCriteria {
        SearchCriteria {
            subject: Some("invoice".to_owned()),
            ..SearchCriteria::default()
        }
    }

    #[test]
    fn one_command_searches_every_mailbox_and_names_the_hits_by_mailbox() {
        let steps = vec![expect(
            "ESEARCH IN (mailboxes (\"INBOX\" \"&XfJT0ZAB-\" \"Empty\")) RETURN (ALL) \
SUBJECT \"invoice\"",
            "* ESEARCH (TAG \"a1\" MAILBOX \"INBOX\" UIDVALIDITY 7) UID ALL 4,6:8\r\n\
* ESEARCH (TAG \"a1\" MAILBOX \"&XfJT0ZAB-\" UIDVALIDITY 9) UID ALL 3:4\r\n\
* ESEARCH (TAG \"a1\" MAILBOX \"Empty\" UIDVALIDITY 2) UID\r\n\
<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH MULTISEARCH", steps, |session| {
            let names: Vec<String> = ["INBOX", "&XfJT0ZAB-", "Empty"].map(str::to_owned).into();
            let hits = session
                .search_mailboxes(&names, &criteria(), 3)
                .unwrap()
                .unwrap();
            // Newest three of the inbox's four; the mailbox without hits is
            // left out.
            assert_eq!(hits.len(), 2);
            assert_eq!(
                (
                    hits[0].remote.as_str(),
                    hits[0].uid_validity,
                    hits[0].uids.clone()
                ),
                ("INBOX", 7, vec![6, 7, 8])
            );
            assert_eq!(
                (
                    hits[1].remote.as_str(),
                    hits[1].uid_validity,
                    hits[1].uids.clone()
                ),
                ("&XfJT0ZAB-", 9, vec![3, 4])
            );
        });
    }

    #[test]
    fn a_server_without_multisearch_is_not_asked() {
        after_login_with("ESEARCH", Vec::new(), |session| {
            let names = vec!["INBOX".to_owned(), "Archive".to_owned()];
            assert!(
                session
                    .search_mailboxes(&names, &criteria(), 3)
                    .unwrap()
                    .is_none()
            );
        });
    }
}

mod search_extensions {
    use fluxmail_proto::SearchCriteria;

    use super::*;

    #[test]
    fn the_capabilities_switch_the_keys_that_are_sent() {
        let steps = vec![expect(
            "UID SEARCH RETURN (ALL) FUZZY SUBJECT \"offer\" SAVEDSINCE 07-Feb-2024 OLDER 3600",
            "* ESEARCH (TAG \"a1\") UID ALL 5\r\n<TAG> OK Search completed\r\n",
        )];
        after_login_with("ESEARCH SEARCH=FUZZY SAVEDATE WITHIN", steps, |session| {
            let criteria = SearchCriteria {
                subject: Some("offer".to_owned()),
                fuzzy: true,
                saved_since: Some(1_707_307_200),
                older_than: Some(3600),
                ..SearchCriteria::default()
            };
            assert_eq!(session.search(&criteria).unwrap(), [5]);
        });
    }
}

mod catenate_and_urlauth {
    use fluxmail_engine::{CatenatePart, MessageUrl, UrlAccess};

    use super::*;

    const SENT_MESSAGE: MessageUrl<'static> = MessageUrl {
        mailbox: "Sent",
        uid_validity: 7,
        uid: 20,
        section: None,
        partial: None,
    };

    fn known(session: &mut ImapSession) {
        session.set_origin(USERNAME, HOST, 993);
    }

    #[test]
    fn catenate_mixes_texts_and_urls_in_one_append() {
        let steps = vec![
            expect(
                "APPEND \"Sent\" (\\Seen) CATENATE (URL \"/Drafts;UIDVALIDITY=7/;UID=20/;SECTION=1\" TEXT {5}",
                "+ go\r\n",
            ),
            expect(
                "Hello URL \"/Drafts;UIDVALIDITY=7/;UID=20/;SECTION=2.1\")",
                "<TAG> OK [APPENDUID 42 107] Appended\r\n",
            ),
        ];
        after_login_with("CATENATE", steps, |session| {
            let section = |section| MessageUrl {
                mailbox: "Drafts",
                uid_validity: 7,
                uid: 20,
                section: Some(section),
                partial: None,
            };
            let seen = MessageFlags {
                seen: true,
                ..MessageFlags::default()
            };
            let stored = session
                .append_catenated(
                    "Sent",
                    &[
                        CatenatePart::Url(section("1")),
                        CatenatePart::Text(b"Hello"),
                        CatenatePart::Url(section("2.1")),
                    ],
                    seen,
                    &[],
                    None,
                )
                .unwrap();
            assert_eq!(stored, Some((42, 107)));
        });
    }

    #[test]
    fn catenate_creates_a_missing_mailbox_like_append() {
        let steps = vec![
            expect("APPEND \"Sent\" CATENATE (TEXT {5}", "+ go\r\n"),
            expect("Hello)", "<TAG> NO [TRYCREATE] No such mailbox\r\n"),
            expect("CREATE \"Sent\"", "<TAG> OK Created\r\n"),
            expect("APPEND \"Sent\" CATENATE (TEXT {5}", "+ go\r\n"),
            expect("Hello)", "<TAG> OK [APPENDUID 42 1] Appended\r\n"),
        ];
        after_login_with("CATENATE", steps, |session| {
            let stored = session
                .append_catenated(
                    "Sent",
                    &[CatenatePart::Text(b"Hello")],
                    MessageFlags::default(),
                    &[],
                    None,
                )
                .unwrap();
            assert_eq!(stored, Some((42, 1)));
        });
    }

    #[test]
    fn a_refused_url_is_a_refusal_that_names_the_cause() {
        let steps = vec![expect(
            "APPEND \"Sent\" CATENATE (URL \"/Drafts;UIDVALIDITY=7/;UID=20\")",
            "<TAG> NO [BADURL \"/Drafts;UIDVALIDITY=7/;UID=20\"] No such message\r\n",
        )];
        after_login_with("CATENATE", steps, |session| {
            let error = session
                .append_catenated(
                    "Sent",
                    &[CatenatePart::Url(MessageUrl {
                        mailbox: "Drafts",
                        ..SENT_MESSAGE
                    })],
                    MessageFlags::default(),
                    &[],
                    None,
                )
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert!(error.message.contains("could not resolve a URL"));
        });
    }

    #[test]
    fn catenate_without_the_capability_sends_nothing() {
        let seen = after_login(vec![], |session| {
            let error = session
                .append_catenated(
                    "Sent",
                    &[CatenatePart::Text(b"Hello")],
                    MessageFlags::default(),
                    &[],
                    None,
                )
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        });
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn genurlauth_names_the_account_and_returns_the_authorized_urls() {
        let rump = "imap://alice%40example.org@imap.example.org/Sent;UIDVALIDITY=7/;UID=20;URLAUTH=submit+alice%40example.org";
        let steps = vec![expect(
            &format!("GENURLAUTH \"{rump}\" INTERNAL"),
            &format!(
                "* GENURLAUTH \"{rump}:internal:91354a473744909de610943775f92038\"\r\n<TAG> OK GENURLAUTH completed\r\n"
            ),
        )];
        after_login_with("URLAUTH", steps, |session| {
            known(session);
            let urls = session
                .authorize_urls(&[(SENT_MESSAGE, UrlAccess::Submit)])
                .unwrap();
            assert_eq!(
                urls,
                [format!("{rump}:internal:91354a473744909de610943775f92038")]
            );
        });
    }

    #[test]
    fn genurlauth_that_answers_fewer_urls_than_asked_fails() {
        let steps = vec![expect(
            "GENURLAUTH \"imap://alice%40example.org@imap.example.org/Sent;UIDVALIDITY=7/;UID=20;URLAUTH=user+alice%40example.org\" INTERNAL",
            "<TAG> OK GENURLAUTH completed\r\n",
        )];
        after_login_with("URLAUTH", steps, |session| {
            known(session);
            let error = session
                .authorize_urls(&[(SENT_MESSAGE, UrlAccess::User)])
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
        });
    }

    #[test]
    fn urlauth_needs_the_capability_and_a_known_user() {
        let seen = after_login(vec![], |session| {
            known(session);
            let error = session
                .authorize_urls(&[(SENT_MESSAGE, UrlAccess::Submit)])
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            let error = session.reset_url_key(Some("Sent")).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            let error = session.fetch_url("imap://x").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        });
        assert_eq!(seen.len(), 4);
        // The server offers it, but a client certificate login names nobody.
        let seen = after_login_with("URLAUTH", vec![], |session| {
            let error = session
                .authorize_urls(&[(SENT_MESSAGE, UrlAccess::Submit)])
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            assert!(error.message.contains("user name"));
        });
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn urlfetch_returns_the_data_or_none_for_a_url_the_server_cannot_resolve() {
        let steps = vec![
            expect(
                "URLFETCH \"imap://a/Sent;UID=1;URLAUTH=user+a:internal:00\"",
                &format!(
                    "* URLFETCH \"imap://a/Sent;UID=1;URLAUTH=user+a:internal:00\" {}\r\n<TAG> OK URLFETCH completed\r\n",
                    literal("Si vis pacem")
                ),
            ),
            expect(
                "URLFETCH \"imap://a/Sent;UID=2;URLAUTH=user+a:internal:00\"",
                "* URLFETCH \"imap://a/Sent;UID=2;URLAUTH=user+a:internal:00\" NIL\r\n<TAG> OK URLFETCH completed\r\n",
            ),
        ];
        after_login_with("URLAUTH", steps, |session| {
            assert_eq!(
                session
                    .fetch_url("imap://a/Sent;UID=1;URLAUTH=user+a:internal:00")
                    .unwrap(),
                Some(b"Si vis pacem".to_vec())
            );
            assert_eq!(
                session
                    .fetch_url("imap://a/Sent;UID=2;URLAUTH=user+a:internal:00")
                    .unwrap(),
                None
            );
        });
    }

    #[test]
    fn resetkey_revokes_the_urls_of_one_mailbox_or_of_all() {
        let steps = vec![
            expect("RESETKEY \"Sent\"", "<TAG> OK [URLMECH INTERNAL] mechs\r\n"),
            expect("RESETKEY", "<TAG> OK All keys removed\r\n"),
            expect("RESETKEY \"Gone\"", "<TAG> NO Cannot change the key\r\n"),
        ];
        after_login_with("URLAUTH", steps, |session| {
            session.reset_url_key(Some("Sent")).unwrap();
            session.reset_url_key(None).unwrap();
            assert_eq!(
                session.reset_url_key(Some("Gone")).unwrap_err().kind,
                RemoteErrorKind::Protocol
            );
        });
    }
}
