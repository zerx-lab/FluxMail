//! Sessions and the connector against a scripted server on loopback.

use std::time::Duration;

use fluxmail_engine::{
    FlagState, FlagUpdate, IdleOutcome, MailSession, MailboxStatus, RemoteError, RemoteErrorKind,
    RemoteMailbox, SelectedMailbox, SessionFeatures,
};
use fluxmail_proto::{MailboxRole, MessageFlags};

use crate::fake::{FakeServer, Step, Transport, expect, literal};
use crate::login::{self, Credentials};
use crate::session::ImapSession;

const GREETING: &str = "* OK IMAP4rev1 ready\r\n";
const USERNAME: &str = "alice@example.org";
const PASSWORD: &str = "p@ss wörd";
/// `\0alice@example.org\0p@ss wörd` in base64: what `AUTHENTICATE PLAIN` sends.
const PLAIN_RESPONSE: &str = "AGFsaWNlQGV4YW1wbGUub3JnAHBAc3Mgd8O2cmQ=";
const ENVELOPE_QUERY: &str = "(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE \
BODY.PEEK[HEADER.FIELDS (DATE FROM TO CC SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES \
CONTENT-TYPE LIST-ID LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST DISPOSITION-NOTIFICATION-TO AUTOCRYPT)])";
const SELECT_INBOX: &str = "SELECT \"INBOX\"";
const SELECT_INBOX_CONDSTORE: &str = "SELECT \"INBOX\" (CONDSTORE)";

fn capability(extensions: &str) -> Step {
    expect(
        "CAPABILITY",
        &format!("* CAPABILITY IMAP4rev1 {extensions}\r\n<TAG> OK Capability completed\r\n"),
    )
}

/// The commands of a login with `AUTHENTICATE PLAIN` to a server without
/// `ID` that offers `extensions` after login.
fn login_with(extensions: &str) -> Vec<Step> {
    vec![
        capability("AUTH=PLAIN UIDPLUS"),
        expect("AUTHENTICATE PLAIN", "+ \r\n"),
        expect(PLAIN_RESPONSE, "<TAG> OK Authenticated\r\n"),
        capability(format!("UIDPLUS {extensions}").trim_end()),
    ]
}

/// A login to a server with no extension worth using.
fn plain_login() -> Vec<Step> {
    login_with("")
}

fn session_of(server: &FakeServer) -> ImapSession {
    login::open(
        server.connect(),
        Credentials::new(USERNAME, PASSWORD).unwrap(),
    )
    .unwrap()
}

/// A session whose connection gives up on a silent server after `timeout`.
fn session_with_io_timeout(server: &FakeServer, timeout: Duration) -> ImapSession {
    login::open(
        server.connect_with_io_timeout(timeout),
        Credentials::new(USERNAME, PASSWORD).unwrap(),
    )
    .unwrap()
}

fn open_error(server: &FakeServer) -> RemoteError {
    login::open(
        server.connect(),
        Credentials::new(USERNAME, PASSWORD).unwrap(),
    )
    .err()
    .unwrap()
}

/// Serves `steps` after a login to a server that offers `extensions` and
/// runs `test` on the session; the session is dropped before the commands
/// the server saw are returned.
fn after_login_with(
    extensions: &str,
    steps: Vec<Step>,
    test: impl FnOnce(&mut ImapSession),
) -> Vec<String> {
    let mut script = login_with(extensions);
    script.extend(steps);
    let server = FakeServer::start(Transport::Plain, GREETING, script);
    let mut session = session_of(&server);
    test(&mut session);
    drop(session);
    server.finish()
}

/// [`after_login_with`] a server that offers nothing extra.
fn after_login(steps: Vec<Step>, test: impl FnOnce(&mut ImapSession)) -> Vec<String> {
    after_login_with("", steps, test)
}

fn select_reply(exists: u32) -> String {
    format!(
        "* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)\r\n\
* {exists} EXISTS\r\n\
* 0 RECENT\r\n\
* OK [UIDVALIDITY 3857529045] UIDs valid\r\n\
* OK [UIDNEXT 105] Predicted next UID\r\n\
<TAG> OK [READ-WRITE] Select completed\r\n"
    )
}

/// `SELECT INBOX` of a mailbox with `exists` messages.
fn select_inbox(exists: u32) -> Vec<Step> {
    vec![expect(SELECT_INBOX, &select_reply(exists))]
}

const HEADER_103: &str = "Date: Wed, 7 Feb 2024 21:52:25 +0100\r\n\
From: Ann <ann@example.org>\r\n\
To: alice@example.org\r\n\
Subject: Hello\r\n\
\r\n";
const HEADER_104: &str = "From: bob@example.org\r\nSubject: Re: Hello\r\n\r\n";

fn envelope(seq: u32, uid: u32, flags: &str, date: &str, size: u32, header: &str) -> String {
    format!(
        "* {seq} FETCH (UID {uid} FLAGS ({flags}) INTERNALDATE \"{date}\" RFC822.SIZE {size} \
BODY[HEADER.FIELDS (DATE FROM TO SUBJECT)] {})\r\n",
        literal(header)
    )
}

fn envelope_103() -> String {
    envelope(
        3,
        103,
        "\\Seen \\Flagged",
        " 7-Feb-2024 21:52:25 +0100",
        2048,
        HEADER_103,
    )
}

fn envelope_104() -> String {
    envelope(4, 104, "", "05-Mar-2024 08:30:00 -0500", 512, HEADER_104)
}

fn b64(text: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(text)
}

fn flags(seen: bool, flagged: bool) -> MessageFlags {
    MessageFlags {
        seen,
        flagged,
        ..MessageFlags::default()
    }
}

mod logging_in {
    use super::*;

    #[test]
    fn plain_sends_utf8_credentials_and_skips_id_when_not_offered() {
        let server = FakeServer::start(Transport::Plain, GREETING, plain_login());
        let session = session_of(&server);
        drop(session);
        assert_eq!(
            server.finish(),
            [
                "CAPABILITY",
                "AUTHENTICATE PLAIN",
                PLAIN_RESPONSE,
                "CAPABILITY"
            ]
        );
    }

    #[test]
    fn falls_back_to_login_with_quoted_credentials() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("UIDPLUS"),
                expect(
                    r#"LOGIN "alice" "s\"e\\cret""#,
                    "<TAG> OK [CAPABILITY IMAP4rev1] Logged in\r\n",
                ),
            ],
        );
        let credentials = Credentials::new("alice", "s\"e\\cret").unwrap();
        drop(login::open(server.connect(), credentials).unwrap());
        // The capabilities the login announced stand for a second `CAPABILITY`.
        assert_eq!(server.finish().len(), 2);
    }

    #[test]
    fn an_untagged_capability_with_the_login_answer_stands_for_asking_again() {
        // Gmail's login answer: the capabilities as an untagged answer.
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=PLAIN"),
                expect("AUTHENTICATE PLAIN", "+ \r\n"),
                expect(
                    PLAIN_RESPONSE,
                    "* CAPABILITY IMAP4rev1 UIDPLUS IDLE CONDSTORE\r\n\
<TAG> OK alice@example.org authenticated (Success)\r\n",
                ),
            ],
        );
        let session = session_of(&server);
        let features = session.features();
        assert!(features.uidplus && features.idle && features.condstore);
        drop(session);
        assert_eq!(
            server.finish(),
            ["CAPABILITY", "AUTHENTICATE PLAIN", PLAIN_RESPONSE]
        );
    }

    #[test]
    fn refuses_a_server_that_allows_neither_plain_nor_login() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![capability("LOGINDISABLED STARTTLS")],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert_eq!(server.finish(), ["CAPABILITY"]);
    }

    #[test]
    fn identifies_the_client_to_servers_that_support_id() {
        let id = format!(
            "ID (\"name\" \"FluxMail\" \"version\" \"{}\")",
            env!("CARGO_PKG_VERSION")
        );
        let mut steps = plain_login();
        steps.pop();
        steps.push(capability("UIDPLUS ID"));
        steps.push(expect(
            &id,
            "* ID (\"name\" \"Coremail\")\r\n<TAG> OK ID completed\r\n",
        ));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        drop(session_of(&server));
        let seen = server.finish();
        assert_eq!(seen.last().unwrap(), &id);
        assert!(id.starts_with("ID (\"name\" \"FluxMail\" \"version\" \"0."));
    }

    #[test]
    fn a_server_that_refuses_id_is_still_logged_in() {
        for refusal in ["BAD ID is not allowed here", "NO [UNAVAILABLE] Try later"] {
            let mut steps = plain_login();
            steps.pop();
            steps.push(capability("ID"));
            steps.push(expect(
                &format!(
                    "ID (\"name\" \"FluxMail\" \"version\" \"{}\")",
                    env!("CARGO_PKG_VERSION")
                ),
                &format!("<TAG> {refusal}\r\n"),
            ));
            steps.extend(select_inbox(0));
            let server = FakeServer::start(Transport::Plain, GREETING, steps);
            let mut session = session_of(&server);
            assert_eq!(session.select("INBOX").unwrap().exists, 0, "{refusal}");
            drop(session);
            server.finish();
        }
    }

    #[test]
    fn rejected_credentials_are_rejected_for_login() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("UIDPLUS"),
                // Characters beyond ASCII cannot go in a quoted string.
                expect(r#"LOGIN "alice@example.org" {10}"#, "+ ready\r\n"),
                expect(
                    "p@ss wörd",
                    "<TAG> NO [AUTHENTICATIONFAILED] Invalid credentials\r\n",
                ),
            ],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("Invalid credentials"), "{error}");
        server.finish();
    }

    #[test]
    fn rejected_credentials_are_rejected_for_plain() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=PLAIN"),
                expect("AUTHENTICATE PLAIN", "+ \r\n"),
                expect(
                    PLAIN_RESPONSE,
                    "<TAG> NO [AUTHENTICATIONFAILED] Authentication failed.\r\n",
                ),
            ],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("Authentication failed"), "{error}");
        server.finish();
    }

    #[test]
    fn a_server_that_cannot_log_anyone_in_is_unreachable_for_login() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("UIDPLUS"),
                expect(r#"LOGIN "alice@example.org" {10}"#, "+ ready\r\n"),
                expect(
                    "p@ss wörd",
                    "<TAG> NO [UNAVAILABLE] Temporary authentication failure\r\n",
                ),
            ],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(
            error.message.contains("cannot log anyone in right now"),
            "{error}"
        );
        assert!(
            error.message.contains("Temporary authentication failure"),
            "{error}"
        );
        server.finish();
    }

    #[test]
    fn a_server_that_cannot_log_anyone_in_is_unreachable_for_plain() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=PLAIN"),
                expect("AUTHENTICATE PLAIN", "+ \r\n"),
                expect(PLAIN_RESPONSE, "<TAG> NO [inuse] Account busy\r\n"),
            ],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(error.message.contains("Account busy"), "{error}");
        server.finish();
    }

    /// The exchange of RFC 7677 section 3 (user `user`, password `pencil`).
    const SCRAM_NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
    const SCRAM_CLIENT_FIRST: &str = "n,,n=user,r=rOprNGfwEbeRWgbNEkqO";
    const SCRAM_SERVER_FIRST: &str = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    const SCRAM_CLIENT_FINAL: &str = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=";
    const SCRAM_SERVER_FINAL: &str = "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";

    fn scram_credentials() -> Credentials<'static> {
        Credentials::new("user", "pencil")
            .unwrap()
            .with_nonce(SCRAM_NONCE)
    }

    /// A SCRAM-SHA-256 login up to the server's final message `last`.
    fn scram_steps(extensions: &str, last: &str) -> Vec<Step> {
        vec![
            capability(extensions),
            expect("AUTHENTICATE SCRAM-SHA-256", "+ \r\n"),
            expect(
                &b64(SCRAM_CLIENT_FIRST),
                &format!("+ {}\r\n", b64(SCRAM_SERVER_FIRST)),
            ),
            expect(&b64(SCRAM_CLIENT_FINAL), last),
        ]
    }

    #[test]
    fn scram_sha_256_is_preferred_and_the_servers_proof_is_checked() {
        let mut steps = scram_steps(
            "AUTH=PLAIN AUTH=SCRAM-SHA-256 UIDPLUS",
            &format!("+ {}\r\n", b64(SCRAM_SERVER_FINAL)),
        );
        steps.push(expect("", "<TAG> OK Authenticated\r\n"));
        steps.push(capability("UIDPLUS"));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        drop(login::open(server.connect(), scram_credentials()).unwrap());
        let seen = server.finish();
        assert_eq!(seen[1], "AUTHENTICATE SCRAM-SHA-256");
        // The password itself never went over the wire.
        assert!(seen.iter().all(|line| !line.contains("pencil")));
    }

    #[test]
    fn scram_sends_its_first_message_with_the_command_when_the_server_takes_it() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=SCRAM-SHA-256 SASL-IR"),
                expect(
                    &format!("AUTHENTICATE SCRAM-SHA-256 {}", b64(SCRAM_CLIENT_FIRST)),
                    &format!("+ {}\r\n", b64(SCRAM_SERVER_FIRST)),
                ),
                expect(
                    &b64(SCRAM_CLIENT_FINAL),
                    &format!("+ {}\r\n", b64(SCRAM_SERVER_FINAL)),
                ),
                expect("", "<TAG> OK Authenticated\r\n"),
                capability(""),
            ],
        );
        drop(login::open(server.connect(), scram_credentials()).unwrap());
        server.finish();
    }

    #[test]
    fn a_server_that_cannot_prove_the_password_is_refused() {
        // The proof of another password.
        let wrong = "v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            scram_steps("AUTH=SCRAM-SHA-256", &format!("+ {}\r\n", b64(wrong))),
        );
        let error = login::open(server.connect(), scram_credentials())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("prove"), "{error}");
    }

    #[test]
    fn a_server_that_logs_in_without_proving_the_password_is_refused() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            scram_steps("AUTH=SCRAM-SHA-256", "<TAG> OK Authenticated\r\n"),
        );
        let error = login::open(server.connect(), scram_credentials())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("prove"), "{error}");
    }

    #[test]
    fn cram_md5_answers_the_challenge_of_rfc_2195() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=PLAIN AUTH=CRAM-MD5"),
                expect(
                    "AUTHENTICATE CRAM-MD5",
                    &format!(
                        "+ {}\r\n",
                        b64("<1896.697170952@postoffice.reston.mci.net>")
                    ),
                ),
                expect(
                    &b64("tim b913a602c7eda7a495b4e6e7334d3890"),
                    "<TAG> OK Authenticated\r\n",
                ),
                capability(""),
            ],
        );
        // On a connection nothing protects, the challenge-response goes
        // before PLAIN, which would show the password.
        let credentials = Credentials::new("tim", "tanstaaftanstaaf").unwrap();
        drop(login::open(server.connect(), credentials).unwrap());
        server.finish();
    }

    #[test]
    fn authenticate_login_answers_each_prompt() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=LOGIN LOGINDISABLED"),
                expect("AUTHENTICATE LOGIN", &format!("+ {}\r\n", b64("Username:"))),
                expect(&b64(USERNAME), &format!("+ {}\r\n", b64("Password:"))),
                expect(&b64(PASSWORD), "<TAG> OK Authenticated\r\n"),
                capability(""),
            ],
        );
        drop(session_of(&server));
        server.finish();
    }

    #[test]
    fn a_certificate_logs_in_with_external() {
        for (extensions, steps) in [
            (
                "AUTH=EXTERNAL SASL-IR",
                vec![expect(
                    "AUTHENTICATE EXTERNAL =",
                    "<TAG> OK Authenticated\r\n",
                )],
            ),
            (
                "AUTH=EXTERNAL",
                vec![
                    expect("AUTHENTICATE EXTERNAL", "+ \r\n"),
                    expect("", "<TAG> OK Authenticated\r\n"),
                ],
            ),
        ] {
            let mut script = vec![capability(extensions)];
            script.extend(steps);
            script.push(capability(""));
            let server = FakeServer::start(Transport::Plain, GREETING, script);
            drop(login::open(server.connect(), Credentials::certificate()).unwrap());
            server.finish();
        }
    }

    #[test]
    fn a_certificate_needs_a_server_that_offers_external() {
        let server = FakeServer::start(Transport::Plain, GREETING, vec![capability("AUTH=PLAIN")]);
        let error = login::open(server.connect(), Credentials::certificate())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("EXTERNAL"), "{error}");
        assert_eq!(server.finish(), ["CAPABILITY"]);
    }

    #[test]
    fn a_greeting_that_turns_the_client_away_is_unreachable() {
        let server = FakeServer::start(
            Transport::Plain,
            "* BYE Too many connections from your address\r\n",
            vec![],
        );
        let error = open_error(&server);
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(error.message.contains("Too many connections"), "{error}");
        assert!(server.finish().is_empty());
    }
}

/// `lines` as a server sends them, each ended by CRLF.
fn crlf(lines: &[&str]) -> String {
    lines.iter().map(|line| format!("{line}\r\n")).collect()
}

/// The `STATUS` a session without LIST-STATUS asks of a listed mailbox
/// (`quoted` as the command quotes it) right after the listing, refused:
/// the mailbox keeps no status.
fn refused_status(quoted: &str) -> Step {
    expect(
        &format!("STATUS {quoted} (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)"),
        "<TAG> NO Status not available\r\n",
    )
}

fn status(
    uid_validity: u32,
    uid_next: Option<u32>,
    exists: u32,
    unseen: u32,
    highest_mod_seq: Option<u64>,
) -> MailboxStatus {
    MailboxStatus {
        uid_validity,
        uid_next,
        exists,
        unseen,
        highest_mod_seq,
        size: None,
    }
}

mod extensions {
    use super::*;

    fn offered(change: impl FnOnce(&mut SessionFeatures)) -> SessionFeatures {
        let mut features = SessionFeatures {
            uidplus: true,
            ..SessionFeatures::default()
        };
        change(&mut features);
        features
    }

    #[test]
    fn features_follow_the_capabilities_after_login() {
        let cases = [
            ("", offered(|_| {})),
            ("CONDSTORE", offered(|f| f.condstore = true)),
            ("IDLE", offered(|f| f.idle = true)),
            (
                "LIST-STATUS SPECIAL-USE ESEARCH",
                offered(|f| {
                    f.list_status = true;
                    f.special_use = true;
                    f.esearch = true;
                }),
            ),
            (
                "condstore idle",
                offered(|f| {
                    f.condstore = true;
                    f.idle = true;
                }),
            ),
            (
                "MOVE LITERAL+ BINARY NAMESPACE QUOTA NOTIFY X-GM-EXT-1 LIST-EXTENDED",
                offered(|f| {
                    f.uid_move = true;
                    f.literal_plus = true;
                    f.literal_minus = true;
                    f.binary = true;
                    f.namespace = true;
                    f.quota = true;
                    f.notify = true;
                    f.gmail = true;
                    f.list_extended = true;
                }),
            ),
            (
                "UNSELECT STATUS=SIZE LITERAL- MULTIAPPEND REPLACE PREVIEW APPENDLIMIT=35651584",
                offered(|f| {
                    f.unselect = true;
                    f.status_size = true;
                    f.literal_minus = true;
                    f.multiappend = true;
                    f.replace = true;
                    f.preview = true;
                    f.max_upload = Some(35_651_584);
                }),
            ),
            (
                "CATENATE URLAUTH",
                offered(|f| {
                    f.catenate = true;
                    f.urlauth = true;
                }),
            ),
        ];
        for (offered, expected) in cases {
            after_login_with(offered, vec![], |session| {
                assert_eq!(session.features(), expected, "{offered:?}");
            });
        }
    }

    #[test]
    fn what_a_server_offers_before_login_does_not_count() {
        let steps = vec![
            capability("AUTH=PLAIN UIDPLUS CONDSTORE IDLE"),
            expect("AUTHENTICATE PLAIN", "+ \r\n"),
            expect(PLAIN_RESPONSE, "<TAG> OK Authenticated\r\n"),
            capability("UIDPLUS"),
        ];
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let session = session_of(&server);
        assert_eq!(session.features(), offered(|_| {}));
        drop(session);
        server.finish();
    }
}

mod mailboxes {
    use super::*;

    const STATUS_ITEMS: &str = "(MESSAGES UIDNEXT UIDVALIDITY UNSEEN)";
    const STATUS_ITEMS_MOD_SEQ: &str = "(MESSAGES UIDNEXT UIDVALIDITY UNSEEN HIGHESTMODSEQ)";

    fn mailbox(
        remote: &str,
        path: &[&str],
        role: Option<MailboxRole>,
        selectable: bool,
    ) -> RemoteMailbox {
        RemoteMailbox {
            remote: remote.to_owned(),
            path: path.iter().map(|segment| (*segment).to_owned()).collect(),
            delimiter: Some('/'),
            role,
            selectable,
            subscribed: Some(false),
            shared: false,
            rights: None,
            status: None,
            color: None,
        }
    }

    fn with_status(mut mailbox: RemoteMailbox, status: MailboxStatus) -> RemoteMailbox {
        mailbox.status = Some(status);
        mailbox
    }

    fn subscribed(mut mailbox: RemoteMailbox) -> RemoteMailbox {
        mailbox.subscribed = Some(true);
        mailbox
    }

    fn flat(mut mailbox: RemoteMailbox) -> RemoteMailbox {
        mailbox.delimiter = None;
        mailbox
    }

    /// The `LSUB` a server without LIST-EXTENDED answers.
    fn lsub(names: &[&str]) -> Step {
        let mut reply = String::new();
        for name in names {
            reply.push_str(&format!("* LSUB () \"/\" \"{name}\"\r\n"));
        }
        reply.push_str("<TAG> OK Lsub completed\r\n");
        expect("LSUB \"\" \"*\"", &reply)
    }

    #[test]
    fn list_decodes_names_and_reads_roles_and_subscriptions() {
        let seen = after_login(
            vec![
                expect(
                    "LIST \"\" \"*\"",
                    "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
* LIST (\\HasNoChildren \\Sent) \"/\" \"&XfJT0ZAB-\"\r\n\
* LIST (\\Noselect \\HasChildren) \"/\" \"Work\"\r\n\
* LIST (\\HasNoChildren) \"/\" \"Work/&XfJT0ZAB-\"\r\n\
* LIST (\\HasNoChildren \\Trash) \"/\" \"Deleted Items\"\r\n\
* LIST (\\NonExistent) \"/\" \"Gone\"\r\n\
* LIST (\\All) \"/\" \"All Mail\"\r\n\
* LIST () NIL \"Flat/Name\"\r\n\
<TAG> OK List completed\r\n",
                ),
                lsub(&["INBOX", "&XfJT0ZAB-", "All Mail"]),
                // The selectable mailboxes, in listing order.
                refused_status("\"INBOX\""),
                refused_status("\"&XfJT0ZAB-\""),
                refused_status("\"Work/&XfJT0ZAB-\""),
                refused_status("\"Deleted Items\""),
                refused_status("\"All Mail\""),
                refused_status("\"Flat/Name\""),
            ],
            |session| {
                assert_eq!(
                    session.list().unwrap(),
                    [
                        subscribed(mailbox("INBOX", &["INBOX"], Some(MailboxRole::Inbox), true)),
                        subscribed(mailbox(
                            "&XfJT0ZAB-",
                            &["已发送"],
                            Some(MailboxRole::Sent),
                            true
                        )),
                        mailbox("Work", &["Work"], None, false),
                        mailbox("Work/&XfJT0ZAB-", &["Work", "已发送"], None, true),
                        mailbox(
                            "Deleted Items",
                            &["Deleted Items"],
                            Some(MailboxRole::Trash),
                            true
                        ),
                        mailbox("Gone", &["Gone"], None, false),
                        subscribed(mailbox(
                            "All Mail",
                            &["All Mail"],
                            Some(MailboxRole::All),
                            true
                        )),
                        flat(mailbox("Flat/Name", &["Flat/Name"], None, true)),
                    ]
                );
            },
        );
        // Both commands go out before the first answer is read.
        assert_eq!(&seen[4..6], ["LIST \"\" \"*\"", "LSUB \"\" \"*\""]);
    }

    #[test]
    fn list_extended_asks_for_the_subscriptions_in_the_same_command() {
        let reply = crlf(&[
            r#"* LIST (\HasNoChildren \Subscribed) "/" "INBOX""#,
            r#"* LIST (\HasNoChildren \Subscribed \Sent) "." "Sent""#,
            r#"* LIST (\HasChildren) "/" "Archive""#,
            r#"* LIST (\All \Subscribed) "/" "[Gmail]/All Mail""#,
            "<TAG> OK List completed",
        ]);
        let command = "LIST \"\" \"*\" RETURN (SUBSCRIBED SPECIAL-USE)";
        let seen = after_login_with(
            "LIST-EXTENDED SPECIAL-USE",
            vec![
                expect(command, &reply),
                refused_status("\"INBOX\""),
                refused_status("\"Sent\""),
                refused_status("\"Archive\""),
                refused_status("\"[Gmail]/All Mail\""),
            ],
            |session| {
                let mut sent = mailbox("Sent", &["Sent"], Some(MailboxRole::Sent), true);
                sent.delimiter = Some('.');
                assert_eq!(
                    session.list().unwrap(),
                    [
                        subscribed(mailbox("INBOX", &["INBOX"], Some(MailboxRole::Inbox), true)),
                        subscribed(sent),
                        mailbox("Archive", &["Archive"], None, true),
                        subscribed(mailbox(
                            "[Gmail]/All Mail",
                            &["[Gmail]", "All Mail"],
                            Some(MailboxRole::All),
                            true
                        )),
                    ]
                );
            },
        );
        // No LSUB: the subscriptions came with the list.
        assert_eq!(seen[4], command);
        assert!(!seen.iter().any(|sent| sent.starts_with("LSUB")));
    }

    /// The `STATUS` of `name` and its answer, which can name another
    /// mailbox than the command did.
    fn status_answered(name: &str, answer: &str) -> Step {
        expect(
            &format!("STATUS \"{name}\" {STATUS_ITEMS}"),
            &format!("{answer}<TAG> OK Status completed\r\n"),
        )
    }

    #[test]
    fn without_list_status_statuses_follow_the_list_matched_by_name() {
        let listing = crlf(&[
            r#"* LIST () "/" "INBOX""#,
            r#"* LIST () "/" "Drafts""#,
            r#"* LIST (\Noselect) "/" "Work""#,
            r#"* LIST () "/" "Junk""#,
            r#"* LIST () "/" "Quiet""#,
            r#"* LIST () "/" "Partial""#,
            r#"* LIST () "/" "Archive""#,
            "<TAG> OK List completed",
        ]);
        let inbox =
            "* STATUS \"INBOX\" (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2)\r\n";
        let drafts = "* STATUS \"Drafts\" (MESSAGES 1 UIDNEXT 9 UIDVALIDITY 17 UNSEEN 0)\r\n";
        let seen = after_login(
            vec![
                expect("SELECT \"Archive\"", &select_reply(3)),
                expect("LIST \"\" \"*\"", &listing),
                lsub(&[]),
                // The answers come under each other's completions.
                status_answered("INBOX", drafts),
                status_answered("Drafts", inbox),
                expect(
                    &format!("STATUS \"Junk\" {STATUS_ITEMS}"),
                    "<TAG> NO Mailbox is locked\r\n",
                ),
                status_answered("Quiet", ""),
                status_answered(
                    "Partial",
                    "* STATUS \"Partial\" (MESSAGES 1 UIDNEXT 2 UIDVALIDITY 7)\r\n",
                ),
            ],
            |session| {
                session.select("Archive").unwrap();
                let listed = session.list().unwrap();
                let statuses: Vec<(&str, Option<MailboxStatus>)> = listed
                    .iter()
                    .map(|mailbox| (mailbox.remote.as_str(), mailbox.status))
                    .collect();
                assert_eq!(
                    statuses,
                    [
                        ("INBOX", Some(status(3_857_529_045, Some(105), 4, 2, None))),
                        ("Drafts", Some(status(17, Some(9), 1, 0, None))),
                        ("Work", None),
                        // Refused, left out, or without UNSEEN: the engine
                        // asks again for these alone.
                        ("Junk", None),
                        ("Quiet", None),
                        ("Partial", None),
                        // Selected: `status` leaves it or polls it first.
                        ("Archive", None),
                    ]
                );
            },
        );
        assert_eq!(
            &seen[7..],
            [
                "STATUS \"INBOX\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
                "STATUS \"Drafts\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
                "STATUS \"Junk\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
                "STATUS \"Quiet\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
                "STATUS \"Partial\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
            ]
        );
    }

    #[test]
    fn statuses_go_out_in_batches_that_wait_for_their_answers() {
        let batch = crate::session::STATUS_BATCH;
        let names: Vec<String> = (0..=batch).map(|at| format!("Box {at:03}")).collect();
        let counters =
            |at: usize| format!("MESSAGES {at} UIDNEXT 1 UIDVALIDITY {} UNSEEN 0", at + 1);
        let mut listing: String = names
            .iter()
            .map(|name| format!("* LIST () \"/\" \"{name}\"\r\n"))
            .collect();
        listing.push_str("<TAG> OK List completed\r\n");
        let mut steps = vec![expect("LIST \"\" \"*\"", &listing), lsub(&[])];
        for (at, name) in names.iter().enumerate() {
            let answer = format!("* STATUS \"{name}\" ({})\r\n", counters(at));
            if at + 1 == batch {
                // The last of the first batch: nothing more may have come
                // before its answer.
                steps.push(expect(&format!("STATUS \"{name}\" {STATUS_ITEMS}"), ""));
                steps.push(Step::Drained);
                steps.push(Step::Send(format!("{answer}<TAG> OK Status completed\r\n")));
            } else {
                steps.push(status_answered(name, &answer));
            }
        }
        after_login(steps, |session| {
            let listed = session.list().unwrap();
            assert_eq!(listed.len(), batch + 1);
            for (at, mailbox) in listed.iter().enumerate() {
                let uid_validity = u32::try_from(at + 1).unwrap();
                let exists = u32::try_from(at).unwrap();
                assert_eq!(
                    mailbox.status,
                    Some(status(uid_validity, Some(1), exists, 0, None)),
                    "{}",
                    mailbox.remote
                );
            }
        });
    }

    #[test]
    fn list_status_brings_the_counters_with_the_names() {
        let reply = crlf(&[
            r#"* LIST (\HasNoChildren) "/" "INBOX""#,
            r#"* STATUS "INBOX" (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2 HIGHESTMODSEQ 715194045007)"#,
            r#"* LIST (\HasNoChildren \Sent) "/" "&XfJT0ZAB-""#,
            r#"* STATUS "&XfJT0ZAB-" (MESSAGES 0 UIDNEXT 1 UIDVALIDITY 17 UNSEEN 0 HIGHESTMODSEQ 1)"#,
            r#"* LIST (\HasNoChildren) "/" "Team \"A\"/Q3 plans""#,
            r#"* STATUS "Team \"A\"/Q3 plans" (UNSEEN 1 MESSAGES 9 UIDVALIDITY 5 UIDNEXT 10)"#,
            r#"* LIST (\Noselect \HasChildren) "/" "Work""#,
            r#"* LIST () NIL "Flat Name""#,
            r#"* STATUS "Flat Name" (MESSAGES 1 UIDNEXT 2 UIDVALIDITY 7)"#,
            "<TAG> OK List completed",
        ]);
        let command = format!("LIST \"\" \"*\" RETURN (SPECIAL-USE STATUS {STATUS_ITEMS_MOD_SEQ})");
        let seen = after_login_with(
            "LIST-STATUS SPECIAL-USE CONDSTORE",
            vec![expect(&command, &reply), lsub(&[])],
            |session| {
                assert_eq!(
                    session.list().unwrap(),
                    [
                        with_status(
                            mailbox("INBOX", &["INBOX"], Some(MailboxRole::Inbox), true),
                            status(3_857_529_045, Some(105), 4, 2, Some(715_194_045_007)),
                        ),
                        with_status(
                            mailbox("&XfJT0ZAB-", &["已发送"], Some(MailboxRole::Sent), true),
                            status(17, Some(1), 0, 0, Some(1)),
                        ),
                        // Quoted with escapes, counters in another order and
                        // no HIGHESTMODSEQ.
                        with_status(
                            mailbox(
                                "Team \"A\"/Q3 plans",
                                &["Team \"A\"", "Q3 plans"],
                                None,
                                true
                            ),
                            status(5, Some(10), 9, 1, None),
                        ),
                        mailbox("Work", &["Work"], None, false),
                        // A STATUS without UNSEEN is not a status the engine
                        // can use.
                        flat(mailbox("Flat Name", &["Flat Name"], None, true)),
                    ]
                );
            },
        );
        assert_eq!(&seen[4..], [command.as_str(), "LSUB \"\" \"*\""]);
    }

    #[test]
    fn list_status_without_condstore_or_special_use_asks_for_less() {
        let reply = crlf(&[
            r#"* LIST () "/" "INBOX""#,
            "* STATUS inbox (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2)",
            r#"* LIST () "/" "Quiet""#,
            "<TAG> OK List completed",
        ]);
        let command = format!("LIST \"\" \"*\" RETURN (STATUS {STATUS_ITEMS})");
        let seen = after_login_with(
            "LIST-STATUS",
            vec![expect(&command, &reply), lsub(&[])],
            |session| {
                assert_eq!(
                    session.list().unwrap(),
                    [
                        with_status(
                            mailbox("INBOX", &["INBOX"], Some(MailboxRole::Inbox), true),
                            status(3_857_529_045, Some(105), 4, 2, None),
                        ),
                        mailbox("Quiet", &["Quiet"], None, true),
                    ]
                );
            },
        );
        assert_eq!(seen[4], command);
    }

    #[test]
    fn a_hierarchy_delimiter_that_needs_escaping_still_splits_names() {
        after_login(
            vec![
                expect(
                    "LIST \"\" \"*\"",
                    &crlf(&[r#"* LIST () "\\" "Work\\2024""#, "<TAG> OK List completed"]),
                ),
                lsub(&[]),
                // Escaped in the `STATUS` as in any quoted name.
                refused_status(r#""Work\\2024""#),
            ],
            |session| {
                let mut work = mailbox("Work\\2024", &["Work", "2024"], None, true);
                work.delimiter = Some('\\');
                assert_eq!(session.list().unwrap(), [work]);
            },
        );
    }

    #[test]
    fn status_reads_the_counters_of_one_mailbox() {
        let seen = after_login(
            vec![
                expect(
                    &format!("STATUS \"INBOX\" {STATUS_ITEMS}"),
                    &crlf(&[
                        "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2)",
                        "<TAG> OK Status completed",
                    ]),
                ),
                expect(
                    &format!("STATUS \"Team \\\"A\\\"\" {STATUS_ITEMS}"),
                    &crlf(&[
                        r#"* STATUS "Team \"A\"" (MESSAGES 0 UIDNEXT 1 UIDVALIDITY 9 UNSEEN 0)"#,
                        "<TAG> OK Status completed",
                    ]),
                ),
            ],
            |session| {
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(3_857_529_045, Some(105), 4, 2, None)
                );
                assert_eq!(
                    session.status("Team \"A\"").unwrap(),
                    status(9, Some(1), 0, 0, None)
                );
            },
        );
        assert_eq!(seen.len(), 4 + 2);
    }

    #[test]
    fn status_asks_for_highestmodseq_when_the_server_has_condstore() {
        let seen = after_login_with(
            "CONDSTORE",
            vec![expect(
                &format!("STATUS \"INBOX\" {STATUS_ITEMS_MOD_SEQ}"),
                &crlf(&[
                    "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2 HIGHESTMODSEQ 715194045007)",
                    "<TAG> OK Status completed",
                ]),
            )],
            |session| {
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(3_857_529_045, Some(105), 4, 2, Some(715_194_045_007))
                );
            },
        );
        assert_eq!(seen.len(), 4 + 1);
    }

    #[test]
    fn a_mailbox_without_mod_sequences_has_none_in_its_status() {
        after_login_with(
            "CONDSTORE",
            vec![expect(
                &format!("STATUS \"INBOX\" {STATUS_ITEMS_MOD_SEQ}"),
                &crlf(&[
                    "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 7 UNSEEN 2 HIGHESTMODSEQ 0)",
                    "<TAG> OK Status completed",
                ]),
            )],
            |session| {
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(7, Some(105), 4, 2, None)
                );
            },
        );
    }

    #[test]
    fn status_on_selected_mailbox_unselects_when_supported() {
        let seen = after_login_with(
            "UNSELECT",
            vec![
                expect(
                    "SELECT \"INBOX\"",
                    &crlf(&[
                        "* 4 EXISTS",
                        "* OK [UIDVALIDITY 3857529045] ok",
                        "* OK [UIDNEXT 105] ok",
                        "<TAG> OK [READ-WRITE] Select completed",
                    ]),
                ),
                expect("UNSELECT", "<TAG> OK Unselect completed\r\n"),
                expect(
                    &format!("STATUS \"INBOX\" {STATUS_ITEMS}"),
                    &crlf(&[
                        "* STATUS INBOX (MESSAGES 5 UIDNEXT 106 UIDVALIDITY 3857529045 UNSEEN 3)",
                        "<TAG> OK Status completed",
                    ]),
                ),
            ],
            |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(3_857_529_045, Some(106), 5, 3, None)
                );
            },
        );
        assert_eq!(seen.len(), 4 + 3);
    }

    #[test]
    fn status_on_selected_mailbox_noops_and_uses_exists_when_status_lags() {
        let seen = after_login(
            vec![
                expect(
                    "SELECT \"INBOX\"",
                    &crlf(&[
                        "* 4 EXISTS",
                        "* OK [UIDVALIDITY 3857529045] ok",
                        "* OK [UIDNEXT 105] ok",
                        "<TAG> OK [READ-WRITE] Select completed",
                    ]),
                ),
                expect("NOOP", &crlf(&["* 5 EXISTS", "<TAG> OK Noop completed"])),
                expect(
                    &format!("STATUS \"INBOX\" {STATUS_ITEMS}"),
                    &crlf(&[
                        "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 2)",
                        "<TAG> OK Status completed",
                    ]),
                ),
            ],
            |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(3_857_529_045, None, 5, 2, None)
                );
            },
        );
        assert_eq!(seen.len(), 4 + 3);
    }

    #[test]
    fn status_on_selected_mailbox_keeps_newer_status_exists_when_noop_is_silent() {
        let seen = after_login(
            vec![
                expect(
                    "SELECT \"INBOX\"",
                    &crlf(&[
                        "* 4 EXISTS",
                        "* OK [UIDVALIDITY 3857529045] ok",
                        "* OK [UIDNEXT 105] ok",
                        "<TAG> OK [READ-WRITE] Select completed",
                    ]),
                ),
                expect("NOOP", &crlf(&["<TAG> OK Noop completed"])),
                expect(
                    &format!("STATUS \"INBOX\" {STATUS_ITEMS}"),
                    &crlf(&[
                        "* STATUS INBOX (MESSAGES 5 UIDNEXT 105 UIDVALIDITY 3857529045 UNSEEN 3)",
                        "<TAG> OK Status completed",
                    ]),
                ),
            ],
            |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session.status("INBOX").unwrap(),
                    status(3_857_529_045, Some(105), 5, 3, None)
                );
            },
        );
        assert_eq!(seen.len(), 4 + 3);
    }

    #[test]
    fn an_incomplete_or_refused_status_is_a_protocol_error_that_keeps_the_session() {
        after_login(
            vec![
                expect(
                    &format!("STATUS \"INBOX\" {STATUS_ITEMS}"),
                    &crlf(&[
                        "* STATUS INBOX (MESSAGES 4 UIDNEXT 105 UIDVALIDITY 3857529045)",
                        "<TAG> OK Status completed",
                    ]),
                ),
                expect(
                    &format!("STATUS \"Gone\" {STATUS_ITEMS}"),
                    "<TAG> NO Mailbox does not exist\r\n",
                ),
                expect(
                    &format!("STATUS \"Empty\" {STATUS_ITEMS}"),
                    "<TAG> OK Status completed\r\n",
                ),
            ],
            |session| {
                let error = session.status("INBOX").unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
                assert!(error.message.contains("UNSEEN"), "{error}");
                let error = session.status("Gone").unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
                assert!(error.message.contains("does not exist"), "{error}");
                let error = session.status("Empty").unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
            },
        );
    }

    #[test]
    fn select_reports_validity_size_and_next_uid_and_searches_nothing() {
        let seen = after_login(select_inbox(4), |session| {
            assert_eq!(
                session.select("INBOX").unwrap(),
                SelectedMailbox {
                    uid_validity: 3_857_529_045,
                    exists: 4,
                    uid_next: Some(105),
                    highest_mod_seq: None,
                }
            );
        });
        assert_eq!(&seen[4..], [SELECT_INBOX]);
    }

    #[test]
    fn select_with_condstore_reports_highestmodseq() {
        let reply = crlf(&[
            r"* FLAGS (\Answered \Flagged \Deleted \Seen \Draft)",
            "* 4 EXISTS",
            "* 0 RECENT",
            "* OK [UIDVALIDITY 3857529045] UIDs valid",
            "* OK [UIDNEXT 105] Predicted next UID",
            "* OK [HIGHESTMODSEQ 715194045007] Highest",
            "<TAG> OK [READ-WRITE] Select completed (CONDSTORE enabled)",
        ]);
        let seen = after_login_with(
            "CONDSTORE",
            vec![expect(SELECT_INBOX_CONDSTORE, &reply)],
            |session| {
                assert_eq!(
                    session.select("INBOX").unwrap(),
                    SelectedMailbox {
                        uid_validity: 3_857_529_045,
                        exists: 4,
                        uid_next: Some(105),
                        highest_mod_seq: Some(715_194_045_007),
                    }
                );
            },
        );
        assert_eq!(&seen[4..], [SELECT_INBOX_CONDSTORE]);
    }

    #[test]
    fn a_mailbox_without_modsequences_selects_without_highestmodseq() {
        let reply = select_reply(2).replace(
            "<TAG> OK",
            "* OK [NOMODSEQ] Sorry, this mailbox format doesn't support modsequences\r\n<TAG> OK",
        );
        after_login_with(
            "CONDSTORE",
            vec![
                expect(SELECT_INBOX_CONDSTORE, &reply),
                expect(
                    "UID SEARCH UID 101:102",
                    "* SEARCH 101\r\n<TAG> OK Search completed\r\n",
                ),
            ],
            |session| {
                let selected = session.select("INBOX").unwrap();
                assert_eq!((selected.exists, selected.highest_mod_seq), (2, None));
                // The session is still in step with the server.
                assert_eq!(session.search_uids(101..=102).unwrap(), [101]);
            },
        );
    }

    #[test]
    fn selecting_an_empty_mailbox_searches_nothing() {
        let seen = after_login(select_inbox(0), |session| {
            let selected = session.select("INBOX").unwrap();
            assert_eq!(selected.exists, 0);
            assert!(session.fetch_newest(50).unwrap().is_empty());
        });
        assert_eq!(&seen[4..], [SELECT_INBOX]);
    }

    #[test]
    fn select_without_uidvalidity_is_a_protocol_error() {
        after_login(
            vec![expect(
                SELECT_INBOX,
                "* 3 EXISTS\r\n* 0 RECENT\r\n<TAG> OK Select completed\r\n",
            )],
            |session| {
                let error = session.select("INBOX").unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
                assert!(error.message.contains("UIDVALIDITY"), "{error}");
                // Nothing is selected, so there is no "newest" to fetch.
                let error = session.fetch_newest(10).unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
            },
        );
    }

    #[test]
    fn a_refused_select_is_a_protocol_error_that_keeps_the_session() {
        let mut steps = vec![expect(
            "SELECT \"Locked\"",
            "<TAG> NO SELECT Unsafe Login. Please contact kefu@188.com for help\r\n",
        )];
        steps.extend(select_inbox(0));
        after_login(steps, |session| {
            let error = session.select("Locked").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert!(error.message.contains("Unsafe Login"), "{error}");
            assert_eq!(session.select("INBOX").unwrap().exists, 0);
        });
    }

    #[test]
    fn an_untagged_no_before_the_select_data_is_only_an_answer() {
        let reply = format!("* NO [ALERT] Something odd\r\n{}", select_reply(4));
        after_login(vec![expect(SELECT_INBOX, &reply)], |session| {
            assert_eq!(session.select("INBOX").unwrap().exists, 4);
        });
    }

    #[test]
    fn a_size_at_the_end_of_status_prose_announces_no_literal() {
        let mut steps = vec![expect(
            "SELECT \"Locked\"",
            "* OK still indexing {200}\r\n<TAG> NO No such mailbox {9}\r\n",
        )];
        steps.extend(select_inbox(4));
        after_login(steps, |session| {
            let error = session.select("Locked").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
            assert_eq!(session.select("INBOX").unwrap().exists, 4);
        });
    }

    #[test]
    fn answers_the_client_does_not_know_are_skipped() {
        let reply = format!("* ?? what is this\r\n* 7 FROBNICATE\r\n{}", select_reply(4));
        after_login(vec![expect(SELECT_INBOX, &reply)], |session| {
            assert_eq!(session.select("INBOX").unwrap().exists, 4);
        });
    }

    #[test]
    fn select_always_asks_the_server() {
        let mut steps = select_inbox(4);
        steps.extend(select_inbox(5));
        let seen = after_login(steps, |session| {
            assert_eq!(session.select("INBOX").unwrap().exists, 4);
            assert_eq!(session.select("INBOX").unwrap().exists, 5);
        });
        assert_eq!(&seen[4..], [SELECT_INBOX, SELECT_INBOX]);
    }

    #[test]
    fn enter_selects_only_when_the_mailbox_is_not_selected() {
        let mut steps = select_inbox(4);
        steps.push(expect("SELECT \"Archive\"", &select_reply(9)));
        steps.extend(select_inbox(4));
        let seen = after_login(steps, |session| {
            session.enter("INBOX").unwrap();
            session.enter("INBOX").unwrap();
            session.enter("Archive").unwrap();
            session.enter("Archive").unwrap();
            session.enter("INBOX").unwrap();
        });
        assert_eq!(
            &seen[4..],
            [SELECT_INBOX, "SELECT \"Archive\"", SELECT_INBOX]
        );
    }

    #[test]
    fn enter_after_select_does_not_select_again() {
        let seen = after_login(select_inbox(4), |session| {
            session.select("INBOX").unwrap();
            session.enter("INBOX").unwrap();
        });
        assert_eq!(&seen[4..], [SELECT_INBOX]);
    }

    #[test]
    fn a_failed_command_makes_enter_select_again() {
        let mut steps = select_inbox(4);
        steps.push(expect(
            "UID FETCH 101:104 (UID FLAGS)",
            "<TAG> NO Server busy\r\n",
        ));
        steps.extend(select_inbox(4));
        let seen = after_login(steps, |session| {
            session.enter("INBOX").unwrap();
            let error = session.fetch_flags(101..=104, None).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            session.enter("INBOX").unwrap();
        });
        assert_eq!(
            &seen[4..],
            [SELECT_INBOX, "UID FETCH 101:104 (UID FLAGS)", SELECT_INBOX]
        );
    }

    #[test]
    fn a_failed_select_makes_enter_select_again() {
        let mut steps = select_inbox(4);
        steps.push(expect("SELECT \"Locked\"", "<TAG> NO Unsafe Login\r\n"));
        steps.extend(select_inbox(4));
        let seen = after_login(steps, |session| {
            session.enter("INBOX").unwrap();
            session.select("Locked").unwrap_err();
            session.enter("INBOX").unwrap();
        });
        assert_eq!(
            &seen[4..],
            [SELECT_INBOX, "SELECT \"Locked\"", SELECT_INBOX]
        );
    }

    #[test]
    fn enter_returns_the_uid_validity_of_the_selected_mailbox() {
        let mut steps = select_inbox(4);
        steps.push(expect(
            "SELECT \"Archive\"",
            &select_reply(9).replace("3857529045", "42"),
        ));
        let seen = after_login(steps, |session| {
            assert_eq!(session.enter("INBOX").unwrap(), 3_857_529_045);
            // Answered without a round trip, from what the last SELECT said.
            assert_eq!(session.enter("INBOX").unwrap(), 3_857_529_045);
            assert_eq!(session.enter("Archive").unwrap(), 42);
            assert_eq!(session.enter("Archive").unwrap(), 42);
        });
        assert_eq!(&seen[4..], [SELECT_INBOX, "SELECT \"Archive\""]);
    }

    #[test]
    fn a_mailbox_name_that_would_end_the_command_is_refused_unsent() {
        let seen = after_login(vec![], |session| {
            for name in ["a\r\nA1 LOGOUT", "a\0b", "a\nb"] {
                assert_eq!(
                    session.select(name).unwrap_err().kind,
                    RemoteErrorKind::Protocol
                );
                assert_eq!(
                    session.status(name).unwrap_err().kind,
                    RemoteErrorKind::Protocol
                );
                assert_eq!(
                    session.enter(name).unwrap_err().kind,
                    RemoteErrorKind::Protocol
                );
            }
        });
        assert_eq!(seen.len(), 4);
    }
}

mod messages {
    use super::*;

    fn in_inbox(exists: u32, steps: Vec<Step>, test: impl FnOnce(&mut ImapSession)) -> Vec<String> {
        let mut script = select_inbox(exists);
        script.extend(steps);
        after_login(script, |session| {
            session.select("INBOX").unwrap();
            test(session);
        })
    }

    #[test]
    fn fetch_newest_asks_for_the_last_messages_and_sorts_them() {
        let seen = in_inbox(
            4,
            vec![
                expect(
                    &format!("FETCH 3:* {ENVELOPE_QUERY}"),
                    &format!(
                        "{}{}<TAG> OK Fetch completed\r\n",
                        envelope_104(),
                        envelope_103()
                    ),
                ),
                expect(
                    &format!("FETCH 1:* {ENVELOPE_QUERY}"),
                    "<TAG> OK Fetch completed\r\n",
                ),
            ],
            |session| {
                let messages = session.fetch_newest(2).unwrap();
                let uids: Vec<u32> = messages.iter().map(|message| message.uid).collect();
                assert_eq!(uids, [103, 104]);

                let first = &messages[0];
                assert_eq!(first.flags, flags(true, true));
                assert_eq!(first.internal_date, Some(1_707_339_145));
                assert_eq!(first.size, 2048);
                assert_eq!(first.header, HEADER_103.as_bytes());

                let second = &messages[1];
                assert_eq!(second.flags, MessageFlags::default());
                assert_eq!(second.internal_date, Some(1_709_645_400));
                assert_eq!(second.size, 512);
                assert_eq!(second.header, HEADER_104.as_bytes());

                // More than the mailbox holds starts at the first message.
                assert!(session.fetch_newest(100).unwrap().is_empty());
                // Nothing is asked for none.
                assert!(session.fetch_newest(0).unwrap().is_empty());
            },
        );
        assert_eq!(
            &seen[5..],
            [
                format!("FETCH 3:* {ENVELOPE_QUERY}"),
                format!("FETCH 1:* {ENVELOPE_QUERY}")
            ]
        );
    }

    #[test]
    fn fetch_newest_counts_from_the_size_the_server_announced_since_the_select() {
        let seen = in_inbox(
            4,
            vec![
                expect(
                    "UID FETCH 101:104 (UID FLAGS)",
                    "* 6 EXISTS\r\n<TAG> OK Fetch completed\r\n",
                ),
                expect(
                    &format!("FETCH 5:* {ENVELOPE_QUERY}"),
                    "<TAG> OK Fetch completed\r\n",
                ),
            ],
            |session| {
                session.fetch_flags(101..=104, None).unwrap();
                session.fetch_newest(2).unwrap();
            },
        );
        assert_eq!(seen.last().unwrap(), &format!("FETCH 5:* {ENVELOPE_QUERY}"));
    }

    #[test]
    fn fetch_from_drops_the_stale_last_message_and_volunteered_updates() {
        in_inbox(
            4,
            vec![
                // Nothing is new: the server still answers with the last message.
                expect(
                    &format!("UID FETCH 105:* {ENVELOPE_QUERY}"),
                    &format!("{}<TAG> OK Fetch completed\r\n", envelope_104()),
                ),
                expect(
                    &format!("UID FETCH 103:* {ENVELOPE_QUERY}"),
                    &format!(
                        "{}* 1 FETCH (FLAGS (\\Seen))\r\n{}{}<TAG> OK Fetch completed\r\n",
                        envelope(2, 102, "", "01-Mar-2024 00:00:00 +0000", 10, "\r\n"),
                        envelope_103(),
                        envelope_104(),
                    ),
                ),
            ],
            |session| {
                assert!(session.fetch_from(105).unwrap().is_empty());
                let messages = session.fetch_from(103).unwrap();
                let uids: Vec<u32> = messages.iter().map(|message| message.uid).collect();
                assert_eq!(uids, [103, 104]);
            },
        );
    }

    fn state(uid: u32, flags: MessageFlags, keywords: &[&str], mod_seq: Option<u64>) -> FlagState {
        FlagState {
            uid,
            flags,
            keywords: keywords
                .iter()
                .map(|keyword| (*keyword).to_owned())
                .collect(),
            mod_seq,
        }
    }

    #[test]
    fn fetch_flags_returns_the_messages_still_on_the_server() {
        let seen = in_inbox(
            4,
            vec![expect(
                "UID FETCH 101:104 (UID FLAGS)",
                "* 3 FETCH (UID 103 FLAGS (\\Seen \\Flagged))\r\n\
* 1 FETCH (UID 101 FLAGS ())\r\n\
* 9 FETCH (UID 200 FLAGS (\\Seen))\r\n\
* 2 FETCH (UID 102 FLAGS (\\Answered \\Draft $Forwarded \\Deleted $Junk))\r\n\
<TAG> OK Fetch completed\r\n",
            )],
            |session| {
                let answered_draft = MessageFlags {
                    answered: true,
                    draft: true,
                    forwarded: true,
                    ..MessageFlags::default()
                };
                assert_eq!(
                    session.fetch_flags(101..=104, None).unwrap(),
                    [
                        state(101, MessageFlags::default(), &[], None),
                        state(102, answered_draft, &["$Junk"], None),
                        state(103, flags(true, true), &[], None),
                    ]
                );
                // An empty range asks nothing.
                let (first, last) = (5, 4);
                assert!(session.fetch_flags(first..=last, None).unwrap().is_empty());
            },
        );
        assert_eq!(seen.last().unwrap(), "UID FETCH 101:104 (UID FLAGS)");
    }

    #[test]
    fn fetch_flags_changed_since_asks_for_what_changed_after_a_mod_sequence() {
        let seen = after_login_with(
            "CONDSTORE",
            vec![
                expect(SELECT_INBOX_CONDSTORE, &select_reply(4)),
                expect(
                    "UID FETCH 101:104 (UID FLAGS) (CHANGEDSINCE 715194045007)",
                    // Servers add MODSEQ to every FETCH answer of such a command.
                    &crlf(&[
                        r"* 3 FETCH (UID 103 MODSEQ (715194045010) FLAGS (\Seen \Flagged))",
                        "* 1 FETCH (UID 101 MODSEQ (715194045009) FLAGS ())",
                        "<TAG> OK Fetch completed",
                    ]),
                ),
                expect(
                    "UID FETCH 101:104 (UID FLAGS) (CHANGEDSINCE 715194045010)",
                    "<TAG> OK Fetch completed\r\n",
                ),
            ],
            |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session
                        .fetch_flags(101..=104, Some(715_194_045_007))
                        .unwrap(),
                    [
                        state(101, MessageFlags::default(), &[], Some(715_194_045_009)),
                        state(103, flags(true, true), &[], Some(715_194_045_010)),
                    ]
                );
                // Nothing changed since: an empty answer, not a failure.
                assert!(
                    session
                        .fetch_flags(101..=104, Some(715_194_045_010))
                        .unwrap()
                        .is_empty()
                );
            },
        );
        assert_eq!(seen.len(), 4 + 3);
    }

    #[test]
    fn search_uids_lists_what_the_server_still_holds_in_order() {
        let seen = in_inbox(
            4,
            vec![
                expect(
                    "UID SEARCH UID 101:110",
                    "* SEARCH 104 101 103\r\n<TAG> OK Search completed\r\n",
                ),
                expect(
                    "UID SEARCH UID 7:7",
                    "* SEARCH\r\n<TAG> OK Search completed\r\n",
                ),
                expect("UID SEARCH UID 200:300", "<TAG> OK Search completed\r\n"),
            ],
            |session| {
                assert_eq!(session.search_uids(101..=110).unwrap(), [101, 103, 104]);
                assert!(session.search_uids(7..=7).unwrap().is_empty());
                assert!(session.search_uids(200..=300).unwrap().is_empty());
                // An empty range asks nothing: `5:4` would mean `4:5`.
                let (first, last) = (5, 4);
                assert!(session.search_uids(first..=last).unwrap().is_empty());
            },
        );
        assert_eq!(seen.len(), 5 + 3);
    }

    #[test]
    fn search_message_id_looks_in_that_one_header_only() {
        in_inbox(
            4,
            vec![expect(
                "UID SEARCH HEADER Message-ID \"<a@x>\"",
                "* SEARCH 104 101\r\n<TAG> OK Search completed\r\n",
            )],
            |session| {
                assert_eq!(session.search_message_id("a@x").unwrap(), [101, 104]);
                // An id that cannot be quoted is not asked for.
                assert!(session.search_message_id("a\"b@x").unwrap().is_empty());
            },
        );
    }

    #[test]
    fn search_thread_asks_for_the_messages_that_are_or_name_one_of_the_ids() {
        in_inbox(
            4,
            vec![expect(
                "UID SEARCH OR OR OR OR OR HEADER Message-ID \"<a@x>\" HEADER References \"<a@x>\" HEADER In-Reply-To \"<a@x>\" HEADER Message-ID \"<b@x>\" HEADER References \"<b@x>\" HEADER In-Reply-To \"<b@x>\"",
                "* SEARCH 104 101 103\r\n<TAG> OK Search completed\r\n",
            )],
            |session| {
                let ids = ["a@x", "b@x"].map(str::to_owned);
                assert_eq!(session.search_thread(&ids).unwrap(), [101, 103, 104]);
                // Nothing to look for asks nothing; an id that cannot be
                // quoted is left out.
                assert!(session.search_thread(&[]).unwrap().is_empty());
                assert!(
                    session
                        .search_thread(&["a\"b@x".to_owned()])
                        .unwrap()
                        .is_empty()
                );
            },
        );
    }

    #[test]
    fn a_search_answer_that_names_billions_of_messages_is_refused() {
        in_inbox(
            1,
            vec![
                expect(
                    "UID SEARCH UID 1:*",
                    "* ESEARCH UID ALL 1:4294967295\r\n<TAG> OK Search completed\r\n",
                ),
                expect(
                    "UID SEARCH UID 7:7",
                    "* SEARCH 7\r\n<TAG> OK Search completed\r\n",
                ),
            ],
            |session| {
                let error = session.search_uids(1..=u32::MAX).unwrap_err();
                assert_eq!(error.kind, RemoteErrorKind::Protocol);
                assert_eq!(session.search_uids(7..=7).unwrap(), [7]);
            },
        );
    }

    #[test]
    fn a_search_without_an_end_leaves_out_the_newest_message_below_its_start() {
        in_inbox(
            1,
            vec![
                expect(
                    "UID SEARCH UID 200:*",
                    "* SEARCH 101\r\n<TAG> OK Search completed\r\n",
                ),
                expect(
                    "UID SEARCH UID 100:*",
                    "* SEARCH 101 103\r\n<TAG> OK Search completed\r\n",
                ),
            ],
            |session| {
                assert!(session.search_uids(200..=u32::MAX).unwrap().is_empty());
                assert_eq!(session.search_uids(100..=u32::MAX).unwrap(), [101, 103]);
            },
        );
    }

    #[test]
    fn a_long_conversation_is_searched_for_in_commands_a_server_must_take() {
        let ids: Vec<String> = (0..100).map(|n| format!("{n:0>58}@example.org")).collect();
        assert!(ids.iter().all(|id| id.len() == 70));
        let search = |ids: &[String]| {
            let keys: String = ids
                .iter()
                .flat_map(|id| {
                    ["Message-ID", "References", "In-Reply-To"]
                        .map(|field| format!(" HEADER {field} \"<{id}>\""))
                })
                .collect();
            format!("UID SEARCH{}{keys}", " OR".repeat(ids.len() * 3 - 1))
        };
        // 289 bytes for each id, of the 7000 a command may spend on them.
        let commands: Vec<String> = ids.chunks(24).map(search).collect();
        assert_eq!(commands.len(), 5);
        let steps = commands
            .iter()
            .zip(["9 4", "", "4 7", "", "1"])
            .map(|(command, hits)| {
                expect(
                    command,
                    &format!("* SEARCH {hits}\r\n<TAG> OK Search completed\r\n"),
                )
            })
            .collect();
        let seen = in_inbox(9, steps, |session| {
            assert_eq!(session.search_thread(&ids).unwrap(), [1, 4, 7, 9]);
        });
        assert!(seen.iter().all(|command| command.len() <= 7_900));
    }

    #[test]
    fn fetch_raw_returns_the_message_or_none_when_it_is_gone() {
        let raw = "From: ann@example.org\r\nSubject: Hello\r\n\r\nSee you at 5.\r\n";
        in_inbox(
            4,
            vec![
                expect(
                    "UID FETCH 101 BODY.PEEK[]",
                    &format!(
                        "* 1 FETCH (FLAGS (\\Seen))\r\n* 1 FETCH (UID 101 BODY[] {})\r\n<TAG> OK Fetch completed\r\n",
                        literal(raw)
                    ),
                ),
                expect("UID FETCH 999 BODY.PEEK[]", "<TAG> OK Fetch completed\r\n"),
            ],
            |session| {
                assert_eq!(session.fetch_raw(101).unwrap().unwrap(), raw.as_bytes());
                assert_eq!(session.fetch_raw(999).unwrap(), None);
            },
        );
    }

    fn update(uid: u32, seen: bool, flagged: bool) -> FlagUpdate {
        FlagUpdate::seen_and_flagged(uid, flags(seen, flagged))
    }

    #[test]
    fn store_flags_sends_one_command_per_group_with_runs_compressed() {
        let ok = "<TAG> OK Store completed\r\n";
        let seen = in_inbox(
            9,
            vec![
                // Clearing goes first, then adding: IMAP cannot do both in
                // one command.
                expect("UID STORE 1:3,7 -FLAGS.SILENT (\\Flagged)", ok),
                expect("UID STORE 1:3,7 +FLAGS.SILENT (\\Seen)", ok),
                expect("UID STORE 5 -FLAGS.SILENT (\\Seen \\Flagged)", ok),
            ],
            |session| {
                let left = session
                    .store_flags(&[
                        update(7, true, false),
                        update(1, true, false),
                        update(3, true, false),
                        update(5, false, false),
                        update(2, true, false),
                    ])
                    .unwrap();
                assert!(left.changed.is_empty() && left.failed.is_empty());
            },
        );
        assert_eq!(seen.len(), 5 + 3);
    }

    #[test]
    fn store_flags_leaves_what_an_update_does_not_name_and_skips_empty_updates() {
        let ok = "<TAG> OK Store completed\r\n";
        let seen = in_inbox(
            9,
            vec![
                expect("UID STORE 4 +FLAGS.SILENT (\\Seen \\Answered)", ok),
                expect("UID STORE 9 -FLAGS.SILENT (\\Draft)", ok),
            ],
            |session| {
                session
                    .store_flags(&[
                        FlagUpdate {
                            uid: 4,
                            seen: Some(true),
                            answered: Some(true),
                            ..FlagUpdate::default()
                        },
                        FlagUpdate {
                            uid: 8,
                            ..FlagUpdate::default()
                        },
                        FlagUpdate {
                            uid: 9,
                            draft: Some(false),
                            ..FlagUpdate::default()
                        },
                    ])
                    .unwrap();
                // Nothing to change sends nothing.
                session.store_flags(&[]).unwrap();
            },
        );
        assert_eq!(seen.len(), 5 + 2);
    }

    #[test]
    fn a_store_refused_or_put_off_does_not_keep_the_others_from_going_out() {
        let seen = in_inbox(
            9,
            vec![
                expect(
                    "UID STORE 1 +FLAGS.SILENT (\\Seen)",
                    "<TAG> NO [NOPERM] You cannot do that\r\n",
                ),
                expect(
                    "UID STORE 2 +FLAGS.SILENT (\\Seen \\Flagged)",
                    "<TAG> NO [INUSE] Try again later\r\n",
                ),
                expect(
                    "UID STORE 3 +FLAGS.SILENT (\\Flagged)",
                    "<TAG> OK Store completed\r\n",
                ),
            ],
            |session| {
                let left = session
                    .store_flags(&[
                        FlagUpdate {
                            uid: 1,
                            seen: Some(true),
                            ..FlagUpdate::default()
                        },
                        FlagUpdate {
                            uid: 2,
                            seen: Some(true),
                            flagged: Some(true),
                            ..FlagUpdate::default()
                        },
                        FlagUpdate {
                            uid: 3,
                            flagged: Some(true),
                            ..FlagUpdate::default()
                        },
                    ])
                    .unwrap();
                assert!(left.changed.is_empty());
                let mut failed: Vec<(Vec<u32>, bool)> = left
                    .failed
                    .into_iter()
                    .map(|(uids, error)| (uids, error.is_refusal()))
                    .collect();
                failed.sort_unstable();
                assert_eq!(failed, [(vec![1], true), (vec![2], false)]);
            },
        );
        assert_eq!(seen.len(), 5 + 3);
    }

    #[test]
    fn a_huge_batch_is_split_into_commands_within_the_line_limit() {
        // Every other uid, so no run shortens the set.
        let uids: Vec<u32> = (0..3000).map(|n| 2 * n + 1).collect();
        let updates: Vec<FlagUpdate> = uids
            .iter()
            .map(|uid| FlagUpdate {
                uid: *uid,
                seen: Some(true),
                ..FlagUpdate::default()
            })
            .collect();
        let mut script = select_inbox(9);
        let ok = "<TAG> OK Store completed\r\n";
        // The commands are not known up front, so the server takes them all.
        let sets = crate::command::uid_sets(&uids);
        assert!(sets.len() > 2);
        for set in &sets {
            script.push(expect(
                &format!("UID STORE {set} +FLAGS.SILENT (\\Seen)"),
                ok,
            ));
        }
        let seen = after_login(script, |session| {
            session.select("INBOX").unwrap();
            session.store_flags(&updates).unwrap();
        });
        let stores = &seen[5..];
        assert_eq!(stores.len(), sets.len());
        assert!(stores.iter().all(|line| line.len() < 8000));
    }
}

mod idling {
    use std::sync::mpsc;

    use super::*;

    /// A selected INBOX, then an IDLE the server answers with `+`, `news`
    /// and, once the client says `DONE`, its completion.
    fn idling_in_inbox(news: Vec<Step>) -> Vec<Step> {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        steps.extend(news);
        steps.push(expect("DONE", "<TAG> OK Idle terminated\r\n"));
        steps
    }

    fn after_select(steps: Vec<Step>, test: impl FnOnce(&mut ImapSession)) -> Vec<String> {
        after_login_with("IDLE", steps, |session| {
            session.select("INBOX").unwrap();
            test(session);
        })
    }

    fn search_inbox() -> Step {
        expect(
            "UID SEARCH UID 101:104",
            "* SEARCH 101 103\r\n<TAG> OK Search completed\r\n",
        )
    }

    #[test]
    fn a_change_ends_the_wait_and_the_session_carries_on() {
        for news in [
            "* 5 EXISTS",
            "* 2 EXPUNGE",
            "* 3 FETCH (FLAGS (\\Seen))",
            "* VANISHED 103:104",
        ] {
            let mut steps = idling_in_inbox(vec![Step::Send(format!("{news}\r\n"))]);
            steps.push(search_inbox());
            let seen = after_select(steps, |session| {
                let outcome = session.idle(Duration::from_secs(30)).unwrap();
                assert_eq!(outcome, IdleOutcome::Changed, "{news}");
                // The IDLE is over for good: ordinary commands work.
                assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
            });
            assert_eq!(
                &seen[4..],
                [SELECT_INBOX, "IDLE", "DONE", "UID SEARCH UID 101:104"],
                "{news}"
            );
        }
    }

    #[test]
    fn a_change_ahead_of_the_go_ahead_ends_the_wait_at_once() {
        for news in ["* 5 EXISTS", "* 2 EXPUNGE", "* 3 FETCH (FLAGS (\\Seen))"] {
            let mut steps = select_inbox(4);
            steps.push(expect("IDLE", &format!("{news}\r\n+ idling\r\n")));
            steps.push(expect("DONE", "<TAG> OK Idle terminated\r\n"));
            after_select(steps, |session| {
                let outcome = session.idle(Duration::from_secs(30)).unwrap();
                assert_eq!(outcome, IdleOutcome::Changed, "{news}");
            });
        }
    }

    #[test]
    fn a_known_count_repeated_ahead_of_the_go_ahead_does_not_end_the_wait() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "* 4 EXISTS\r\n+ idling\r\n"));
        // The next line the client sends after this one is its `DONE`.
        steps.push(Step::Send("* 3 FETCH (FLAGS (\\Seen))\r\n".to_owned()));
        steps.push(expect("DONE", "<TAG> OK Idle terminated\r\n"));
        after_select(steps, |session| {
            session.idle(Duration::from_secs(30)).unwrap();
        });
    }

    #[test]
    fn untagged_answers_to_done_do_not_disturb_the_next_command() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        steps.push(Step::Send("* 5 EXISTS\r\n".to_owned()));
        steps.push(expect("DONE", "* 6 EXISTS\r\n<TAG> OK Idle terminated\r\n"));
        steps.push(expect(
            &format!("UID FETCH 105:* {ENVELOPE_QUERY}"),
            &format!(
                "{}<TAG> OK Fetch completed\r\n",
                envelope(6, 105, "", "05-Mar-2024 08:30:00 -0500", 512, HEADER_104)
            ),
        ));
        after_select(steps, |session| {
            assert_eq!(
                session.idle(Duration::from_secs(30)).unwrap(),
                IdleOutcome::Changed
            );
            let messages = session.fetch_from(105).unwrap();
            assert_eq!(messages.len(), 1);
        });
    }

    #[test]
    fn after_a_change_fetch_newest_counts_from_the_size_the_server_announced() {
        let mut steps = idling_in_inbox(vec![Step::Send("* 5 EXISTS\r\n".to_owned())]);
        steps.push(expect(
            &format!("FETCH 4:* {ENVELOPE_QUERY}"),
            "<TAG> OK Fetch completed\r\n",
        ));
        after_select(steps, |session| {
            assert_eq!(
                session.idle(Duration::from_secs(30)).unwrap(),
                IdleOutcome::Changed
            );
            session.fetch_newest(2).unwrap();
        });
    }

    #[test]
    fn a_quiet_idle_times_out_and_the_session_carries_on() {
        let mut steps = idling_in_inbox(vec![]);
        steps.push(search_inbox());
        let seen = after_select(steps, |session| {
            let outcome = session.idle(Duration::from_millis(150)).unwrap();
            assert_eq!(outcome, IdleOutcome::TimedOut);
            assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
            // The wait went back to the same mailbox: no second SELECT.
            session.enter("INBOX").unwrap();
        });
        assert_eq!(
            &seen[4..],
            [SELECT_INBOX, "IDLE", "DONE", "UID SEARCH UID 101:104"]
        );
    }

    #[test]
    fn keepalive_lines_do_not_stretch_the_wait() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        steps.push(Step::Chatter {
            line: "* OK Still here\r\n".to_owned(),
            every: Duration::from_millis(30),
            limit: 200,
        });
        steps.push(expect("DONE", "<TAG> OK Idle terminated\r\n"));
        steps.push(search_inbox());
        after_select(steps, |session| {
            let outcome = session.idle(Duration::from_millis(250)).unwrap();
            assert_eq!(outcome, IdleOutcome::TimedOut);
            assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
        });
    }

    #[test]
    fn the_wait_is_not_cut_by_the_ordinary_read_timeout() {
        let mut steps = login_with("IDLE");
        steps.extend(select_inbox(4));
        steps.push(expect("IDLE", "+ idling\r\n"));
        steps.push(Step::Pause(Duration::from_millis(700)));
        steps.push(Step::Send("* 5 EXISTS\r\n".to_owned()));
        steps.push(expect("DONE", "<TAG> OK Idle terminated\r\n"));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_with_io_timeout(&server, Duration::from_millis(250));
        session.select("INBOX").unwrap();
        // Three times the read timeout of silence is not a failure.
        assert_eq!(
            session.idle(Duration::from_secs(30)).unwrap(),
            IdleOutcome::Changed
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn the_ordinary_read_timeout_applies_again_after_the_wait() {
        let mut steps = login_with("IDLE");
        steps.extend(idling_in_inbox(vec![]));
        // Never answered: the client has to give up by itself.
        steps.push(expect("UID SEARCH UID 101:104", ""));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_with_io_timeout(&server, Duration::from_millis(250));
        session.select("INBOX").unwrap();
        assert_eq!(
            session.idle(Duration::from_millis(100)).unwrap(),
            IdleOutcome::TimedOut
        );
        let error = session.search_uids(101..=104).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(error.message.contains("timed out"), "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_without_idle_is_never_asked() {
        let seen = after_login(select_inbox(4), |session| {
            session.select("INBOX").unwrap();
            let error = session.idle(Duration::from_secs(1)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert!(error.message.contains("IDLE"), "{error}");
        });
        assert_eq!(&seen[4..], [SELECT_INBOX]);
    }

    #[test]
    fn idle_needs_a_selected_mailbox() {
        let seen = after_login_with("IDLE", vec![], |session| {
            let error = session.idle(Duration::from_secs(1)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            assert!(error.message.contains("mailbox"), "{error}");
        });
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn a_server_that_hangs_up_while_idling_is_unreachable() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        steps.push(Step::Hangup);
        after_select(steps, |session| {
            let error = session.idle(Duration::from_secs(30)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        });
    }

    #[test]
    fn a_bye_while_idling_ends_the_session() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        // The server is leaving: nobody answers a `DONE`.
        steps.push(Step::Send("* BYE Server shutting down\r\n".to_owned()));
        after_select(steps, |session| {
            let error = session.idle(Duration::from_secs(30)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        });
    }

    #[test]
    fn an_idle_answered_without_a_continuation_is_refused_and_the_session_carries_on() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "* 5 EXISTS\r\n<TAG> OK Idle completed\r\n"));
        // No `DONE` follows: the server is not idling.
        steps.push(search_inbox());
        after_select(steps, |session| {
            let error = session.idle(Duration::from_secs(30)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
            assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
        });
    }

    #[test]
    fn a_refused_idle_is_a_protocol_error_and_the_session_carries_on() {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "<TAG> NO IDLE is not allowed here\r\n"));
        steps.push(search_inbox());
        after_select(steps, |session| {
            let error = session.idle(Duration::from_secs(30)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
            assert!(error.message.contains("IDLE is not allowed"), "{error}");
            assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
        });
    }

    #[test]
    fn interrupting_from_another_thread_wakes_the_wait() {
        let (ready, idling) = mpsc::channel();
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        // The client is blocked in its read by the time this arrives.
        steps.push(Step::Pause(Duration::from_millis(150)));
        steps.push(Step::Notify(ready));
        after_select(steps, |session| {
            let interrupter = session.interrupter().unwrap();
            let waker = std::thread::spawn(move || {
                idling.recv().unwrap();
                interrupter.interrupt();
            });
            let error = session.idle(Duration::from_secs(60)).unwrap_err();
            waker.join().unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable);
            assert!(error.message.contains("interrupted"), "{error}");

            // Every later call fails at once, without a word to the server.
            for error in [
                session.list().unwrap_err(),
                session.status("INBOX").unwrap_err(),
                session.select("INBOX").unwrap_err(),
                session.enter("INBOX").unwrap_err(),
                session.fetch_newest(5).unwrap_err(),
                session.fetch_from(1).unwrap_err(),
                session.fetch_flags(1..=5, None).unwrap_err(),
                session.search_uids(1..=5).unwrap_err(),
                session.fetch_raw(1).unwrap_err(),
                session
                    .store_flags(&[FlagUpdate::seen_and_flagged(1, flags(true, false))])
                    .unwrap_err(),
                session.idle(Duration::from_secs(60)).unwrap_err(),
            ] {
                assert_eq!(error.kind, RemoteErrorKind::Unreachable);
                assert!(error.message.contains("interrupted"), "{error}");
            }
            session.logout();
        });
    }

    #[test]
    fn interrupting_a_session_that_is_not_waiting_fails_its_next_call() {
        after_login(vec![], |session| {
            let interrupter = session.interrupter().unwrap();
            interrupter.interrupt();
            // A second interrupt is harmless.
            interrupter.interrupt();
            let error = session.list().unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable);
            assert!(error.message.contains("interrupted"), "{error}");
        });
    }
}

mod connection {
    use super::*;

    #[test]
    fn a_dropped_connection_is_unreachable_and_logout_is_quiet() {
        let mut steps = plain_login();
        steps.push(Step::Hangup);
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_of(&server);
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        session.logout();
        server.finish();
    }

    #[test]
    fn logout_says_goodbye() {
        let seen = after_login(
            vec![expect(
                "LOGOUT",
                "* BYE Logging out\r\n<TAG> OK Logout completed\r\n",
            )],
            |session| session.logout(),
        );
        assert_eq!(seen.last().unwrap(), "LOGOUT");
    }

    #[test]
    fn an_answer_not_read_to_its_end_loses_the_connection() {
        let endless = format!("* {}", "7".repeat(16 * 1024 * 1024 - 1));
        for answer in [
            "* 1 FETCH (UID 1 BODY[] {999999999}\r\n",
            "<TAG> MAYBE later\r\n",
            &endless,
        ] {
            let mut steps = plain_login();
            steps.push(expect(
                "STATUS \"INBOX\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
                answer,
            ));
            let server = FakeServer::start(Transport::Plain, GREETING, steps);
            let mut session = session_of(&server);
            let error = session.status("INBOX").unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
            // A LOGOUT would be a command after the script, which fails
            // `finish`.
            session.logout();
            drop(session);
            assert!(server.finish().last().unwrap().starts_with("STATUS"));
        }
    }

    #[test]
    fn logout_is_skipped_once_the_link_failed() {
        let mut steps = plain_login();
        // Never answered: the client gives up by itself.
        steps.push(expect(
            "STATUS \"INBOX\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)",
            "",
        ));
        let server = FakeServer::start(Transport::Plain, GREETING, steps);
        let mut session = session_with_io_timeout(&server, Duration::from_millis(150));
        let error = session.status("INBOX").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(error.message.contains("timed out"), "{error}");
        // A LOGOUT would be a command after the script, which fails `finish`.
        session.logout();
        drop(session);
        assert!(server.finish().last().unwrap().starts_with("STATUS"));
    }
}

mod connecting {
    use std::net::TcpListener;
    use std::sync::mpsc;

    use fluxmail_engine::{ClientCertificate, Connector, Credential, Login};
    use fluxmail_net::{Network, NetworkConfig, Pin};
    use fluxmail_proto::{Endpoint, Security};

    use super::*;
    use crate::ImapConnector;
    use crate::fake::{
        client_identity, self_signed, self_signed_server, self_signed_server_asking_for,
    };

    fn endpoint(host: &str, port: u16, security: Security) -> Endpoint {
        Endpoint {
            host: host.to_owned(),
            port,
            security,
        }
    }

    fn login<'a>(username: &'a str, password: &'a str) -> Login<'a> {
        Login {
            username,
            credential: Credential::Password(password),
        }
    }

    fn connect_error(connector: &ImapConnector, endpoint: &Endpoint) -> RemoteError {
        connector
            .connect(endpoint, &login(USERNAME, PASSWORD))
            .err()
            .unwrap()
    }

    fn logout() -> Step {
        expect(
            "LOGOUT",
            "* BYE Logging out\r\n<TAG> OK Logout completed\r\n",
        )
    }

    #[test]
    fn tls_from_the_first_byte_then_login_and_commands() {
        let (network, config) = self_signed("localhost");
        let mut steps = plain_login();
        steps.push(expect(
            "LIST \"\" \"*\"",
            "* LIST () \"/\" \"INBOX\"\r\n<TAG> OK List completed\r\n",
        ));
        steps.push(expect("LSUB \"\" \"*\"", "<TAG> OK Lsub completed\r\n"));
        steps.push(refused_status("\"INBOX\""));
        steps.push(logout());
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, steps);

        let connector = ImapConnector::new(network);
        let mut session = connector
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &login(USERNAME, PASSWORD),
            )
            .unwrap();
        assert_eq!(session.list().unwrap().len(), 1);
        session.logout();
        drop(session);
        assert_eq!(server.finish().last().unwrap(), "LOGOUT");
    }

    #[test]
    fn starttls_encrypts_before_the_login_is_sent() {
        let (network, config) = self_signed("localhost");
        let mut steps = vec![
            expect("STARTTLS", "<TAG> OK Begin TLS negotiation now\r\n"),
            Step::Upgrade,
        ];
        steps.extend(plain_login());
        steps.push(logout());
        let server = FakeServer::start(Transport::StartTls(config), GREETING, steps);

        let connector = ImapConnector::new(network);
        let mut session = connector
            .connect(
                &endpoint("localhost", server.port(), Security::StartTls),
                &login(USERNAME, PASSWORD),
            )
            .unwrap();
        session.logout();
        drop(session);
        // Everything after the first command arrived inside TLS: the fake
        // server could only read it after upgrading.
        let seen = server.finish();
        assert_eq!(seen.first().unwrap(), "STARTTLS");
        assert_eq!(seen[1], "CAPABILITY");
        assert_eq!(seen[2], "AUTHENTICATE PLAIN");
    }

    #[test]
    fn interrupting_reaches_the_socket_under_tls_too() {
        for starttls in [false, true] {
            let (network, config) = self_signed("localhost");
            let mut steps = Vec::new();
            if starttls {
                steps.push(expect("STARTTLS", "<TAG> OK Begin TLS negotiation now\r\n"));
                steps.push(Step::Upgrade);
            }
            steps.extend(login_with("IDLE"));
            steps.extend(select_inbox(4));
            steps.push(expect("IDLE", "+ idling\r\n"));
            // The client is blocked in its read by the time this arrives.
            steps.push(Step::Pause(Duration::from_millis(150)));
            let (ready, idling) = mpsc::channel();
            steps.push(Step::Notify(ready));
            let (transport, security) = if starttls {
                (Transport::StartTls(config), Security::StartTls)
            } else {
                (Transport::ImplicitTls(config), Security::Tls)
            };
            let server = FakeServer::start(transport, GREETING, steps);

            let connector = ImapConnector::new(network);
            let mut session = connector
                .connect(
                    &endpoint("localhost", server.port(), security),
                    &login(USERNAME, PASSWORD),
                )
                .unwrap();
            session.select("INBOX").unwrap();
            let interrupter = session.interrupter().unwrap();
            let waker = std::thread::spawn(move || {
                idling.recv().unwrap();
                interrupter.interrupt();
            });
            let error = session.idle(Duration::from_secs(60)).unwrap_err();
            waker.join().unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{starttls}");
            assert!(error.message.contains("interrupted"), "{error}");
            drop(session);
            server.finish();
        }
    }

    #[test]
    fn starttls_is_required_not_negotiable() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![expect(
                "STARTTLS",
                "<TAG> BAD STARTTLS is not available\r\n",
            )],
        );
        let error = connect_error(
            &ImapConnector::new(Network::new()),
            &endpoint("127.0.0.1", server.port(), Security::StartTls),
        );
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("STARTTLS"), "{error}");
        // No credentials left the client.
        assert_eq!(server.finish(), ["STARTTLS"]);
    }

    #[test]
    fn bytes_sent_ahead_of_the_tls_handshake_are_refused() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![expect(
                "STARTTLS",
                "<TAG> OK Begin TLS negotiation now\r\n* OK injected\r\n",
            )],
        );
        let error = connect_error(
            &ImapConnector::new(Network::new()),
            &endpoint("127.0.0.1", server.port(), Security::StartTls),
        );
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("ahead of the TLS handshake"),
            "{error}"
        );
        assert_eq!(server.finish(), ["STARTTLS"]);
    }

    /// A network that trusts exactly this certificate, for `host:port`.
    fn pinned(host: &str, port: u16, der: &[u8]) -> Network {
        let network = Network::new();
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: host.to_owned(),
                port,
                sha256: fluxmail_net::sha256(der),
            }],
            ..NetworkConfig::default()
        });
        network
    }

    #[test]
    fn a_certificate_nobody_vouches_for_is_refused_with_its_fingerprint() {
        let (der, config) = self_signed_server("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        let error = connect_error(
            &ImapConnector::new(Network::new()),
            &endpoint("localhost", server.port(), Security::Tls),
        );
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
        let fingerprint = fluxmail_net::hex(&fluxmail_net::sha256(&der));
        assert!(error.message.contains(&fingerprint), "{error}");
    }

    #[test]
    fn a_pinned_certificate_is_accepted_whatever_name_it_carries() {
        let (der, config) = self_signed_server("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, plain_login());
        // The certificate is for `localhost`; the connection goes to the
        // address, which the pin vouches for all the same.
        let connector = ImapConnector::new(pinned("127.0.0.1", server.port(), &der));
        let session = connector
            .connect(
                &endpoint("127.0.0.1", server.port(), Security::Tls),
                &login(USERNAME, PASSWORD),
            )
            .unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_pin_is_for_one_port_and_one_certificate() {
        let (der, config) = self_signed_server("localhost");
        let (_other, other_config) = self_signed_server("localhost");
        let pinned_server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        let other_server =
            FakeServer::start(Transport::ImplicitTls(other_config), GREETING, vec![]);
        // Pinned for one server's port, not the other's.
        let network = pinned("localhost", pinned_server.port(), &der);
        let error = connect_error(
            &ImapConnector::new(network),
            &endpoint("localhost", other_server.port(), Security::Tls),
        );
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
    }

    #[test]
    fn a_certificate_for_another_name_is_refused() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        let error = connect_error(
            &ImapConnector::new(network),
            &endpoint("127.0.0.1", server.port(), Security::Tls),
        );
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
        assert!(error.message.contains("SHA-256"), "{error}");
    }

    #[test]
    fn plain_text_logs_in_with_what_the_server_offers_and_never_with_a_token() {
        let server = FakeServer::start(
            Transport::Plain,
            GREETING,
            vec![
                capability("AUTH=PLAIN AUTH=CRAM-MD5"),
                expect(
                    "AUTHENTICATE CRAM-MD5",
                    &format!(
                        "+ {}\r\n",
                        b64("<1896.697170952@postoffice.reston.mci.net>")
                    ),
                ),
                expect(
                    &b64("tim b913a602c7eda7a495b4e6e7334d3890"),
                    "<TAG> OK Authenticated\r\n",
                ),
                capability(""),
                logout(),
            ],
        );
        let connector = ImapConnector::new(Network::new());
        let mut session = connector
            .connect(
                &endpoint("127.0.0.1", server.port(), Security::Plain),
                &login("tim", "tanstaaftanstaaf"),
            )
            .unwrap();
        session.logout();
        drop(session);
        server.finish();

        for credential in [
            Credential::Bearer("ya29.token"),
            Credential::ClientCertificate(ClientCertificate {
                certificates: b"",
                private_key: "",
            }),
        ] {
            // Refused before a connection is made: port 1 has no listener.
            let error = ImapConnector::new(Network::new())
                .connect(
                    &endpoint("127.0.0.1", 1, Security::Plain),
                    &Login {
                        username: USERNAME,
                        credential,
                    },
                )
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        }
    }

    #[test]
    fn under_tls_plain_goes_before_the_weakest_mechanism() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            GREETING,
            vec![
                capability("AUTH=CRAM-MD5 AUTH=PLAIN"),
                expect("AUTHENTICATE PLAIN", "+ \r\n"),
                expect(PLAIN_RESPONSE, "<TAG> OK Authenticated\r\n"),
                capability(""),
            ],
        );
        let connector = ImapConnector::new(network);
        drop(
            connector
                .connect(
                    &endpoint("localhost", server.port(), Security::Tls),
                    &login(USERNAME, PASSWORD),
                )
                .unwrap(),
        );
        server.finish();
    }

    #[test]
    fn a_client_certificate_is_presented_and_named_by_external() {
        let (client_der, client_key) = client_identity();
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            GREETING,
            vec![
                capability("AUTH=EXTERNAL SASL-IR"),
                expect("AUTHENTICATE EXTERNAL =", "<TAG> OK Authenticated\r\n"),
                capability(""),
            ],
        );
        let connector = ImapConnector::new(pinned("localhost", server.port(), &der));
        let session = connector
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &Login {
                    username: "",
                    credential: Credential::ClientCertificate(ClientCertificate {
                        certificates: &client_der,
                        private_key: &client_key,
                    }),
                },
            )
            .unwrap();
        drop(session);
        server.finish();

        // Without one the server ends the handshake.
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        let connector = ImapConnector::new(pinned("localhost", server.port(), &der));
        let error = connect_error(
            &connector,
            &endpoint("localhost", server.port(), Security::Tls),
        );
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn a_closed_port_is_unreachable() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        for security in [Security::Tls, Security::StartTls] {
            let error = connect_error(
                &ImapConnector::new(Network::new()),
                &endpoint("127.0.0.1", port, security),
            );
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        }
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        // Connections complete in the kernel's backlog; nobody accepts them.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connector = ImapConnector::new(Network::new())
            .with_timeouts(Duration::from_secs(5), Duration::from_millis(300));
        for security in [Security::Tls, Security::StartTls] {
            let error = connect_error(&connector, &endpoint("127.0.0.1", port, security));
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
            assert!(error.message.contains("timed out"), "{error}");
        }
    }

    #[test]
    fn credentials_that_cannot_be_sent_are_rejected_before_connecting() {
        let error = ImapConnector::new(Network::new())
            .connect(
                &endpoint("127.0.0.1", 1, Security::Tls),
                &login("alice", "pw\r\nA1 LOGOUT"),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }
}

mod features;
mod quirks;
mod uidonly;

mod ntlm {
    use std::net::TcpStream;

    use fluxmail_net::Transport as ClientTransport;

    use super::*;
    use crate::fake::self_signed;

    /// The exchange of MS-NLMP 4.2.4 (user `Domain\User`, password
    /// `Password`, server challenge `0123456789abcdef`, client challenge
    /// `aaaaaaaa`, no server timestamp), as base64.
    const NEGOTIATE: &str = "TlRMTVNTUAABAAAABYKIoAAAAAAgAAAAAAAAACAAAAA=";
    const CHALLENGE: &str = "TlRMTVNTUAACAAAAAAAAADAAAAAFgoigASNFZ4mrze8AAAAAAAAAACQAJAAwAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAA";
    const AUTHENTICATE: &str = "TlRMTVNTUAADAAAAGAAYAEAAAABUAFQAWAAAAAwADACsAAAACAAIALgAAAAAAAAAwAAAAAAAAADAAAAABYKIoDFGF8cj32VDW/a6OVMcCLlhYWFhYWFhYZEMb0ViojTnwL+31v6o0d0BAQAAAAAAAAAAAAAAAAAAYWFhYWFhYWEAAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAAAAAAAEQAbwBtAGEAaQBuAFUAcwBlAHIA";

    fn open(steps: Vec<Step>) -> (FakeServer, Result<ImapSession, RemoteError>) {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, steps);
        let tcp = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let tls = network.tls("localhost", server.port(), None).unwrap();
        let transport = ClientTransport::tls(&tls, "localhost", tcp).unwrap();
        let credentials = Credentials::new("Domain\\User", "Password")
            .unwrap()
            .with_nonce("aaaaaaaa");
        (server, login::open(transport, credentials))
    }

    #[test]
    fn ntlm_logs_in_in_three_steps_under_tls() {
        let (server, result) = open(vec![
            capability("AUTH=PLAIN AUTH=NTLM"),
            expect("AUTHENTICATE NTLM", "+ \r\n"),
            expect(NEGOTIATE, &format!("+ {CHALLENGE}\r\n")),
            expect(AUTHENTICATE, "<TAG> OK Authenticated\r\n"),
            capability(""),
        ]);
        drop(result.unwrap());
        // The password itself never went over the wire.
        assert!(
            server
                .finish()
                .iter()
                .all(|line| !line.contains("Password"))
        );
    }

    #[test]
    fn a_refused_ntlm_login_is_rejected() {
        let (server, result) = open(vec![
            capability("AUTH=NTLM"),
            expect("AUTHENTICATE NTLM", "+ \r\n"),
            expect(NEGOTIATE, &format!("+ {CHALLENGE}\r\n")),
            expect(AUTHENTICATE, "<TAG> NO [AUTHENTICATIONFAILED] Denied\r\n"),
        ]);
        assert_eq!(result.err().unwrap().kind, RemoteErrorKind::Rejected);
        server.finish();
    }
}
