//! The submitter and its sessions against a scripted server on loopback.

use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    ClientCertificate, Credential, DsnNotify, DsnRequest, DsnReturn, Envelope, Login, RemoteError,
    RemoteErrorKind, SmtpTransfer, Submission, SubmissionFeatures, Submitter, sasl,
};
use fluxmail_net::{Network, NetworkConfig, Pin};
use fluxmail_proto::{Endpoint, OAuthSasl, Security};

use crate::SmtpSubmitter;
use crate::fake::{
    FakeServer, Listener, Step, Transport, bdat, client_identity, data, expect, expect_all,
    self_signed, self_signed_server, self_signed_server_asking_for,
};
use crate::session::CHUNK_SIZE;

const GREETING: &str = "220 mx.test ESMTP ready\r\n";
const USER: &str = "alice@example.org";
const PASSWORD: &str = "p@ss w\u{f6}rd";
const TOKEN: &str = "ya29.a0AfH6SMB-token";
const EHLO: &str = "EHLO [127.0.0.1]";
const OK: &str = "250 2.0.0 OK\r\n";
const GO_AHEAD: &str = "354 End data with <CR><LF>.<CR><LF>\r\n";
const QUEUED: &str = "250 2.0.0 Ok: queued as 4F2A\r\n";
const BOB: &str = "bob@example.net";
const CAROL: &str = "carol@example.net";
const MESSAGE: &[u8] =
    b"From: alice@example.org\r\nTo: bob@example.net\r\nSubject: hi\r\n\r\nHello.\r\n";

fn b64(bytes: impl AsRef<[u8]>) -> String {
    STANDARD.encode(bytes)
}

/// The `250` reply to `EHLO` offering `extensions`.
fn ehlo_reply(extensions: &[&str]) -> String {
    let mut lines = vec!["mx.test greets you"];
    lines.extend_from_slice(extensions);
    let last = lines.len() - 1;
    lines
        .iter()
        .enumerate()
        .map(|(at, line)| format!("250{}{line}\r\n", if at == last { ' ' } else { '-' }))
        .collect()
}

fn plain_command() -> String {
    format!("AUTH PLAIN {}", b64(sasl::plain("", USER, PASSWORD)))
}

/// `EHLO`, then a sign-in with `PLAIN` to a server that offers `extensions`
/// besides `AUTH PLAIN LOGIN`.
fn sign_in(extensions: &[&str]) -> Vec<Step> {
    let mut offered = vec!["AUTH PLAIN LOGIN"];
    offered.extend_from_slice(extensions);
    vec![
        expect(EHLO, &ehlo_reply(&offered)),
        expect(&plain_command(), "235 2.7.0 Authentication successful\r\n"),
    ]
}

fn mail() -> String {
    format!("MAIL FROM:<{USER}>")
}

fn rcpt(address: &str) -> String {
    format!("RCPT TO:<{address}>")
}

fn quit() -> Step {
    expect("QUIT", "221 2.0.0 Bye\r\n")
}

/// A transaction with `DATA`, one command at a time.
fn data_transaction(recipients: &[&str]) -> Vec<Step> {
    let mut steps = vec![expect(&mail(), OK)];
    steps.extend(recipients.iter().map(|to| expect(&rcpt(to), OK)));
    steps.push(expect("DATA", GO_AHEAD));
    steps.push(data(QUEUED));
    steps
}

fn endpoint(port: u16, security: Security) -> Endpoint {
    Endpoint {
        host: "localhost".to_owned(),
        port,
        security,
    }
}

fn password_login() -> Login<'static> {
    Login {
        username: USER,
        credential: Credential::Password(PASSWORD),
    }
}

fn token_login() -> Login<'static> {
    Login {
        username: USER,
        credential: Credential::Bearer(TOKEN),
    }
}

fn envelope(to: &[&str]) -> Envelope {
    Envelope::new(USER, to.iter().map(|a| (*a).to_owned()).collect())
}

/// Starts a server that greets with `greeting` and follows the steps
/// `steps` makes from the port it listens on, with a submitter that
/// trusts its certificate.
fn serve_with(
    security: Security,
    greeting: &str,
    steps: impl FnOnce(u16) -> Vec<Step>,
) -> (FakeServer, SmtpSubmitter, Endpoint) {
    let (network, config) = self_signed("localhost");
    let transport = match security {
        Security::Tls => Transport::ImplicitTls(config),
        Security::StartTls => Transport::StartTls(config),
        Security::Plain => Transport::Plain,
    };
    let listener = Listener::bind();
    let port = listener.port();
    let server = listener.serve(transport, greeting, steps(port));
    (
        server,
        SmtpSubmitter::new(network),
        endpoint(port, security),
    )
}

fn serve(steps: Vec<Step>) -> (FakeServer, SmtpSubmitter, Endpoint) {
    serve_with(Security::Tls, GREETING, |_| steps)
}

/// A signed-in session over implicit TLS.
fn session(steps: Vec<Step>) -> (FakeServer, Box<dyn Submission>) {
    let (server, submitter, endpoint) = serve(steps);
    let session = submitter.connect(&endpoint, &password_login()).unwrap();
    (server, session)
}

/// The error a connection attempt over implicit TLS ends in.
fn connect_error(steps: Vec<Step>, login: &Login<'_>) -> (FakeServer, RemoteError) {
    let (server, submitter, endpoint) = serve(steps);
    let error = submitter.connect(&endpoint, login).err().unwrap();
    (server, error)
}

#[test]
fn a_message_goes_over_implicit_tls_with_data_and_dot_stuffing() {
    let message = b"Subject: dots\r\n\r\n.leading\r\nplain\r\n..two\r\n.\r\nend\r\n";
    let mut steps = sign_in(&[]);
    steps.extend(data_transaction(&[BOB, CAROL]));
    steps.push(quit());
    let (server, mut session) = session(steps);

    session.send(&envelope(&[BOB, CAROL]), message).unwrap();
    session.quit();

    let seen = server.finish();
    assert_eq!(
        seen.commands,
        [
            EHLO,
            &plain_command(),
            &mail(),
            &rcpt(BOB),
            &rcpt(CAROL),
            "DATA",
            "QUIT"
        ]
    );
    assert_eq!(
        seen.bodies,
        [b"Subject: dots\r\n\r\n..leading\r\nplain\r\n...two\r\n..\r\nend\r\n".to_vec()]
    );
}

#[test]
fn starttls_encrypts_before_the_sign_in_is_sent() {
    let steps = vec![
        expect(EHLO, &ehlo_reply(&["STARTTLS"])),
        expect("STARTTLS", "220 2.0.0 Ready to start TLS\r\n"),
        Step::Upgrade,
        // What the server offered in the clear is asked again.
        expect(EHLO, &ehlo_reply(&["AUTH PLAIN"])),
        expect(&plain_command(), "235 2.7.0 ok\r\n"),
        quit(),
    ];
    let (server, submitter, endpoint) = serve_with(Security::StartTls, GREETING, |_| steps);
    let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
    session.quit();
    // The sign-in reached a server that could only read it after upgrading.
    assert_eq!(server.finish().commands.len(), 5);
}

#[test]
fn a_server_without_starttls_is_refused_before_any_credential() {
    let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH PLAIN"]))];
    let (server, submitter, endpoint) = serve_with(Security::StartTls, GREETING, |_| steps);
    let error = submitter
        .connect(&endpoint, &password_login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("STARTTLS"), "{error}");
    assert_eq!(server.finish().commands, [EHLO]);
}

#[test]
fn a_refused_starttls_sends_no_credential() {
    let steps = vec![
        expect(EHLO, &ehlo_reply(&["STARTTLS", "AUTH PLAIN"])),
        expect(
            "STARTTLS",
            "454 4.7.0 TLS not available due to a local problem\r\n",
        ),
    ];
    let (server, submitter, endpoint) = serve_with(Security::StartTls, GREETING, |_| steps);
    let error = submitter
        .connect(&endpoint, &password_login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("STARTTLS"), "{error}");
    assert_eq!(server.finish().commands, [EHLO, "STARTTLS"]);
}

#[test]
fn data_that_rides_in_with_the_starttls_answer_is_refused() {
    let steps = vec![
        expect(EHLO, &ehlo_reply(&["STARTTLS"])),
        expect("STARTTLS", "220 2.0.0 Ready\r\n250 2.0.0 injected\r\n"),
    ];
    let (server, submitter, endpoint) = serve_with(Security::StartTls, GREETING, |_| steps);
    let error = submitter
        .connect(&endpoint, &password_login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("ahead of the TLS handshake"),
        "{error}"
    );
    assert_eq!(server.finish().commands, [EHLO, "STARTTLS"]);
}

#[test]
fn a_certificate_nobody_vouches_for_is_refused_with_its_fingerprint_and_accepted_once_pinned() {
    let (der, config) = self_signed_server("localhost");
    let fingerprint = fluxmail_net::hex(&fluxmail_net::sha256(&der));
    let server = FakeServer::start(Transport::ImplicitTls(config.clone()), GREETING, vec![]);
    let error = SmtpSubmitter::new(Network::new())
        .connect(&endpoint(server.port(), Security::Tls), &password_login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
    assert!(error.message.contains(&fingerprint), "{error}");
    // The handshake failed before the server could greet.
    drop(server);

    // The person compares the fingerprint and pins it for this server.
    let mut steps = sign_in(&[]);
    steps.push(quit());
    let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, steps);
    let network = Network::new();
    network.configure(NetworkConfig {
        pins: vec![Pin {
            host: "localhost".to_owned(),
            port: server.port(),
            sha256: fluxmail_net::sha256(&der),
        }],
        ..NetworkConfig::default()
    });
    let mut session = SmtpSubmitter::new(network)
        .connect(&endpoint(server.port(), Security::Tls), &password_login())
        .unwrap();
    session.quit();
    server.finish();
}

#[test]
fn a_greeting_that_is_not_220_ends_the_connection_attempt() {
    for (greeting, kind) in [
        (
            "554 5.3.2 No SMTP service here\r\n",
            RemoteErrorKind::Protocol,
        ),
        (
            "421 4.3.2 Service not available\r\n",
            RemoteErrorKind::Unreachable,
        ),
    ] {
        let (_server, submitter, endpoint) = serve_with(Security::Tls, greeting, |_| vec![]);
        let error = submitter
            .connect(&endpoint, &password_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, kind, "{greeting}");
        assert!(
            error.message.contains(greeting.get(..3).unwrap()),
            "{error}"
        );
    }
}

#[test]
fn a_multiline_greeting_is_read_whole() {
    let greeting = "220-mx.test ESMTP\r\n220-welcome\r\n220 ready\r\n";
    let mut steps = sign_in(&[]);
    steps.push(quit());
    let (server, submitter, endpoint) = serve_with(Security::Tls, greeting, |_| steps);
    let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
    session.quit();
    server.finish();
}

#[test]
fn a_server_that_does_not_know_ehlo_gets_helo_and_no_sign_in() {
    let mut steps = vec![
        expect(EHLO, "502 5.5.1 Command not implemented\r\n"),
        expect("HELO [127.0.0.1]", "250 mx.test\r\n"),
    ];
    steps.extend(data_transaction(&[BOB]));
    steps.push(quit());
    let (server, mut session) = session(steps);
    assert_eq!(session.features(), SubmissionFeatures::default());
    session.send(&envelope(&[BOB]), MESSAGE).unwrap();
    session.quit();
    let seen = server.finish();
    assert!(seen.commands.iter().all(|line| !line.starts_with("AUTH")));
}

#[test]
fn features_report_what_the_server_offered() {
    let mut steps = sign_in(&[
        "PIPELINING",
        "8BITMIME",
        "SMTPUTF8",
        "DSN",
        "CHUNKING",
        "REQUIRETLS",
        "SIZE 52428800",
        "ENHANCEDSTATUSCODES",
    ]);
    steps.push(quit());
    let (server, mut session) = session(steps);
    assert_eq!(
        session.features(),
        SubmissionFeatures {
            max_size: Some(52_428_800),
            eight_bit_mime: true,
            smtp_utf8: true,
            dsn: true,
            chunking: true,
            require_tls: true,
            pipelining: true,
            enhanced_status_codes: true,
            ..SubmissionFeatures::default()
        }
    );
    session.quit();
    server.finish();
}

mod sign_in_mechanisms {
    use super::*;

    #[test]
    fn login_answers_each_challenge_in_turn() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH LOGIN"])),
            expect("AUTH LOGIN", "334 VXNlcm5hbWU6\r\n"),
            expect(&b64(USER), "334 UGFzc3dvcmQ6\r\n"),
            expect(&b64(PASSWORD), "235 2.7.0 ok\r\n"),
            quit(),
        ];
        let (server, mut session) = session(steps);
        session.quit();
        server.finish();
    }

    #[test]
    fn the_older_auth_equals_listing_is_understood() {
        let steps = vec![
            expect(EHLO, "250-mx.test\r\n250 AUTH=PLAIN\r\n"),
            expect(&plain_command(), "235 2.7.0 ok\r\n"),
            quit(),
        ];
        let (server, mut session) = session(steps);
        session.quit();
        server.finish();
    }

    #[test]
    fn xoauth2_carries_the_token_in_the_first_line() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH LOGIN PLAIN XOAUTH2 OAUTHBEARER"])),
            expect(
                &format!("AUTH XOAUTH2 {}", b64(sasl::xoauth2(USER, TOKEN))),
                "235 2.7.0 Accepted\r\n",
            ),
            quit(),
        ];
        let (server, submitter, endpoint) = serve(steps);
        let mut session = submitter.connect(&endpoint, &token_login()).unwrap();
        session.quit();
        server.finish();
    }

    #[test]
    fn a_long_xoauth2_initial_response_waits_for_the_empty_challenge() {
        let token = "token".repeat(250);
        let reason = r#"{"status":"401"}"#;
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH XOAUTH2"])),
            expect("AUTH XOAUTH2", "334 \r\n"),
            expect(
                &b64(sasl::xoauth2(USER, &token)),
                &format!("334 {}\r\n", b64(reason)),
            ),
            expect("", "535 5.7.8 Token expired\r\n"),
        ];
        let (server, submitter, endpoint) = serve(steps);
        let login = Login {
            username: USER,
            credential: Credential::Bearer(&token),
        };
        let error = submitter.connect(&endpoint, &login).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("401"), "{error}");
        assert!(!error.message.contains(&token), "{error}");
        server.finish();
    }

    #[test]
    fn xoauth2_answers_the_error_challenge_to_get_the_final_refusal() {
        let reason = r#"{"status":"401","schemes":"Bearer","scope":"https://mail.google.com/"}"#;
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH XOAUTH2"])),
            expect(
                &format!("AUTH XOAUTH2 {}", b64(sasl::xoauth2(USER, TOKEN))),
                &format!("334 {}\r\n", b64(reason)),
            ),
            // An empty line asks the server for the error itself.
            expect(
                "",
                "535-5.7.8 Username and Password not accepted.\r\n535 5.7.8 Learn more\r\n",
            ),
        ];
        let (server, error) = connect_error(steps, &token_login());
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("535 5.7.8"), "{error}");
        assert!(error.message.contains(r#""status":"401""#), "{error}");
        assert!(!error.message.contains(TOKEN), "{error}");
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn oauthbearer_names_the_host_and_port_it_connected_to() {
        let (server, submitter, endpoint) = serve_with(Security::Tls, GREETING, |port| {
            vec![
                expect(EHLO, &ehlo_reply(&["AUTH PLAIN OAUTHBEARER"])),
                expect(
                    &format!(
                        "AUTH OAUTHBEARER {}",
                        b64(sasl::oauthbearer(USER, "localhost", port, TOKEN))
                    ),
                    "235 2.7.0 Accepted\r\n",
                ),
                quit(),
            ]
        });
        let mut session = submitter.connect(&endpoint, &token_login()).unwrap();
        session.quit();
        server.finish();
    }

    #[test]
    fn a_provider_that_names_its_mechanism_overrides_the_usual_order() {
        let named = |sasl| Login {
            username: USER,
            credential: Credential::OAuth { token: TOKEN, sasl },
        };
        // The server offers both and the habit is XOAUTH2 first.
        let (server, submitter, endpoint) = serve_with(Security::Tls, GREETING, |port| {
            vec![
                expect(EHLO, &ehlo_reply(&["AUTH XOAUTH2 OAUTHBEARER"])),
                expect(
                    &format!(
                        "AUTH OAUTHBEARER {}",
                        b64(sasl::oauthbearer(USER, "localhost", port, TOKEN))
                    ),
                    "235 2.7.0 Accepted\r\n",
                ),
                quit(),
            ]
        });
        let mut session = submitter
            .connect(&endpoint, &named(OAuthSasl::OAuthBearer))
            .unwrap();
        session.quit();
        server.finish();

        // Naming a mechanism the server lacks does not fall back to the other.
        let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH PLAIN XOAUTH2"]))];
        let (server, error) = connect_error(steps, &named(OAuthSasl::OAuthBearer));
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.finish();

        // `Auto` is the usual order.
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH OAUTHBEARER XOAUTH2"])),
            expect(
                &format!("AUTH XOAUTH2 {}", b64(sasl::xoauth2(USER, TOKEN))),
                "235 2.7.0 Accepted\r\n",
            ),
            quit(),
        ];
        let (server, submitter, endpoint) = serve(steps);
        let mut session = submitter
            .connect(&endpoint, &named(OAuthSasl::Auto))
            .unwrap();
        session.quit();
        server.finish();
    }

    #[test]
    fn oauthbearer_answers_the_error_challenge_with_a_control_a() {
        let reason = r#"{"status":"invalid_token"}"#;
        let (server, submitter, endpoint) = serve_with(Security::Tls, GREETING, |port| {
            vec![
                expect(EHLO, &ehlo_reply(&["AUTH OAUTHBEARER"])),
                expect(
                    &format!(
                        "AUTH OAUTHBEARER {}",
                        b64(sasl::oauthbearer(USER, "localhost", port, TOKEN))
                    ),
                    &format!("334 {}\r\n", b64(reason)),
                ),
                expect(&b64(b"\x01"), "535 5.7.8 Token expired\r\n"),
            ]
        });
        let error = submitter.connect(&endpoint, &token_login()).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("invalid_token"), "{error}");
        assert_eq!(server.finish().commands.len(), 3);
    }

    /// The exchange of RFC 7677 section 3 (user `user`, password `pencil`).
    const SCRAM_NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
    const SCRAM_CLIENT_FIRST: &str = "n,,n=user,r=rOprNGfwEbeRWgbNEkqO";
    const SCRAM_SERVER_FIRST: &str = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    const SCRAM_CLIENT_FINAL: &str = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=";
    const SCRAM_SERVER_FINAL: &str = "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";

    fn scram_login() -> Login<'static> {
        Login {
            username: "user",
            credential: Credential::Password("pencil"),
        }
    }

    /// A SCRAM-SHA-256 sign-in up to the server's final message `last`.
    fn scram_steps(last: &str) -> Vec<Step> {
        vec![
            expect(
                EHLO,
                &ehlo_reply(&["AUTH PLAIN LOGIN SCRAM-SHA-256 CRAM-MD5"]),
            ),
            expect(
                &format!("AUTH SCRAM-SHA-256 {}", b64(SCRAM_CLIENT_FIRST)),
                &format!("334 {}\r\n", b64(SCRAM_SERVER_FIRST)),
            ),
            expect(&b64(SCRAM_CLIENT_FINAL), last),
        ]
    }

    #[test]
    fn scram_sha_256_is_preferred_and_the_servers_proof_is_checked() {
        let mut steps = scram_steps(&format!("334 {}\r\n", b64(SCRAM_SERVER_FINAL)));
        steps.push(expect("", "235 2.7.0 Authentication successful\r\n"));
        steps.push(quit());
        let (server, submitter, endpoint) = serve(steps);
        let mut session = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .unwrap();
        session.quit();
        let seen = server.finish();
        // The password itself never went over the wire.
        assert!(seen.commands.iter().all(|line| !line.contains("pencil")));
    }

    #[test]
    fn a_server_that_cannot_check_scram_takes_the_password_once_under_tls() {
        // A server that hands passwords to `saslauthd` refuses the client's
        // first message of a mechanism it advertises.
        let attempts = |answer: &str| {
            vec![
                expect(EHLO, &ehlo_reply(&["AUTH PLAIN LOGIN SCRAM-SHA-256"])),
                expect(
                    &format!("AUTH SCRAM-SHA-256 {}", b64(SCRAM_CLIENT_FIRST)),
                    "535 5.7.8 authentication failure\r\n",
                ),
                expect(
                    &format!("AUTH PLAIN {}", b64(sasl::plain("", "user", "pencil"))),
                    answer,
                ),
            ]
        };
        let mut steps = attempts("235 2.7.0 Authentication successful\r\n");
        steps.push(quit());
        let (server, submitter, endpoint) = serve(steps);
        let mut session = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .unwrap();
        session.quit();
        server.finish();

        // A wrong password is still one, and gets no third try.
        let (server, submitter, endpoint) = serve(attempts("535 5.7.8 bad credentials\r\n"));
        let error = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert!(error.message.contains("bad credentials"), "{error}");
        server.finish();

        // One it cannot check just now is not.
        let (server, submitter, endpoint) = serve(attempts("454 4.7.0 try again later\r\n"));
        let error = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        server.finish();
    }

    #[test]
    fn a_server_that_cannot_prove_the_password_is_refused() {
        // The proof of another password.
        let wrong = "v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        let (server, submitter, endpoint) = serve(scram_steps(&format!("334 {}\r\n", b64(wrong))));
        let error = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("prove"), "{error}");
        server.finish();
    }

    #[test]
    fn a_server_that_signs_in_without_proving_the_password_is_refused() {
        let (server, submitter, endpoint) =
            serve(scram_steps("235 2.7.0 Authentication successful\r\n"));
        let error = submitter
            .with_nonce(SCRAM_NONCE)
            .connect(&endpoint, &scram_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("prove"), "{error}");
        server.finish();
    }

    #[test]
    fn a_server_that_keeps_challenging_is_cancelled() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH LOGIN"])),
            expect("AUTH LOGIN", "334 VXNlcm5hbWU6\r\n"),
            expect(&b64(USER), "334 UGFzc3dvcmQ6\r\n"),
            expect(&b64(PASSWORD), "334 UGFzc3dvcmQ6\r\n"),
            expect("*", "501 5.0.0 Authentication cancelled\r\n"),
        ];
        let (server, error) = connect_error(steps, &password_login());
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("LOGIN"), "{error}");
        server.finish();
    }

    #[test]
    fn a_refused_password_is_a_rejection() {
        for code in [
            "535 5.7.8 Authentication credentials invalid",
            "534 5.7.9 Application-specific password required",
            "530 5.7.0 Authentication required",
        ] {
            let steps = vec![
                expect(EHLO, &ehlo_reply(&["AUTH PLAIN"])),
                expect(&plain_command(), &format!("{code}\r\n")),
            ];
            let (server, error) = connect_error(steps, &password_login());
            assert_eq!(error.kind, RemoteErrorKind::Rejected, "{code}");
            assert!(error.message.contains(code), "{error}");
            assert!(!error.message.contains(PASSWORD), "{error}");
            server.finish();
        }
    }

    #[test]
    fn a_temporary_sign_in_failure_is_unreachable() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH PLAIN"])),
            expect(
                &plain_command(),
                "454 4.7.0 Temporary authentication failure\r\n",
            ),
        ];
        let (server, error) = connect_error(steps, &password_login());
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        server.finish();
    }

    #[test]
    fn a_nul_in_a_plain_sign_in_is_refused_before_it_is_sent() {
        let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH PLAIN"]))];
        let login = Login {
            username: USER,
            credential: Credential::Password("pass\0word"),
        };
        let (server, error) = connect_error(steps, &login);
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert_eq!(server.finish().commands, [EHLO]);
    }

    #[test]
    fn a_challenge_plain_cannot_answer_is_cancelled() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH PLAIN"])),
            expect(&plain_command(), "334 UGFzc3dvcmQ6\r\n"),
            expect("*", "501 5.0.0 Authentication cancelled\r\n"),
        ];
        let (server, error) = connect_error(steps, &password_login());
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("PLAIN"), "{error}");
        server.finish();
    }

    #[test]
    fn a_password_is_never_offered_to_a_server_that_only_takes_tokens() {
        let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH XOAUTH2 OAUTHBEARER"]))];
        let (server, error) = connect_error(steps, &password_login());
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("password"), "{error}");
        assert!(error.message.contains("XOAUTH2, OAUTHBEARER"), "{error}");
        assert_eq!(server.finish().commands, [EHLO]);
    }

    #[test]
    fn a_token_is_never_offered_to_a_server_that_only_takes_passwords() {
        let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH PLAIN LOGIN CRAM-MD5"]))];
        let (server, error) = connect_error(steps, &token_login());
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("OAuth"), "{error}");
        assert_eq!(server.finish().commands, [EHLO]);
    }

    #[test]
    fn a_server_with_only_mechanisms_nobody_speaks_is_a_protocol_error() {
        let steps = vec![expect(EHLO, &ehlo_reply(&["AUTH GSSAPI DIGEST-MD5"]))];
        let (server, error) = connect_error(steps, &password_login());
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert_eq!(server.finish().commands, [EHLO]);
    }

    /// The exchange of MS-NLMP 4.2.4 (user `Domain\User`, password
    /// `Password`, server challenge `0123456789abcdef`, client challenge
    /// `aaaaaaaa`, no server timestamp), as base64.
    const NTLM_NEGOTIATE: &str = "TlRMTVNTUAABAAAABYKIoAAAAAAgAAAAAAAAACAAAAA=";
    const NTLM_CHALLENGE: &str = "TlRMTVNTUAACAAAAAAAAADAAAAAFgoigASNFZ4mrze8AAAAAAAAAACQAJAAwAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAA";
    const NTLM_AUTHENTICATE: &str = "TlRMTVNTUAADAAAAGAAYAEAAAABUAFQAWAAAAAwADACsAAAACAAIALgAAAAAAAAAwAAAAAAAAADAAAAABYKIoDFGF8cj32VDW/a6OVMcCLlhYWFhYWFhYZEMb0ViojTnwL+31v6o0d0BAQAAAAAAAAAAAAAAAAAAYWFhYWFhYWEAAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAAAAAAAEQAbwBtAGEAaQBuAFUAcwBlAHIA";

    fn ntlm_steps(last: &str) -> Vec<Step> {
        vec![
            expect(EHLO, &ehlo_reply(&["AUTH PLAIN LOGIN NTLM"])),
            expect("AUTH NTLM", "334 \r\n"),
            expect(NTLM_NEGOTIATE, &format!("334 {NTLM_CHALLENGE}\r\n")),
            expect(NTLM_AUTHENTICATE, last),
        ]
    }

    fn ntlm_login() -> Login<'static> {
        Login {
            username: "Domain\\User",
            credential: Credential::Password("Password"),
        }
    }

    #[test]
    fn ntlm_signs_in_by_three_messages() {
        let mut steps = ntlm_steps("235 2.7.0 Authentication successful\r\n");
        steps.push(quit());
        let (server, submitter, endpoint) = serve(steps);
        let mut session = submitter
            .with_nonce("aaaaaaaa")
            .connect(&endpoint, &ntlm_login())
            .unwrap();
        session.quit();
        // The password itself never went over the wire.
        assert!(
            server
                .finish()
                .commands
                .iter()
                .all(|line| !line.contains("Password"))
        );
    }

    #[test]
    fn a_refused_ntlm_login_is_a_rejection() {
        let refusal = "535 5.7.8 Authentication credentials invalid\r\n";
        let mut steps = ntlm_steps(refusal);
        // The password itself gets one try before it counts as wrong.
        steps.push(expect(
            &format!(
                "AUTH PLAIN {}",
                b64(sasl::plain("", "Domain\\User", "Password"))
            ),
            refusal,
        ));
        let (server, submitter, endpoint) = serve(steps);
        let error = submitter
            .with_nonce("aaaaaaaa")
            .connect(&endpoint, &ntlm_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        server.finish();
    }
}

mod transactions {
    use super::*;

    #[test]
    fn pipelining_sends_the_whole_opening_before_reading_a_reply() {
        let mut steps = sign_in(&["PIPELINING"]);
        steps.push(expect_all(
            &[&mail(), &rcpt(BOB), &rcpt(CAROL), "DATA"],
            &format!("{OK}{OK}{OK}{GO_AHEAD}"),
        ));
        steps.push(data(QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap();
        session.quit();
        let seen = server.finish();
        assert_eq!(seen.bodies, [MESSAGE.to_vec()]);
    }

    #[test]
    fn without_pipelining_each_command_waits_for_its_answer() {
        let mut steps = sign_in(&[]);
        steps.extend(data_transaction(&[BOB, CAROL]));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies, [MESSAGE.to_vec()]);
    }

    #[test]
    fn chunking_sends_the_message_as_it_is_with_pipelined_envelope() {
        let message = b"Subject: dots\r\n\r\n.leading\r\n..two\r\n.\r\nend\r\n";
        let mut steps = sign_in(&["PIPELINING", "CHUNKING"]);
        steps.push(expect_all(&[&mail(), &rcpt(BOB)], &format!("{OK}{OK}")));
        steps.push(bdat(QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), message).unwrap();
        session.quit();
        let seen = server.finish();
        assert_eq!(seen.bodies, [message.to_vec()]);
        let chunk = format!("BDAT {} LAST", message.len());
        assert!(seen.commands.contains(&chunk), "{:?}", seen.commands);
        assert!(!seen.commands.iter().any(|line| line == "DATA"));
    }

    #[test]
    fn chunking_without_pipelining_goes_one_command_at_a_time() {
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies, [MESSAGE.to_vec()]);
    }

    #[test]
    fn a_refused_chunk_resets_the_server_and_leaves_the_session_usable() {
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat("554 5.3.4 Message too big for system\r\n"));
        steps.push(expect("RSET", OK));
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("554 5.3.4"), "{error}");
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    const URL: &str = "imap://alice@example.org/Sent;UIDVALIDITY=7/;UID=42;URLAUTH=submit+alice:internal:0123456789abcdef0123456789abcdef01234567";

    fn burl() -> String {
        format!("BURL {URL} LAST")
    }

    fn final_handoff(transfer: SmtpTransfer, reply: &str) -> Vec<Step> {
        let mut steps = sign_in(match transfer {
            SmtpTransfer::Data => &[],
            SmtpTransfer::Bdat => &["CHUNKING"],
            SmtpTransfer::Burl => &["BURL imap"],
        });
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        match transfer {
            SmtpTransfer::Data => {
                steps.push(expect("DATA", GO_AHEAD));
                steps.push(data(reply));
            }
            SmtpTransfer::Bdat => steps.push(bdat(reply)),
            SmtpTransfer::Burl => steps.push(expect(&burl(), reply)),
        }
        steps
    }

    fn send_final(session: &mut dyn Submission, transfer: SmtpTransfer) -> Result<(), RemoteError> {
        if matches!(transfer, SmtpTransfer::Burl) {
            session.send_url(&envelope(&[BOB]), URL, MESSAGE)
        } else {
            session.send(&envelope(&[BOB]), MESSAGE)
        }
    }

    #[test]
    fn only_burl_can_fall_back_on_an_observed_554_at_handoff() {
        for transfer in [SmtpTransfer::Data, SmtpTransfer::Bdat, SmtpTransfer::Burl] {
            let mut steps = final_handoff(transfer, "554 5.7.0 Delivery refused\r\n");
            if !matches!(transfer, SmtpTransfer::Data) {
                steps.push(expect("RSET", OK));
            }
            steps.push(quit());
            let (server, mut session) = session(steps);
            let error = send_final(session.as_mut(), transfer).unwrap_err();
            let kind = if matches!(transfer, SmtpTransfer::Burl) {
                RemoteErrorKind::Unsupported
            } else {
                RemoteErrorKind::Denied
            };
            assert_eq!(error.kind, kind, "{transfer:?}");
            assert_eq!(error.status.as_deref(), Some("5.7.0"), "{transfer:?}");
            session.quit();
            server.finish();
        }
    }

    #[test]
    fn nonfinal_and_malformed_replies_leave_the_handoff_unconfirmed() {
        for transfer in [SmtpTransfer::Data, SmtpTransfer::Bdat, SmtpTransfer::Burl] {
            for reply in [
                "199 Unexpected\r\n",
                GO_AHEAD,
                "250-2.0.0 Accepted\r\n554 5.7.0 Refused\r\n",
                "554 5.7.0 Missing CRLF\n",
                "600 Unknown\r\n",
            ] {
                let (server, mut session) = session(final_handoff(transfer, reply));
                let error = send_final(session.as_mut(), transfer).unwrap_err();
                assert_eq!(
                    error.kind,
                    RemoteErrorKind::Unreachable,
                    "{transfer:?}: {reply:?}"
                );
                assert!(error.message.contains("could not be confirmed"), "{error}");
                let again = send_final(session.as_mut(), transfer).unwrap_err();
                assert!(again.message.contains("closed"), "{again}");
                // The script rejects a reset, quit, or any repeated transaction.
                server.finish();
            }
        }
    }

    #[test]
    fn interrupting_a_final_multiline_reply_leaves_the_handoff_unconfirmed() {
        for transfer in [SmtpTransfer::Data, SmtpTransfer::Bdat, SmtpTransfer::Burl] {
            let (ready, waiting) = mpsc::channel();
            let mut steps = final_handoff(transfer, "250-2.0.0 Accepted\r\n");
            steps.push(Step::Notify(ready));
            let (server, mut session) = session(steps);
            let interrupter = session.interrupter().unwrap();
            let waker = std::thread::spawn(move || {
                waiting.recv().unwrap();
                interrupter.interrupt();
            });
            let error = send_final(session.as_mut(), transfer).unwrap_err();
            waker.join().unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{transfer:?}");
            assert!(error.message.contains("interrupted"), "{error}");
            let transcript = server.finish();
            if matches!(transfer, SmtpTransfer::Burl) {
                assert_eq!(transcript.commands.last(), Some(&burl()));
            } else {
                assert_eq!(transcript.bodies, [MESSAGE.to_vec()]);
            }
        }
    }

    #[test]
    fn burl_has_the_server_fetch_the_message_and_sends_none_of_it() {
        let mut steps = sign_in(&["BURL imap"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect(&rcpt(CAROL), OK));
        steps.push(expect(&burl(), QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        assert!(session.features().burl_imap);
        session
            .send_url(&envelope(&[BOB, CAROL]), URL, MESSAGE)
            .unwrap();
        session.quit();
        let seen = server.finish();
        assert!(seen.bodies.is_empty(), "{:?}", seen.bodies);
        assert!(
            !seen
                .commands
                .iter()
                .any(|line| line == "DATA" || line.starts_with("BDAT")),
            "{:?}",
            seen.commands
        );
    }

    #[test]
    fn burl_goes_after_a_pipelined_envelope_whatever_chunking_offers() {
        let mut steps = sign_in(&["PIPELINING", "CHUNKING", "BURL imap"]);
        steps.push(expect_all(&[&mail(), &rcpt(BOB)], &format!("{OK}{OK}")));
        steps.push(expect(&burl(), QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        session.send_url(&envelope(&[BOB]), URL, MESSAGE).unwrap();
        session.quit();
        let seen = server.finish();
        assert!(seen.bodies.is_empty(), "{:?}", seen.bodies);
    }

    #[test]
    fn a_refused_burl_leaves_the_session_ready_for_the_text_itself() {
        let mut steps = sign_in(&["BURL imap"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect(&burl(), "554 5.7.0 Cannot fetch the URL\r\n"));
        steps.push(expect("RSET", OK));
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        let error = session
            .send_url(&envelope(&[BOB]), URL, MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert_eq!(error.status.as_deref(), Some("5.7.0"));
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies, [MESSAGE.to_vec()]);
    }

    #[test]
    fn a_temporary_failure_at_burl_ends_the_session_as_deferred() {
        let mut steps = sign_in(&["BURL imap"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect(&burl(), "451 4.4.1 IMAP server unreachable\r\n"));
        steps.push(expect("RSET", OK));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session
            .send_url(&envelope(&[BOB]), URL, MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        drop(session);
        server.finish();
    }

    #[test]
    fn a_refused_recipient_stops_the_transaction_before_burl() {
        let mut steps = sign_in(&["BURL imap"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), "550 5.1.1 No such user\r\n"));
        steps.push(expect("RSET", OK));
        let (server, mut session) = session(steps);
        let error = session
            .send_url(&envelope(&[BOB]), URL, MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        drop(session);
        assert!(
            !server
                .finish()
                .commands
                .iter()
                .any(|line| line.starts_with("BURL"))
        );
    }

    #[test]
    fn burl_is_refused_before_anything_is_sent_when_the_server_does_not_offer_it_for_imap() {
        for extensions in [&[][..], &["BURL"][..], &["BURL imaps"][..]] {
            let (server, mut session) = session(sign_in(extensions));
            assert!(!session.features().burl_imap);
            let error = session
                .send_url(&envelope(&[BOB]), URL, MESSAGE)
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{extensions:?}");
            drop(session);
            assert_eq!(server.finish().commands.len(), 2, "{extensions:?}");
        }
    }

    #[test]
    fn a_url_with_a_line_break_is_never_written() {
        let (server, mut session) = session(sign_in(&["BURL imap"]));
        let error = session
            .send_url(&envelope(&[BOB]), "imap://x/INBOX;UID=1\r\nQUIT", MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        drop(session);
        assert_eq!(server.finish().commands.len(), 2);
    }

    #[test]
    fn size_is_declared_and_a_message_over_it_is_refused_before_anything_is_sent() {
        let size = MESSAGE.len();
        let mut steps = sign_in(&["SIZE 100"]);
        steps.push(expect(&format!("{} SIZE={size}", mail()), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        assert_eq!(session.features().max_size, Some(100));

        let big = vec![b'x'; 200];
        let error = session.send(&envelope(&[BOB]), &big).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("200 bytes"), "{error}");
        assert!(error.message.contains("at most 100"), "{error}");
        // The session is fine: a message that fits goes through.
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        session.quit();
        let seen = server.finish();
        assert_eq!(
            seen.commands
                .iter()
                .filter(|c| c.starts_with("MAIL"))
                .count(),
            1
        );
    }

    #[test]
    fn eight_bit_international_and_dsn_requests_become_parameters() {
        let message = "Subject: caf\u{e9}\r\n\r\nna\u{ef}ve\r\n".as_bytes();
        let to = "j\u{fc}rgen@b\u{fc}cher.example";
        let request = DsnRequest {
            notify: DsnNotify::On {
                success: true,
                failure: true,
                delay: false,
            },
            ret: Some(DsnReturn::Full),
            envelope_id: Some("msg-1".to_owned()),
        };
        let mut steps = sign_in(&["PIPELINING", "8BITMIME", "SMTPUTF8", "DSN", "SIZE"]);
        steps.push(expect_all(
            &[
                &format!(
                    "{} SIZE={} BODY=8BITMIME SMTPUTF8 RET=FULL ENVID=msg-1",
                    mail(),
                    message.len()
                ),
                &format!("{} NOTIFY=SUCCESS,FAILURE ORCPT=utf-8;{to}", rcpt(to)),
                "DATA",
            ],
            &format!("{OK}{OK}{GO_AHEAD}"),
        ));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        session
            .send(&envelope(&[to]).with_dsn(request), message)
            .unwrap();
        drop(session);
        assert_eq!(server.finish().bodies, [message.to_vec()]);
    }

    #[test]
    fn what_the_server_does_not_offer_is_refused_without_sending_a_byte() {
        let mut steps = sign_in(&[]);
        steps.push(quit());
        let (server, mut session) = session(steps);

        let eight_bit = session
            .send(&envelope(&[BOB]), "caf\u{e9}\r\n".as_bytes())
            .unwrap_err();
        assert_eq!(eight_bit.kind, RemoteErrorKind::Unsupported);
        assert!(eight_bit.message.contains("8BITMIME"), "{eight_bit}");

        let international = session
            .send(&envelope(&["j\u{fc}rgen@b\u{fc}cher.example"]), MESSAGE)
            .unwrap_err();
        assert_eq!(international.kind, RemoteErrorKind::InvalidInput);
        assert!(
            international.message.contains("SMTPUTF8"),
            "{international}"
        );
        assert!(
            international
                .message
                .contains("j\u{fc}rgen@b\u{fc}cher.example"),
            "{international}"
        );

        let dsn = DsnRequest {
            notify: DsnNotify::Never,
            ret: None,
            envelope_id: None,
        };
        let asked = session
            .send(&envelope(&[BOB]).with_dsn(dsn), MESSAGE)
            .unwrap_err();
        assert_eq!(asked.kind, RemoteErrorKind::Unsupported);
        assert!(asked.message.contains("DSN"), "{asked}");

        let nobody = session.send(&envelope(&[]), MESSAGE).unwrap_err();
        assert!(nobody.message.contains("no recipients"), "{nobody}");

        session.quit();
        // Four refusals, and not a single command about any of them.
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn bare_line_feeds_are_corrected_before_they_are_sent() {
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        session
            .send(&envelope(&[BOB]), b"Subject: x\n\nline\n.\nend\n")
            .unwrap();
        drop(session);
        assert_eq!(
            server.finish().bodies,
            [b"Subject: x\r\n\r\nline\r\n.\r\nend\r\n".to_vec()]
        );
    }

    #[test]
    fn two_messages_share_a_session_and_the_second_starts_with_mail() {
        let mut steps = sign_in(&["PIPELINING"]);
        steps.push(expect_all(
            &[&mail(), &rcpt(BOB), "DATA"],
            &format!("{OK}{OK}{GO_AHEAD}"),
        ));
        steps.push(data(QUEUED));
        steps.push(expect_all(
            &[&mail(), &rcpt(CAROL), "DATA"],
            &format!("{OK}{OK}{GO_AHEAD}"),
        ));
        steps.push(data(QUEUED));
        steps.push(quit());
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        session.send(&envelope(&[CAROL]), b"second\r\n").unwrap();
        session.quit();
        let seen = server.finish();
        assert_eq!(seen.bodies, [MESSAGE.to_vec(), b"second\r\n".to_vec()]);
    }

    #[test]
    fn a_second_message_starts_with_mail_without_pipelining() {
        let mut steps = sign_in(&[]);
        steps.extend(data_transaction(&[BOB]));
        steps.extend(data_transaction(&[CAROL]));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        session.send(&envelope(&[CAROL]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies.len(), 2);
    }

    /// What a client sent as the text of `DATA` with the doubled dots taken
    /// out again.
    fn unstuffed(wire: &[u8]) -> Vec<u8> {
        let mut text = Vec::with_capacity(wire.len());
        let mut line_start = true;
        let mut bytes = wire.iter().peekable();
        while let Some(&byte) = bytes.next() {
            if line_start && byte == b'.' && bytes.peek() == Some(&&b'.') {
                // The first of a doubled dot is the stuffing.
                line_start = false;
                continue;
            }
            line_start = byte == b'\n';
            text.push(byte);
        }
        text
    }

    fn big_message() -> Vec<u8> {
        let mut message = b"Subject: big\r\n\r\n".to_vec();
        for line in 0..6000 {
            if line % 3 == 0 {
                message.extend_from_slice(b".");
            }
            message.extend_from_slice(format!("line {line} of a message that is long enough to fill the buffers many times over\r\n").as_bytes());
        }
        message
    }

    #[test]
    fn a_large_message_is_stuffed_as_it_streams() {
        let message = big_message();
        assert!(message.len() > 400_000);
        let mut steps = sign_in(&[]);
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), &message).unwrap();
        drop(session);
        let seen = server.finish();
        let wire = seen.bodies.first().unwrap();
        assert!(wire.len() > message.len());
        assert_eq!(unstuffed(wire), message);
    }

    /// `lines` lines of 17 bytes each, as a message.
    fn lines_of_17(lines: usize) -> Vec<u8> {
        b"0123456789abcde\r\n".repeat(lines)
    }

    /// A message of two and a half chunks.
    fn three_chunks() -> Vec<u8> {
        lines_of_17(CHUNK_SIZE * 5 / 2 / 17)
    }

    #[test]
    fn a_large_message_goes_in_chunks_and_only_the_last_is_marked() {
        let message = three_chunks();
        let rest = message.len() - 2 * CHUNK_SIZE;
        assert!(0 < rest && rest < CHUNK_SIZE);
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat("250 2.0.0 Chunk received\r\n"));
        steps.push(bdat("250 2.0.0 Chunk received\r\n"));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), &message).unwrap();
        drop(session);
        let seen = server.finish();
        let sizes: Vec<usize> = seen.bodies.iter().map(Vec::len).collect();
        assert_eq!(sizes, [CHUNK_SIZE, CHUNK_SIZE, rest]);
        assert_eq!(seen.bodies.concat(), message);
        let commands: Vec<String> = seen
            .commands
            .iter()
            .filter(|line| line.starts_with("BDAT"))
            .cloned()
            .collect();
        assert_eq!(
            commands,
            [
                format!("BDAT {CHUNK_SIZE}"),
                format!("BDAT {CHUNK_SIZE}"),
                format!("BDAT {rest} LAST")
            ]
        );
    }

    #[test]
    fn a_refused_chunk_ends_the_message_and_the_rest_is_never_sent() {
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat("552 5.3.4 Message too big for system\r\n"));
        steps.push(expect("RSET", OK));
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        let error = session
            .send(&envelope(&[BOB]), &three_chunks())
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("552 5.3.4"), "{error}");
        // The session goes on: a message that fits is taken.
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        let seen = server.finish();
        let sizes: Vec<usize> = seen.bodies.iter().map(Vec::len).collect();
        assert_eq!(sizes, [CHUNK_SIZE, MESSAGE.len()]);
    }

    #[test]
    fn an_empty_message_is_one_empty_last_chunk() {
        let mut steps = sign_in(&["CHUNKING"]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB]), b"").unwrap();
        drop(session);
        let seen = server.finish();
        assert!(seen.commands.contains(&"BDAT 0 LAST".to_owned()));
        assert_eq!(seen.bodies, [Vec::<u8>::new()]);
    }

    #[test]
    fn the_reply_to_the_end_of_a_message_may_take_longer_than_an_ordinary_one() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(""));
        steps.push(Step::Pause(Duration::from_millis(700)));
        steps.push(Step::Send(QUEUED.to_owned()));
        steps.push(expect(&mail(), ""));
        let (server, submitter, endpoint) = serve(steps);
        let submitter = submitter.with_timeouts(Duration::from_secs(5), Duration::from_millis(300));
        let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        // Ordinary replies are held to the shorter timeout again.
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("timed out"), "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn quit_says_goodbye_and_ends_the_session() {
        let mut steps = sign_in(&[]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        session.quit();
        // A second quit has nothing to say.
        session.quit();
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert_eq!(server.finish().commands.last().unwrap(), "QUIT");
    }
}

mod refused_recipients {
    use super::*;

    const UNKNOWN: &str =
        "550-5.1.1 The email account does not exist.\r\n550 5.1.1 Check the address\r\n";

    #[test]
    fn every_refused_recipient_is_named_and_the_transaction_reset() {
        let dave = "dave@example.net";
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), UNKNOWN));
        steps.push(expect(&rcpt(CAROL), OK));
        steps.push(expect(&rcpt(dave), "551 5.1.6 User has moved\r\n"));
        steps.push(expect("RSET", OK));
        steps.extend(data_transaction(&[CAROL]));
        let (server, mut session) = session(steps);

        let error = session
            .send(&envelope(&[BOB, CAROL, dave]), MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains("2 of 3 recipients"), "{error}");
        assert!(error.message.contains(BOB), "{error}");
        assert!(error.message.contains(dave), "{error}");
        assert!(!error.message.contains(CAROL), "{error}");
        assert!(
            error.message.contains("The email account does not exist"),
            "{error}"
        );
        assert!(error.message.contains("User has moved"), "{error}");

        // The session survived, and the second try needs no RSET of its own.
        session.send(&envelope(&[CAROL]), MESSAGE).unwrap();
        drop(session);
        let seen = server.finish();
        assert_eq!(seen.bodies.len(), 1);
        assert_eq!(seen.commands.iter().filter(|c| *c == "RSET").count(), 1);
    }

    #[test]
    fn with_chunking_a_refusal_means_the_message_is_never_sent() {
        let mut steps = sign_in(&["PIPELINING", "CHUNKING"]);
        steps.push(expect_all(
            &[&mail(), &rcpt(BOB), &rcpt(CAROL)],
            &format!("{OK}{UNKNOWN}{OK}"),
        ));
        steps.push(expect("RSET", OK));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains(BOB), "{error}");
        session.quit();
        let seen = server.finish();
        assert!(seen.bodies.is_empty());
        assert!(!seen.commands.iter().any(|line| line.starts_with("BDAT")));
    }

    #[test]
    fn a_pipelined_data_the_server_refused_is_reset() {
        let mut steps = sign_in(&["PIPELINING"]);
        steps.push(expect_all(
            &[&mail(), &rcpt(BOB), "DATA"],
            &format!("{OK}{UNKNOWN}503 5.5.1 No valid recipients\r\n"),
        ));
        steps.push(expect("RSET", OK));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        session.quit();
        assert!(server.finish().bodies.is_empty());
    }

    #[test]
    fn a_data_the_server_accepted_despite_a_refusal_is_dropped_by_hanging_up() {
        let mut steps = sign_in(&["PIPELINING"]);
        steps.push(expect_all(
            &[&mail(), &rcpt(BOB), &rcpt(CAROL), "DATA"],
            &format!("{OK}{OK}{UNKNOWN}{GO_AHEAD}"),
        ));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains(CAROL), "{error}");
        assert!(!error.message.contains(BOB), "{error}");
        // `DATA` cannot be taken back; the connection is gone, and with it
        // the message that was never sent.
        let again = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(again.kind, RemoteErrorKind::Deferred);
        let seen = server.finish();
        assert!(seen.bodies.is_empty());
        assert!(
            !seen
                .commands
                .iter()
                .any(|line| line == "RSET" || line == "QUIT")
        );
    }

    const TOO_MANY: &str = "452 4.5.3 Too many recipients\r\n";

    #[test]
    fn recipients_refused_for_their_number_show_the_servers_limit() {
        let dave = "dave@example.net";
        for refusal in [
            TOO_MANY,
            "452 Too many recipients\r\n",
            "552 Too many recipients\r\n",
        ] {
            let mut steps = sign_in(&["PIPELINING", "CHUNKING"]);
            steps.push(expect_all(
                &[&mail(), &rcpt(BOB), &rcpt(CAROL), &rcpt(dave)],
                &format!("{OK}{OK}{OK}{refusal}"),
            ));
            steps.push(expect("RSET", OK));
            steps.push(quit());
            let (server, mut session) = session(steps);
            assert_eq!(session.features().max_recipients, None);
            let error = session
                .send(&envelope(&[BOB, CAROL, dave]), MESSAGE)
                .unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Deferred, "{refusal}");
            assert_eq!(session.features().max_recipients, Some(2), "{refusal}");
            assert!(server.finish().bodies.is_empty());
        }
    }

    #[test]
    fn other_refusals_show_no_limit_on_recipients() {
        let greylisted = "451 4.7.1 Greylisted\r\n";
        for (bob, carol) in [
            // Not even one is taken: smaller groups would not help.
            (TOO_MANY, TOO_MANY),
            // The server took one after it refused one.
            (TOO_MANY, OK),
            (OK, greylisted),
            (OK, "452 4.2.2 Mailbox full\r\n"),
        ] {
            let mut steps = sign_in(&[]);
            steps.push(expect(&mail(), OK));
            steps.push(expect(&rcpt(BOB), bob));
            steps.push(expect(&rcpt(CAROL), carol));
            steps.push(expect("RSET", OK));
            steps.push(quit());
            let (server, mut session) = session(steps);
            session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap_err();
            assert_eq!(session.features().max_recipients, None, "{bob}{carol}");
            session.quit();
            server.finish();
        }
    }

    #[test]
    fn temporary_refusals_are_deferred_and_end_the_session() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(
            &rcpt(BOB),
            "451 4.7.1 Greylisted, try again later\r\n",
        ));
        steps.push(expect("RSET", OK));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("Greylisted"), "{error}");
        let again = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert!(again.message.contains("closed"), "{again}");
        server.finish();
    }

    #[test]
    fn a_refused_sender_is_a_protocol_error_and_the_session_goes_on() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), "550 Sender not allowed\r\n"));
        steps.push(expect("RSET", OK));
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("sender"), "{error}");
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_wants_authentication_is_a_rejection() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&[])),
            expect(&mail(), "530 5.7.0 Authentication required\r\n"),
            expect("RSET", OK),
            quit(),
        ];
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        server.finish();
    }
}

mod failures {
    use super::*;

    fn transaction_up_to_the_end() -> Vec<Step> {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps
    }

    #[test]
    fn a_temporary_refusal_of_the_message_is_deferred() {
        let mut steps = transaction_up_to_the_end();
        steps.push(data("451 4.3.0 Local error in processing\r\n"));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("451 4.3.0"), "{error}");
        server.finish();
    }

    #[test]
    fn a_policy_refusal_of_the_message_is_denied_and_the_session_goes_on() {
        let mut steps = transaction_up_to_the_end();
        steps.push(data("554 5.7.1 Message rejected as spam\r\n"));
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Denied);
        assert!(error.message.contains("spam"), "{error}");
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_421_at_any_step_is_deferred_and_the_server_gets_no_more_commands() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), "421 4.3.2 Service shutting down\r\n"));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("421"), "{error}");
        drop(session);
        assert_eq!(server.finish().commands.len(), 3);

        // In answer to the whole message it still is an answer: the server
        // did not take it.
        let mut steps = transaction_up_to_the_end();
        steps.push(data("421 4.3.2 Service shutting down\r\n"));
        let (server, mut session) = self::session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        drop(session);
        assert_eq!(server.finish().bodies.len(), 1);
    }

    #[test]
    fn a_connection_lost_before_the_message_was_whole_is_deferred() {
        let before_data = |extensions: &[&str]| {
            let mut steps = sign_in(extensions);
            steps.push(expect(&mail(), OK));
            steps.push(expect(&rcpt(BOB), OK));
            steps
        };
        let mut at_sender = sign_in(&[]);
        at_sender.push(expect(&mail(), ""));
        let mut at_data = before_data(&[]);
        at_data.push(expect("DATA", ""));
        // The server has the first chunk of three, and hangs up in place of
        // the reply to it.
        let mut at_chunk = before_data(&["CHUNKING"]);
        at_chunk.push(bdat(""));
        let mut pipelined = sign_in(&["PIPELINING"]);
        pipelined.push(expect_all(
            &[&mail(), &rcpt(BOB), "DATA"],
            &format!("{OK}{OK}"),
        ));
        let long = b"0123456789abcde\r\n".repeat(CHUNK_SIZE * 5 / 2 / 17);
        for (mut steps, message) in [
            (at_sender, MESSAGE),
            (at_data, MESSAGE),
            (at_chunk, long.as_slice()),
            (pipelined, MESSAGE),
        ] {
            steps.push(Step::Hangup);
            let (server, mut session) = session(steps);
            let error = session.send(&envelope(&[BOB]), message).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");
            let again = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
            assert_eq!(again.kind, RemoteErrorKind::Deferred);
            server.finish();
        }
    }

    #[test]
    fn a_connection_lost_after_the_whole_message_is_unreachable() {
        let mut with_data = transaction_up_to_the_end();
        with_data.push(data(""));
        let mut with_chunk = sign_in(&["CHUNKING"]);
        with_chunk.push(expect(&mail(), OK));
        with_chunk.push(expect(&rcpt(BOB), OK));
        with_chunk.push(bdat(""));
        for mut steps in [with_data, with_chunk] {
            steps.push(Step::Hangup);
            let (server, mut session) = session(steps);
            let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
            assert_eq!(server.finish().bodies.len(), 1);
        }
    }

    #[test]
    fn nonsense_instead_of_a_reply_ends_the_session() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), "this is not SMTP\r\n"));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        let again = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(again.kind, RemoteErrorKind::Deferred);
        server.finish();
    }

    #[test]
    fn a_server_that_goes_quiet_times_out() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), ""));
        let (server, submitter, endpoint) = serve(steps);
        let submitter = submitter.with_timeouts(Duration::from_secs(5), Duration::from_millis(300));
        let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("timed out"), "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn another_thread_can_end_a_session_that_waits_for_the_server() {
        let (ready, waiting) = mpsc::channel();
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), ""));
        // The client is blocked in its read by the time this arrives.
        steps.push(Step::Pause(Duration::from_millis(150)));
        steps.push(Step::Notify(ready));
        let (server, mut session) = session(steps);
        let interrupter = session.interrupter().unwrap();
        let waker = std::thread::spawn(move || {
            waiting.recv().unwrap();
            interrupter.interrupt();
        });
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        waker.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert!(error.message.contains("interrupted"), "{error}");
        // Later calls fail at once, not after a timeout.
        let again = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(again.kind, RemoteErrorKind::Deferred);
        drop(session);
        server.finish();
    }
}

mod delivery_status {
    use super::*;

    fn request(notify: DsnNotify) -> DsnRequest {
        DsnRequest {
            notify,
            ret: Some(DsnReturn::Headers),
            envelope_id: Some("id=1".to_owned()),
        }
    }

    #[test]
    fn a_request_becomes_ret_envid_notify_and_orcpt() {
        let all = DsnNotify::On {
            success: true,
            failure: true,
            delay: true,
        };
        let mut steps = sign_in(&["DSN"]);
        steps.push(expect(&format!("{} RET=HDRS ENVID=id+3D1", mail()), OK));
        steps.push(expect(
            &format!(
                "{} NOTIFY=SUCCESS,FAILURE,DELAY ORCPT=rfc822;{BOB}",
                rcpt(BOB)
            ),
            OK,
        ));
        steps.push(expect(
            &format!(
                "{} NOTIFY=SUCCESS,FAILURE,DELAY ORCPT=rfc822;carol+2Btag@example.net",
                rcpt("carol+tag@example.net")
            ),
            OK,
        ));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        assert!(session.features().dsn);
        let envelope = envelope(&[BOB, "carol+tag@example.net"]).with_dsn(request(all));
        session.send(&envelope, MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn never_asks_for_no_report_and_names_no_original_recipient() {
        let mut steps = sign_in(&["DSN"]);
        steps.push(expect(&format!("{} RET=HDRS ENVID=id+3D1", mail()), OK));
        steps.push(expect(&format!("{} NOTIFY=NEVER", rcpt(BOB)), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        let envelope = envelope(&[BOB]).with_dsn(request(DsnNotify::Never));
        session.send(&envelope, MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_without_dsn_is_refused_before_any_command_and_stays_usable() {
        let mut steps = sign_in(&[]);
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        assert!(!session.features().dsn);
        let asking = envelope(&[BOB]).with_dsn(request(DsnNotify::Never));
        let error = session.send(&asking, MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies.len(), 1);
    }
}

mod require_tls {
    use super::*;

    #[test]
    fn the_parameter_goes_on_mail_when_the_server_offers_it_over_tls() {
        let mut steps = sign_in(&["REQUIRETLS"]);
        steps.push(expect(&format!("{} REQUIRETLS", mail()), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        assert!(session.features().require_tls);
        let envelope = envelope(&[BOB]).with_require_tls();
        session.send(&envelope, MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_does_not_offer_it_never_gets_the_message() {
        let mut steps = sign_in(&[]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        assert!(!session.features().require_tls);
        let error = session
            .send(&envelope(&[BOB]).with_require_tls(), MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("REQUIRETLS"), "{error}");
        session.quit();
        // Only the sign-in and the goodbye: nothing about the message.
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn a_connection_in_the_clear_is_refused_even_if_the_server_claims_the_extension() {
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH PLAIN", "REQUIRETLS"])),
            expect(&plain_command(), "235 2.7.0 ok\r\n"),
            quit(),
        ];
        let (server, submitter, endpoint) = serve_with(Security::Plain, GREETING, |_| steps);
        let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
        let error = session
            .send(&envelope(&[BOB]).with_require_tls(), MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("not encrypted"), "{error}");
        session.quit();
        assert_eq!(server.finish().commands.len(), 3);
    }
}

mod future_release {
    use fluxmail_engine::FutureRelease;

    use super::*;

    const OFFER: &str = "FUTURERELEASE 604800 2030-01-02T03:04:05Z";
    /// 2030-01-01T00:30:00Z.
    const AT: i64 = 1_893_457_800;

    #[test]
    fn holduntil_goes_on_mail_and_the_advertised_limits_are_reported() {
        let mut steps = sign_in(&[OFFER]);
        steps.push(expect(
            &format!("{} HOLDUNTIL=2030-01-01T00:30:00Z", mail()),
            OK,
        ));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        assert_eq!(
            session.features().future_release,
            Some(FutureRelease {
                max_interval: 604_800,
                max_until: 1_893_553_445,
            })
        );
        session
            .send(&envelope(&[BOB]).with_hold_until(AT), MESSAGE)
            .unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_does_not_offer_it_never_gets_the_message() {
        let mut steps = sign_in(&[]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        assert_eq!(session.features().future_release, None);
        let error = session
            .send(&envelope(&[BOB]).with_hold_until(AT), MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("FUTURERELEASE"), "{error}");
        session.quit();
        // Only the sign-in and the goodbye: nothing about the message.
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn a_time_past_the_latest_the_server_holds_is_refused_before_any_command() {
        let mut steps = sign_in(&[OFFER]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session
            .send(&envelope(&[BOB]).with_hold_until(1_893_553_446), MESSAGE)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("2030-01-02T03:04:05Z"), "{error}");
        session.quit();
        assert_eq!(server.finish().commands.len(), 3);
    }
}

mod international {
    use super::*;

    #[test]
    fn a_server_without_smtputf8_gets_the_domain_as_punycode() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect("RCPT TO:<bob@xn--bcher-kva.example>", OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data(QUEUED));
        let (server, mut session) = session(steps);
        session
            .send(&envelope(&["bob@b\u{fc}cher.example"]), MESSAGE)
            .unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_non_ascii_local_part_is_refused_naming_the_address_and_nothing_is_sent() {
        let mut steps = sign_in(&[]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        let address = "j\u{fc}rgen@b\u{fc}cher.example";
        let error = session.send(&envelope(&[address]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains(address), "{error}");
        session.quit();
        assert_eq!(server.finish().commands.len(), 3);
    }
}

mod enhanced_status_codes {
    use super::*;

    /// The error for a transaction whose `MAIL` (or else first `RCPT`) is
    /// answered with `reply`. Whatever the server was told after it is
    /// scripted: a reset, and a goodbye.
    fn refused(at_mail: bool, reply: &str) -> RemoteError {
        let mut steps = sign_in(&[]);
        if at_mail {
            steps.push(expect(&mail(), reply));
        } else {
            steps.push(expect(&mail(), OK));
            steps.push(expect(&rcpt(BOB), reply));
        }
        steps.push(expect("RSET", OK));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        session.quit();
        server.finish();
        error
    }

    #[test]
    fn a_refused_recipient_is_classified_by_its_enhanced_code() {
        use RemoteErrorKind::{Deferred, Denied, InvalidInput, OverQuota, Protocol};
        let cases = [
            ("550 5.1.1 No such user here\r\n", InvalidInput),
            ("553 5.1.3 Bad address syntax\r\n", InvalidInput),
            ("550 5.7.1 Relay access denied\r\n", Denied),
            ("554 5.7.1 Recipient rejected by policy\r\n", Denied),
            ("451 4.7.1 Greylisted, try later\r\n", Deferred),
            ("450 4.2.1 Mailbox busy\r\n", Deferred),
            ("452 Too many recipients\r\n", Deferred),
            ("552 5.2.2 Mailbox full\r\n", OverQuota),
            ("550 Mailbox unavailable\r\n", Protocol),
        ];
        for (reply, kind) in cases {
            let error = refused(false, reply);
            assert_eq!(error.kind, kind, "{reply:?}: {error}");
            assert!(error.message.contains(BOB), "{reply:?}: {error}");
        }
    }

    #[test]
    fn a_refused_sender_is_classified_by_its_enhanced_code() {
        use RemoteErrorKind::{Deferred, Denied, InvalidInput, Protocol, Rejected};
        let cases = [
            ("553 5.1.8 Bad sender system address\r\n", InvalidInput),
            ("550 5.7.1 Sender not allowed for this login\r\n", Denied),
            ("530 5.7.0 Authentication required\r\n", Rejected),
            ("451 4.3.0 Try again later\r\n", Deferred),
            ("550 Sender not allowed\r\n", Protocol),
        ];
        for (reply, kind) in cases {
            let error = refused(true, reply);
            assert_eq!(error.kind, kind, "{reply:?}: {error}");
            assert!(error.message.contains("sender"), "{reply:?}: {error}");
        }
    }

    #[test]
    fn a_wrong_address_at_the_message_itself_is_only_a_refusal() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data("550 5.1.1 Unknown recipient after all\r\n"));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        drop(session);
        server.finish();
    }

    #[test]
    fn a_policy_refusal_about_the_login_at_the_message_is_a_rejection() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data("554 5.7.9 Authentication mechanism is too weak\r\n"));
        steps.push(quit());
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        session.quit();
        server.finish();
    }
}

mod connecting {
    use super::*;

    #[test]
    fn a_closed_port_is_unreachable() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        for security in [Security::Tls, Security::StartTls] {
            let error = SmtpSubmitter::new(Network::new())
                .connect(
                    &Endpoint {
                        host: "127.0.0.1".to_owned(),
                        port,
                        security,
                    },
                    &password_login(),
                )
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        }
    }

    #[test]
    fn a_server_that_never_greets_times_out() {
        // Connections complete in the kernel's backlog; nobody accepts them.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let submitter = SmtpSubmitter::new(Network::new())
            .with_timeouts(Duration::from_secs(5), Duration::from_millis(300));
        for security in [Security::Tls, Security::StartTls] {
            let error = submitter
                .connect(
                    &Endpoint {
                        host: "127.0.0.1".to_owned(),
                        port,
                        security,
                    },
                    &password_login(),
                )
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
            assert!(error.message.contains("timed out"), "{error}");
        }
    }

    #[test]
    fn a_certificate_for_another_name_is_refused() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        let error = SmtpSubmitter::new(network)
            .connect(
                &Endpoint {
                    host: "127.0.0.1".to_owned(),
                    port: server.port(),
                    security: Security::Tls,
                },
                &password_login(),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
        assert!(error.message.contains("SHA-256"), "{error}");
    }

    #[test]
    fn plain_text_signs_in_without_ever_starting_tls() {
        // The server offers STARTTLS; a connection the person configured
        // as plain text does not use it.
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["STARTTLS", "AUTH PLAIN LOGIN"])),
            expect(&plain_command(), "235 2.7.0 ok\r\n"),
            quit(),
        ];
        let (server, submitter, endpoint) = serve_with(Security::Plain, GREETING, |_| steps);
        let mut session = submitter.connect(&endpoint, &password_login()).unwrap();
        session.quit();
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn plain_text_prefers_the_mechanism_that_keeps_the_password_off_the_wire() {
        // RFC 2195's example.
        let steps = vec![
            expect(EHLO, &ehlo_reply(&["AUTH PLAIN CRAM-MD5"])),
            expect(
                "AUTH CRAM-MD5",
                &format!(
                    "334 {}\r\n",
                    b64("<1896.697170952@postoffice.reston.mci.net>")
                ),
            ),
            expect(
                &b64("tim b913a602c7eda7a495b4e6e7334d3890"),
                "235 2.7.0 ok\r\n",
            ),
            quit(),
        ];
        let (server, submitter, endpoint) = serve_with(Security::Plain, GREETING, |_| steps);
        let login = Login {
            username: "tim",
            credential: Credential::Password("tanstaaftanstaaf"),
        };
        let mut session = submitter.connect(&endpoint, &login).unwrap();
        session.quit();
        let seen = server.finish();
        assert!(seen.commands.iter().all(|line| !line.contains("PLAIN")));
    }

    #[test]
    fn plain_text_never_carries_a_token_or_a_certificate() {
        for credential in [
            Credential::Bearer(TOKEN),
            Credential::ClientCertificate(ClientCertificate {
                certificates: b"",
                private_key: "",
            }),
        ] {
            // Refused before a connection is made: port 1 has no listener.
            let error = SmtpSubmitter::new(Network::new())
                .connect(
                    &endpoint(1, Security::Plain),
                    &Login {
                        username: USER,
                        credential,
                    },
                )
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        }
    }

    #[test]
    fn a_client_certificate_is_presented_and_named_by_external() {
        let (client_der, client_key) = client_identity();
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let server = FakeServer::start(
            Transport::ImplicitTls(config.clone()),
            GREETING,
            vec![
                expect(EHLO, &ehlo_reply(&["AUTH PLAIN EXTERNAL"])),
                expect("AUTH EXTERNAL =", "235 2.7.0 ok\r\n"),
                quit(),
            ],
        );
        let network = Network::new();
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: "localhost".to_owned(),
                port: server.port(),
                sha256: fluxmail_net::sha256(&der),
            }],
            ..NetworkConfig::default()
        });
        let submitter = SmtpSubmitter::new(network.clone());
        let mut session = submitter
            .connect(
                &endpoint(server.port(), Security::Tls),
                &Login {
                    username: "",
                    credential: Credential::ClientCertificate(ClientCertificate {
                        certificates: &client_der,
                        private_key: &client_key,
                    }),
                },
            )
            .unwrap();
        session.quit();
        server.finish();

        // Without one the server ends the handshake.
        let server = FakeServer::start(Transport::ImplicitTls(config), GREETING, vec![]);
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: "localhost".to_owned(),
                port: server.port(),
                sha256: fluxmail_net::sha256(&der),
            }],
            ..NetworkConfig::default()
        });
        let error = submitter
            .connect(&endpoint(server.port(), Security::Tls), &password_login())
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn a_certificate_the_server_does_not_take_by_external_is_a_protocol_error() {
        let (client_der, client_key) = client_identity();
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            GREETING,
            vec![expect(EHLO, &ehlo_reply(&["AUTH PLAIN LOGIN"]))],
        );
        let network = Network::new();
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: "localhost".to_owned(),
                port: server.port(),
                sha256: fluxmail_net::sha256(&der),
            }],
            ..NetworkConfig::default()
        });
        let error = SmtpSubmitter::new(network)
            .connect(
                &endpoint(server.port(), Security::Tls),
                &Login {
                    username: "",
                    credential: Credential::ClientCertificate(ClientCertificate {
                        certificates: &client_der,
                        private_key: &client_key,
                    }),
                },
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("client certificate"), "{error}");
        assert_eq!(server.finish().commands, [EHLO]);
    }
}

mod binary_mime {
    use super::*;

    const BINARY: &[u8] = b"Subject: x\r\n\r\na\0b\nc\rd\r\n";

    #[test]
    fn a_message_with_a_nul_goes_as_binarymime_in_chunks() {
        let mut steps = sign_in(&["CHUNKING", "BINARYMIME"]);
        steps.push(expect(&format!("{} BODY=BINARYMIME", mail()), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(bdat(QUEUED));
        let (server, mut session) = session(steps);
        assert!(session.features().binary_mime);
        session.send(&envelope(&[BOB]), BINARY).unwrap();
        drop(session);
        let seen = server.finish();
        assert_eq!(seen.bodies, [BINARY.to_vec()]);
        let last = format!("BDAT {} LAST", BINARY.len());
        assert!(seen.commands.contains(&last), "{:?}", seen.commands);
    }

    #[test]
    fn without_binarymime_and_chunking_a_nul_is_refused_before_a_byte_is_sent() {
        for offered in [
            &["CHUNKING", "8BITMIME"][..],
            &["BINARYMIME", "8BITMIME"][..],
        ] {
            let mut steps = sign_in(offered);
            steps.push(quit());
            let (server, mut session) = session(steps);
            assert!(!session.features().binary_mime, "{offered:?}");
            let error = session.send(&envelope(&[BOB]), BINARY).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{offered:?}");
            assert!(error.message.contains("BINARYMIME"), "{error}");
            session.quit();
            // The sign-in and the goodbye, and nothing about the message.
            assert_eq!(server.finish().commands.len(), 3, "{offered:?}");
        }
    }

    #[test]
    fn eight_bit_text_keeps_to_8bitmime_unless_that_is_not_offered() {
        let message = "Subject: plain\r\n\r\nna\u{ef}ve\r\n".as_bytes();
        for (offered, parameter) in [
            (&["CHUNKING", "8BITMIME", "BINARYMIME"][..], "BODY=8BITMIME"),
            (&["CHUNKING", "BINARYMIME"][..], "BODY=BINARYMIME"),
        ] {
            let mut steps = sign_in(offered);
            steps.push(expect(&format!("{} {parameter}", mail()), OK));
            steps.push(expect(&rcpt(BOB), OK));
            steps.push(bdat(QUEUED));
            let (server, mut session) = session(steps);
            session.send(&envelope(&[BOB]), message).unwrap();
            drop(session);
            assert_eq!(server.finish().bodies, [message.to_vec()], "{offered:?}");
        }
    }

    #[test]
    fn an_over_long_line_is_binary_only_where_binarymime_is_offered() {
        let mut message = b"Subject: x\r\n\r\n".to_vec();
        message.extend(std::iter::repeat_n(b'x', 1200));
        message.extend_from_slice(b"\r\n");
        for (offered, parameter) in [
            (&["CHUNKING", "BINARYMIME"][..], " BODY=BINARYMIME"),
            (&["CHUNKING"][..], ""),
        ] {
            let mut steps = sign_in(offered);
            steps.push(expect(&format!("{}{parameter}", mail()), OK));
            steps.push(expect(&rcpt(BOB), OK));
            steps.push(bdat(QUEUED));
            let (server, mut session) = session(steps);
            session.send(&envelope(&[BOB]), &message).unwrap();
            drop(session);
            assert_eq!(server.finish().bodies, [message.clone()], "{offered:?}");
        }
    }
}

mod priority {
    use fluxmail_proto::Priority;

    use super::*;

    #[test]
    fn a_priority_rides_in_mail_from_under_the_servers_policy() {
        for (offered, priority, parameter) in [
            ("MT-PRIORITY", Priority::High, " MT-PRIORITY=4"),
            ("MT-PRIORITY MIXER", Priority::Low, " MT-PRIORITY=-4"),
            ("MT-PRIORITY STANAG4406", Priority::High, " MT-PRIORITY=2"),
            ("MT-PRIORITY NSEP", Priority::Low, " MT-PRIORITY=-2"),
        ] {
            let mut steps = sign_in(&["PIPELINING", offered]);
            steps.push(expect_all(
                &[&format!("{}{parameter}", mail()), &rcpt(BOB), "DATA"],
                &format!("{OK}{OK}{GO_AHEAD}"),
            ));
            steps.push(data(QUEUED));
            let (server, mut session) = session(steps);
            assert!(session.features().priority, "{offered}");
            session
                .send(&envelope(&[BOB]).with_priority(priority), MESSAGE)
                .unwrap();
            drop(session);
            server.finish();
        }
    }

    #[test]
    fn no_priority_goes_where_it_is_not_offered_not_asked_or_not_claimable() {
        for (offered, priority) in [
            (&[][..], Some(Priority::High)),
            (&["MT-PRIORITY"][..], None),
            (&["MT-PRIORITY SOMETHING-NEW"][..], Some(Priority::High)),
            // NS/EP is for emergencies: an ordinary high priority stays home.
            (&["MT-PRIORITY NSEP"][..], Some(Priority::High)),
        ] {
            let mut steps = sign_in(offered);
            steps.extend(data_transaction(&[BOB]));
            let (server, mut session) = session(steps);
            let mut envelope = envelope(&[BOB]);
            envelope.priority = priority;
            session.send(&envelope, MESSAGE).unwrap();
            drop(session);
            let seen = server.finish();
            assert!(
                !seen
                    .commands
                    .iter()
                    .any(|line| line.contains("MT-PRIORITY=")),
                "{offered:?}: {:?}",
                seen.commands
            );
        }
    }
}

mod limits {
    use super::*;

    #[test]
    fn the_servers_limits_are_reported_and_a_message_over_them_is_refused_unsent() {
        let mut steps = sign_in(&["LIMITS RCPTMAX=2 MAILMAX=7 RCPTDOMAINMAX=1"]);
        steps.push(quit());
        let (server, mut session) = session(steps);
        let features = session.features();
        assert_eq!(features.max_recipients, Some(2));
        assert_eq!(features.max_transactions, Some(7));
        assert_eq!(features.max_recipient_domains, Some(1));

        // Three recipients, and two domains in two of them.
        let to = [BOB, CAROL, "dave@example.org"];
        assert_eq!(features.group_len(&to.map(str::to_owned)), 2);
        let error = session.send(&envelope(&to), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
        assert!(error.message.contains("RCPTMAX 2"), "{error}");
        let mixed = session
            .send(&envelope(&[BOB, "dave@example.org"]), MESSAGE)
            .unwrap_err();
        assert_eq!(mixed.kind, RemoteErrorKind::Unsupported);
        session.quit();
        assert_eq!(server.finish().commands.len(), 3);
    }

    #[test]
    fn a_group_within_the_limits_goes_through() {
        let mut steps = sign_in(&["LIMITS RCPTMAX=2"]);
        steps.extend(data_transaction(&[BOB, CAROL]));
        let (server, mut session) = session(steps);
        session.send(&envelope(&[BOB, CAROL]), MESSAGE).unwrap();
        drop(session);
        assert_eq!(server.finish().bodies, [MESSAGE.to_vec()]);
    }
}

mod storage_and_policy {
    use super::*;

    #[test]
    fn a_full_mailbox_is_over_quota_and_the_session_goes_on() {
        for refusal in [
            "552 5.2.2 Mailbox full\r\n",
            "452 4.2.2 Over quota\r\n",
            "552 Requested mail action aborted: exceeded storage allocation\r\n",
        ] {
            let mut steps = sign_in(&[]);
            steps.push(expect(&mail(), OK));
            steps.push(expect(&rcpt(BOB), refusal));
            steps.push(expect("RSET", OK));
            steps.extend(data_transaction(&[CAROL]));
            let (server, mut session) = session(steps);
            let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::OverQuota, "{refusal}");
            assert!(error.message.contains(BOB), "{error}");
            session.send(&envelope(&[CAROL]), MESSAGE).unwrap();
            drop(session);
            server.finish();
        }
    }

    #[test]
    fn storage_gone_at_the_end_of_the_message_is_over_quota() {
        let mut steps = sign_in(&[]);
        steps.push(expect(&mail(), OK));
        steps.push(expect(&rcpt(BOB), OK));
        steps.push(expect("DATA", GO_AHEAD));
        steps.push(data("452 4.3.1 Insufficient system storage\r\n"));
        steps.extend(data_transaction(&[BOB]));
        let (server, mut session) = session(steps);
        let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::OverQuota);
        session.send(&envelope(&[BOB]), MESSAGE).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_policy_refusal_of_the_sender_or_a_recipient_is_denied() {
        for (steps, expected) in [
            (
                vec![expect(&mail(), "553 5.7.1 Sender not owned by user\r\n")],
                "sender",
            ),
            (
                vec![
                    expect(&mail(), OK),
                    expect(&rcpt(BOB), "550 5.7.1 Relaying denied\r\n"),
                ],
                BOB,
            ),
        ] {
            let mut script = sign_in(&[]);
            script.extend(steps);
            script.push(expect("RSET", OK));
            script.push(quit());
            let (server, mut session) = session(script);
            let error = session.send(&envelope(&[BOB]), MESSAGE).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Denied, "{error}");
            assert!(error.message.contains(expected), "{error}");
            session.quit();
            server.finish();
        }
    }
}
