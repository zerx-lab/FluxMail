//! The extensions beyond IMAP4rev1: OAuth sign-in, compression, QRESYNC,
//! MOVE and its fallback, APPEND, ESEARCH, BINARY, Gmail, NOTIFY, QUOTA and
//! the mailbox writes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    BodyPart, Namespace, Namespaces, PartEncoding, QresyncSelect, QresyncState, sasl,
};
use fluxmail_proto::QuotaResource;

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
            [(101, 7), (102, 8)]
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
                [(101, 7), (103, 8)]
            );
        });
    }

    #[test]
    fn without_exact_expunge_targeted_operations_send_no_mutating_commands() {
        let server = selected_session(login_without_uidplus(""), Vec::new());
        let mut session = session_of(&server);
        session.select("INBOX").unwrap();
        session.expunge(&[]).unwrap();
        assert!(session.move_messages(&[], "Archive").unwrap().is_empty());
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
                [(101, 7)]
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
        let server = selected_session(script, Vec::new());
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
        let steps = vec![expect(
            "UID COPY 5 \"Archive\"",
            "<TAG> NO [TRYCREATE] No such mailbox\r\n",
        )];
        after_login(steps, |session| {
            let error = session.move_messages(&[5], "Archive").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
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
            assert_eq!(session.copy_messages(&[3], "Backup").unwrap(), [(3, 40)]);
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
            assert_eq!(session.store_flags(&[junk(5), junk(6)]).unwrap(), [6]);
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
            assert_eq!(session.store_flags(&[retag(5), retag(6)]).unwrap(), [6]);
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
            assert!(session.store_flags(&[update]).unwrap().is_empty());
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

    const SET: &str = "NOTIFY SET (selected (MessageNew (UID FLAGS) MessageExpunge FlagChange)) \
(mailboxes (\"Archive\") (MessageNew MessageExpunge FlagChange))";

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
            assert_eq!(changed, ["Archive"]);
        });
    }

    #[test]
    fn news_of_the_selected_mailbox_names_it() {
        let steps = notifying(Some("* 5 EXISTS\r\n"));
        after_login_with("NOTIFY", steps, |session| {
            notify(session);
            let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
            assert_eq!(changed, ["INBOX"]);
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
            let quotas = session.quota("INBOX").unwrap();
            assert_eq!(quotas.len(), 2);
            assert_eq!(quotas[0].resource, QuotaResource::Storage);
            assert_eq!((quotas[0].used, quotas[0].limit), (10 * 1024, 512 * 1024));
            assert_eq!(quotas[1].resource, QuotaResource::Messages);
            assert_eq!((quotas[1].used, quotas[1].limit), (3, 100));
        });
    }

    #[test]
    fn quota_is_refused_without_the_extension() {
        let seen = after_login(vec![], |session| {
            let error = session.quota("INBOX").unwrap_err();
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
