//! The client against a scripted server: every command, strings both ways,
//! the refusals a server can give and the ways a connection can end.

use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    ClientCertificate, Credential, Login, RemoteError, RemoteErrorKind, SieveConnector,
    SieveSession, sasl,
};
use fluxmail_net::{Network, NetworkConfig, Pin};
use fluxmail_proto::{Endpoint, OAuthSasl, Security};

use crate::ManageSieveConnector;
use crate::fake::{
    FakeServer, Step, Transport, client_identity, expect, expect_bytes, self_signed,
    self_signed_server, self_signed_server_asking_for,
};

const USER: &str = "ada@example.com";

/// Non-ASCII text and CRLF line breaks: what a literal exists for.
const SCRIPT: &str = "require [\"fileinto\"];\r\n# Grüße 日本語\r\nif header :contains \"subject\" \"Ünï\" {\r\n  fileinto \"Ünï\";\r\n}\r\n";

/// The capability response of a server: its SASL mechanisms, whether it
/// offers `STARTTLS`, whether it implements RFC 5804 (`VERSION`).
fn caps(sasl: &str, starttls: bool, version: bool) -> String {
    let mut text = String::from("\"IMPLEMENTATION\" \"Fake ManageSieved\"\r\n");
    text.push_str(&format!("\"SASL\" \"{sasl}\"\r\n"));
    text.push_str("\"SIEVE\" \"fileinto vacation\"\r\n");
    if starttls {
        text.push_str("\"STARTTLS\"\r\n");
    }
    if version {
        text.push_str("\"VERSION\" \"1.0\"\r\n");
    }
    text.push_str("OK \"Ready.\"\r\n");
    text
}

fn modern() -> String {
    caps("PLAIN", false, true)
}

fn legacy() -> String {
    caps("PLAIN", false, false)
}

/// A string as a server sends it when it must: a literal.
fn literal(text: &str) -> String {
    format!("{{{}}}\r\n{text}", text.len())
}

/// A string as a client sends it when it must: a non-synchronizing literal.
fn client_literal(text: &str) -> String {
    format!("{{{}+}}\r\n{text}", text.len())
}

fn endpoint(host: &str, port: u16, security: Security) -> Endpoint {
    Endpoint {
        host: host.to_owned(),
        port,
        security,
    }
}

fn password() -> Login<'static> {
    Login {
        username: USER,
        credential: Credential::Password("hunter2"),
    }
}

fn bearer() -> Login<'static> {
    Login {
        username: USER,
        credential: Credential::Bearer("ya29.token"),
    }
}

fn auth(mechanism: &str, initial: &[u8]) -> String {
    format!(
        "AUTHENTICATE \"{mechanism}\" \"{}\"",
        STANDARD.encode(initial)
    )
}

fn plain_auth() -> String {
    auth("PLAIN", &sasl::plain("", USER, "hunter2"))
}

/// A network that trusts nothing but the certificate `der` of the server on
/// `localhost:port`.
fn pinned(der: &[u8], port: u16) -> Network {
    let network = Network::new();
    network.configure(NetworkConfig {
        pins: vec![Pin {
            host: "localhost".to_owned(),
            port,
            sha256: fluxmail_net::sha256(der),
        }],
        ..NetworkConfig::default()
    });
    network
}

fn connect(
    network: Network,
    port: u16,
    security: Security,
    login: &Login<'_>,
) -> Result<Box<dyn SieveSession>, RemoteError> {
    ManageSieveConnector::new(network).connect(&endpoint("localhost", port, security), login)
}

fn connect_error(
    network: Network,
    port: u16,
    security: Security,
    login: &Login<'_>,
) -> RemoteError {
    connect(network, port, security, login).err().unwrap()
}

/// A signed-in session over TLS to a server that follows `steps` after the
/// sign-in and announces `capabilities`.
fn session_with(
    capabilities: &str,
    steps: Vec<Step>,
    io_timeout: Duration,
) -> (FakeServer, Box<dyn SieveSession>) {
    let (network, config) = self_signed("localhost");
    let mut script = vec![
        expect(&plain_auth(), "OK\r\n"),
        expect("CAPABILITY", capabilities),
    ];
    script.extend(steps);
    let server = FakeServer::start(Transport::ImplicitTls(config), capabilities, script);
    let session = ManageSieveConnector::new(network)
        .with_timeouts(Duration::from_secs(5), io_timeout)
        .connect(
            &endpoint("localhost", server.port(), Security::Tls),
            &password(),
        )
        .unwrap();
    (server, session)
}

fn session(capabilities: &str, steps: Vec<Step>) -> (FakeServer, Box<dyn SieveSession>) {
    session_with(capabilities, steps, Duration::from_secs(10))
}

/// What the client sent after signing in.
fn after_sign_in(mut received: Vec<String>) -> Vec<String> {
    received.split_off(2)
}

fn protocol_error(error: &RemoteError) -> &str {
    assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
    &error.message
}

mod connecting {
    use super::*;

    /// The sign-in is a response of its own: what the greeting before it cost
    /// does not count against it.
    #[test]
    fn a_large_greeting_leaves_the_sign_in_its_whole_size_limit() {
        let greeting = format!(
            "\"IMPLEMENTATION\" {}\r\n{}",
            literal(&"a".repeat(16 * 1024 * 1024)),
            modern()
        );
        let signed_in = format!("OK {}\r\n", literal(&"b".repeat(2 * 1024 * 1024)));
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &greeting,
            vec![
                expect(&plain_auth(), &signed_in),
                expect("CAPABILITY", &modern()),
            ],
        );
        let session = connect(network, server.port(), Security::Tls, &password()).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn signs_in_with_plain_over_implicit_tls() {
        let (server, session) = session(&modern(), vec![]);
        drop(session);
        assert_eq!(server.finish(), [plain_auth(), "CAPABILITY".to_owned()]);
    }

    #[test]
    fn upgrades_with_starttls_and_forgets_the_first_capabilities() {
        let (network, config) = self_signed("localhost");
        // Before the upgrade the server offers no SASL mechanism at all.
        let server = FakeServer::start(
            Transport::StartTls(config),
            &caps("", true, true),
            vec![
                expect("STARTTLS", "OK \"Begin TLS negotiation now.\"\r\n"),
                Step::Upgrade,
                Step::Send(modern()),
                expect(&plain_auth(), "OK\r\n"),
                expect("CAPABILITY", &modern()),
            ],
        );
        let session = connect(network, server.port(), Security::StartTls, &password()).unwrap();
        drop(session);
        let plain = plain_auth();
        assert_eq!(
            server.finish(),
            ["STARTTLS", plain.as_str(), "CAPABILITY"].map(str::to_owned)
        );
    }

    #[test]
    fn refuses_to_sign_in_without_starttls() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::StartTls(config),
            &caps("PLAIN", false, true),
            vec![],
        );
        let error = connect_error(network, server.port(), Security::StartTls, &password());
        assert!(protocol_error(&error).contains("STARTTLS"), "{error}");
        assert!(server.finish().is_empty());
    }

    #[test]
    fn a_refused_starttls_is_a_protocol_error() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::StartTls(config),
            &caps("", true, true),
            vec![expect("STARTTLS", "NO \"TLS is not available\"\r\n")],
        );
        let error = connect_error(network, server.port(), Security::StartTls, &password());
        assert!(
            protocol_error(&error).contains("TLS is not available"),
            "{error}"
        );
        assert_eq!(server.finish(), ["STARTTLS"]);
    }

    #[test]
    fn bytes_sent_ahead_of_the_tls_handshake_are_refused() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::StartTls(config),
            &caps("", true, true),
            vec![expect(
                "STARTTLS",
                "OK \"Begin TLS negotiation now.\"\r\n\"IMPLEMENTATION\" \"injected\"\r\n",
            )],
        );
        let error = connect_error(network, server.port(), Security::StartTls, &password());
        assert!(
            protocol_error(&error).contains("ahead of the TLS handshake"),
            "{error}"
        );
        assert_eq!(server.finish(), ["STARTTLS"]);
    }

    #[test]
    fn oauth_tokens_use_oauthbearer_when_the_server_offers_it() {
        let (network, config) = self_signed("localhost");
        let capabilities = caps("PLAIN OAUTHBEARER XOAUTH2", false, true);
        let bound = FakeServer::bind();
        let expected = auth(
            "OAUTHBEARER",
            &sasl::oauthbearer(USER, "localhost", bound.port(), "ya29.token"),
        );
        let server = bound.serve(
            Transport::ImplicitTls(config),
            &capabilities,
            vec![
                expect(&expected, "OK\r\n"),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let session = connect(network, server.port(), Security::Tls, &bearer()).unwrap();
        drop(session);
        assert_eq!(server.finish(), [expected, "CAPABILITY".to_owned()]);
    }

    #[test]
    fn a_provider_that_names_its_mechanism_overrides_the_usual_order() {
        let named = |sasl| Login {
            username: USER,
            credential: Credential::OAuth {
                token: "ya29.token",
                sasl,
            },
        };
        // OAUTHBEARER is the habit, XOAUTH2 what the provider asks for.
        let (network, config) = self_signed("localhost");
        let capabilities = caps("PLAIN OAUTHBEARER XOAUTH2", false, true);
        let expected = auth("XOAUTH2", &sasl::xoauth2(USER, "ya29.token"));
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &capabilities,
            vec![
                expect(&expected, "OK\r\n"),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let session = connect(
            network,
            server.port(),
            Security::Tls,
            &named(OAuthSasl::XOAuth2),
        );
        drop(session.unwrap());
        assert_eq!(server.finish(), [expected, "CAPABILITY".to_owned()]);

        // The mechanism it names is the only one tried.
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &caps("PLAIN XOAUTH2", false, true),
            vec![],
        );
        let error = connect_error(
            network,
            server.port(),
            Security::Tls,
            &named(OAuthSasl::OAuthBearer),
        );
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.finish();
    }

    #[test]
    fn oauth_tokens_fall_back_to_xoauth2() {
        let (network, config) = self_signed("localhost");
        let capabilities = caps("PLAIN XOAUTH2", false, true);
        let expected = auth("XOAUTH2", &sasl::xoauth2(USER, "ya29.token"));
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &capabilities,
            vec![
                expect(&expected, "OK\r\n"),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let session = connect(network, server.port(), Security::Tls, &bearer()).unwrap();
        drop(session);
        assert_eq!(server.finish(), [expected, "CAPABILITY".to_owned()]);
    }

    #[test]
    fn a_server_without_a_fitting_mechanism_is_a_protocol_error() {
        for (offered, login, missing) in [
            ("PLAIN", bearer(), "an OAuth token"),
            ("XOAUTH2", password(), "a password"),
        ] {
            let (network, config) = self_signed("localhost");
            let server = FakeServer::start(
                Transport::ImplicitTls(config),
                &caps(offered, false, true),
                vec![],
            );
            let error = connect_error(network, server.port(), Security::Tls, &login);
            let message = protocol_error(&error);
            assert!(message.contains(missing), "{error}");
            assert!(message.contains(&format!("offers: {offered}")), "{error}");
            assert!(server.finish().is_empty());
        }
    }

    #[test]
    fn refused_credentials_are_rejected_with_the_servers_words() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &modern(),
            vec![expect(&plain_auth(), "NO \"Authentication failed.\"\r\n")],
        );
        let error = connect_error(network, server.port(), Security::Tls, &password());
        assert_eq!(error.kind, RemoteErrorKind::Rejected, "{error}");
        assert!(error.message.contains("Authentication failed."), "{error}");
        assert_eq!(server.finish(), [plain_auth()]);
    }

    #[test]
    fn auth_refusals_with_codes_are_told_apart() {
        for (reply, kind) in [
            ("NO (TRYLATER) \"Try again\"\r\n", RemoteErrorKind::Deferred),
            (
                "NO (ENCRYPT-NEEDED) \"Use TLS\"\r\n",
                RemoteErrorKind::Protocol,
            ),
            (
                "NO (AUTH-TOO-WEAK) \"Too weak\"\r\n",
                RemoteErrorKind::Protocol,
            ),
            (
                "NO (TRANSITION-NEEDED) \"Transition\"\r\n",
                RemoteErrorKind::Rejected,
            ),
            ("BYE \"Go away\"\r\n", RemoteErrorKind::Unreachable),
        ] {
            let (network, config) = self_signed("localhost");
            let server = FakeServer::start(
                Transport::ImplicitTls(config),
                &modern(),
                vec![expect(&plain_auth(), reply)],
            );
            let error = connect_error(network, server.port(), Security::Tls, &password());
            assert_eq!(error.kind, kind, "{reply}: {error}");
            assert!(
                error.message.contains(reply.split('"').nth(1).unwrap()),
                "{reply}: {error}"
            );
            server.finish();
        }
    }

    #[test]
    fn a_challenge_is_answered_empty_and_ends_in_the_servers_refusal() {
        let (network, config) = self_signed("localhost");
        let capabilities = caps("XOAUTH2", false, true);
        let initial = auth("XOAUTH2", &sasl::xoauth2(USER, "ya29.token"));
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &capabilities,
            vec![
                // The base64 of {"status":"401"}: the way XOAUTH2 servers
                // explain a refusal.
                expect(&initial, "\"eyJzdGF0dXMiOiI0MDEifQ==\"\r\n"),
                expect("\"\"", "NO \"Invalid token\"\r\n"),
            ],
        );
        let error = connect_error(network, server.port(), Security::Tls, &bearer());
        assert_eq!(error.kind, RemoteErrorKind::Rejected, "{error}");
        assert!(error.message.contains("Invalid token"), "{error}");
        assert_eq!(server.finish(), [initial, "\"\"".to_owned()]);
    }

    #[test]
    fn a_second_challenge_cancels_the_exchange() {
        let (network, config) = self_signed("localhost");
        let capabilities = caps("XOAUTH2", false, true);
        let initial = auth("XOAUTH2", &sasl::xoauth2(USER, "ya29.token"));
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &capabilities,
            vec![
                expect(&initial, "\"Zmlyc3Q=\"\r\n"),
                expect("\"\"", "\"c2Vjb25k\"\r\n"),
                expect("\"*\"", "NO \"Cancelled\"\r\n"),
            ],
        );
        let error = connect_error(network, server.port(), Security::Tls, &bearer());
        assert_eq!(error.kind, RemoteErrorKind::Rejected, "{error}");
        server.finish();
    }

    #[test]
    fn a_bye_greeting_is_unreachable_and_with_trylater_deferred() {
        for (greeting, kind) in [
            ("BYE \"Go away\"\r\n", RemoteErrorKind::Unreachable),
            (
                "BYE (TRYLATER) \"Too many connections\"\r\n",
                RemoteErrorKind::Deferred,
            ),
        ] {
            let (network, config) = self_signed("localhost");
            let server = FakeServer::start(Transport::ImplicitTls(config), greeting, vec![]);
            let error = connect_error(network, server.port(), Security::Tls, &password());
            assert_eq!(error.kind, kind, "{error}");
            assert!(
                error.message.contains(greeting.split('"').nth(1).unwrap()),
                "{error}"
            );
        }
    }

    #[test]
    fn a_certificate_nobody_vouches_for_is_refused_with_its_fingerprint_and_accepted_once_pinned() {
        let (der, config) = self_signed_server("localhost");
        let fingerprint = fluxmail_net::hex(&fluxmail_net::sha256(&der));
        let server = FakeServer::start(Transport::ImplicitTls(config.clone()), &modern(), vec![]);
        let error = ManageSieveConnector::new(Network::new())
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &password(),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate, "{error}");
        assert!(error.message.contains(&fingerprint), "{error}");
        // The handshake failed before the server could greet.
        drop(server);

        // The person compares the fingerprint and pins it for this server.
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &modern(),
            vec![
                expect(&plain_auth(), "OK\r\n"),
                expect("CAPABILITY", &modern()),
            ],
        );
        let session = ManageSieveConnector::new(pinned(&der, server.port()))
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &password(),
            )
            .unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_certificate_for_another_name_is_refused() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), &modern(), vec![]);
        let error = ManageSieveConnector::new(network)
            .connect(
                &endpoint("127.0.0.1", server.port(), Security::Tls),
                &password(),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate, "{error}");
        assert!(error.message.contains("SHA-256"), "{error}");
    }

    #[test]
    fn a_closed_port_is_unreachable() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        for security in [Security::Tls, Security::StartTls] {
            let error = ManageSieveConnector::new(Network::new())
                .connect(&endpoint("127.0.0.1", port, security), &password())
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        }
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        // Connections complete in the kernel's backlog; nobody accepts them.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connector = ManageSieveConnector::new(Network::new())
            .with_timeouts(Duration::from_secs(5), Duration::from_millis(300));
        for security in [Security::Tls, Security::StartTls] {
            let error = connector
                .connect(&endpoint("127.0.0.1", port, security), &password())
                .err()
                .unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
            assert!(error.message.contains("timed out"), "{error}");
        }
    }
}

mod sign_in {
    use super::*;

    /// The exchange of RFC 7677 section 3 (user `user`, password `pencil`).
    const SCRAM_NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
    const SCRAM_CLIENT_FIRST: &str = "n,,n=user,r=rOprNGfwEbeRWgbNEkqO";
    const SCRAM_SERVER_FIRST: &str = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    const SCRAM_CLIENT_FINAL: &str = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=";
    const SCRAM_SERVER_FINAL: &str = "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";

    fn b64(text: &str) -> String {
        STANDARD.encode(text)
    }

    fn quoted_b64(text: &str) -> String {
        format!("\"{}\"", b64(text))
    }

    fn scram_login() -> Login<'static> {
        Login {
            username: "user",
            credential: Credential::Password("pencil"),
        }
    }

    /// A SCRAM-SHA-256 sign-in up to the answer `last` to the client's
    /// final message.
    fn scram_steps(last: &str) -> Vec<Step> {
        vec![
            expect(
                &format!(
                    "AUTHENTICATE \"SCRAM-SHA-256\" {}",
                    quoted_b64(SCRAM_CLIENT_FIRST)
                ),
                &format!("{}\r\n", quoted_b64(SCRAM_SERVER_FIRST)),
            ),
            expect(&quoted_b64(SCRAM_CLIENT_FINAL), last),
        ]
    }

    fn scram_server(last: &str, rest: Vec<Step>) -> (FakeServer, Network) {
        let (network, config) = self_signed("localhost");
        let mut steps = scram_steps(last);
        steps.extend(rest);
        let capabilities = caps("PLAIN SCRAM-SHA-256", false, true);
        let server = FakeServer::start(Transport::ImplicitTls(config), &capabilities, steps);
        (server, network)
    }

    fn scram_connect(
        server: &FakeServer,
        network: Network,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
        ManageSieveConnector::new(network)
            .with_nonce(SCRAM_NONCE)
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &scram_login(),
            )
    }

    /// The exchange of MS-NLMP 4.2.4 (user `Domain\User`, password
    /// `Password`, server challenge `0123456789abcdef`, client challenge
    /// `aaaaaaaa`, no server timestamp), as base64.
    const NTLM_NEGOTIATE: &str = "TlRMTVNTUAABAAAABYKIoAAAAAAgAAAAAAAAACAAAAA=";
    const NTLM_CHALLENGE: &str = "TlRMTVNTUAACAAAAAAAAADAAAAAFgoigASNFZ4mrze8AAAAAAAAAACQAJAAwAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAA";
    const NTLM_AUTHENTICATE: &str = "TlRMTVNTUAADAAAAGAAYAEAAAABUAFQAWAAAAAwADACsAAAACAAIALgAAAAAAAAAwAAAAAAAAADAAAAABYKIoDFGF8cj32VDW/a6OVMcCLlhYWFhYWFhYZEMb0ViojTnwL+31v6o0d0BAQAAAAAAAAAAAAAAAAAAYWFhYWFhYWEAAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAAAAAAAEQAbwBtAGEAaQBuAFUAcwBlAHIA";

    fn ntlm_connect(
        last: &str,
        rest: Vec<Step>,
    ) -> (FakeServer, Result<Box<dyn SieveSession>, RemoteError>) {
        let (network, config) = self_signed("localhost");
        let mut steps = vec![
            expect("AUTHENTICATE \"NTLM\"", "\"\"\r\n"),
            expect(
                &format!("\"{NTLM_NEGOTIATE}\""),
                &format!("\"{NTLM_CHALLENGE}\"\r\n"),
            ),
            expect(&format!("\"{NTLM_AUTHENTICATE}\""), last),
        ];
        steps.extend(rest);
        let capabilities = caps("PLAIN NTLM", false, true);
        let server = FakeServer::start(Transport::ImplicitTls(config), &capabilities, steps);
        let login = Login {
            username: "Domain\\User",
            credential: Credential::Password("Password"),
        };
        let result = ManageSieveConnector::new(network)
            .with_nonce("aaaaaaaa")
            .connect(&endpoint("localhost", server.port(), Security::Tls), &login);
        (server, result)
    }

    #[test]
    fn ntlm_signs_in_by_three_messages() {
        let (server, result) = ntlm_connect("OK\r\n", vec![expect("CAPABILITY", &modern())]);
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
        let (server, result) = ntlm_connect("NO \"Authentication failed\"\r\n", vec![]);
        assert_eq!(result.err().unwrap().kind, RemoteErrorKind::Rejected);
        drop(server);
    }

    #[test]
    fn scram_is_preferred_and_the_server_proof_in_a_challenge_is_checked() {
        let (server, network) = scram_server(
            &format!("{}\r\n", quoted_b64(SCRAM_SERVER_FINAL)),
            vec![expect("\"\"", "OK\r\n"), expect("CAPABILITY", &modern())],
        );
        let session = scram_connect(&server, network).unwrap();
        drop(session);
        // The password itself never went over the wire.
        assert!(server.finish().iter().all(|line| !line.contains("pencil")));
    }

    #[test]
    fn scram_takes_the_server_proof_from_a_sasl_response_code() {
        let (server, network) = scram_server(
            &format!("OK (SASL {})\r\n", quoted_b64(SCRAM_SERVER_FINAL)),
            vec![expect("CAPABILITY", &modern())],
        );
        let session = scram_connect(&server, network).unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_cannot_prove_the_password_is_refused() {
        // The proof of another password.
        let wrong = "v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
        for last in [
            format!("{}\r\n", quoted_b64(wrong)),
            format!("OK (SASL {})\r\n", quoted_b64(wrong)),
        ] {
            let steps = if last.starts_with("OK") {
                vec![]
            } else {
                vec![expect("\"\"", "OK\r\n")]
            };
            let (server, network) = scram_server(&last, steps);
            let error = scram_connect(&server, network).err().unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
            assert!(error.message.contains("prove"), "{error}");
        }
    }

    #[test]
    fn a_server_that_signs_in_without_proving_the_password_is_refused() {
        let (server, network) = scram_server("OK\r\n", vec![]);
        let error = scram_connect(&server, network).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        assert!(error.message.contains("prove"), "{error}");
        server.finish();
    }

    #[test]
    fn a_challenge_that_is_not_base64_ends_the_sign_in() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &caps("SCRAM-SHA-256", false, true),
            vec![expect(
                &format!(
                    "AUTHENTICATE \"SCRAM-SHA-256\" {}",
                    quoted_b64(SCRAM_CLIENT_FIRST)
                ),
                "\"not base64!\"\r\n",
            )],
        );
        let error = scram_connect(&server, network).err().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        assert!(error.message.contains("base64"), "{error}");
        server.finish();
    }

    #[test]
    fn plain_text_signs_in_without_ever_starting_tls() {
        // The server offers STARTTLS; a connection the person configured
        // as plain text does not use it.
        let capabilities = caps("PLAIN", true, true);
        let server = FakeServer::start(
            Transport::Plain,
            &capabilities,
            vec![
                expect(&plain_auth(), "OK\r\n"),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let session = ManageSieveConnector::new(Network::new())
            .connect(
                &endpoint("127.0.0.1", server.port(), Security::Plain),
                &password(),
            )
            .unwrap();
        drop(session);
        assert_eq!(server.finish(), [plain_auth(), "CAPABILITY".to_owned()]);
    }

    #[test]
    fn plain_text_prefers_the_mechanism_that_keeps_the_password_off_the_wire() {
        // RFC 2195's example.
        let capabilities = caps("PLAIN CRAM-MD5", false, true);
        let server = FakeServer::start(
            Transport::Plain,
            &capabilities,
            vec![
                expect(
                    "AUTHENTICATE \"CRAM-MD5\"",
                    &format!(
                        "{}\r\n",
                        quoted_b64("<1896.697170952@postoffice.reston.mci.net>")
                    ),
                ),
                expect(
                    &quoted_b64("tim b913a602c7eda7a495b4e6e7334d3890"),
                    "OK\r\n",
                ),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let session = ManageSieveConnector::new(Network::new())
            .connect(
                &endpoint("127.0.0.1", server.port(), Security::Plain),
                &Login {
                    username: "tim",
                    credential: Credential::Password("tanstaaftanstaaf"),
                },
            )
            .unwrap();
        drop(session);
        let seen = server.finish();
        assert!(seen.iter().all(|line| !line.contains("PLAIN")));
        assert!(seen.iter().all(|line| !line.contains("tanstaaf")));
    }

    #[test]
    fn plain_text_never_carries_a_token_or_a_certificate() {
        for credential in [
            Credential::Bearer("ya29.token"),
            Credential::ClientCertificate(ClientCertificate {
                certificates: b"",
                private_key: "",
            }),
        ] {
            // Refused before a connection is made: port 1 has no listener.
            let error = ManageSieveConnector::new(Network::new())
                .connect(
                    &endpoint("127.0.0.1", 1, Security::Plain),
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

    fn certificate_login<'a>(certificates: &'a [u8], private_key: &'a str) -> Login<'a> {
        Login {
            username: "",
            credential: Credential::ClientCertificate(ClientCertificate {
                certificates,
                private_key,
            }),
        }
    }

    #[test]
    fn a_client_certificate_is_presented_and_named_by_external() {
        let (client_der, client_key) = client_identity();
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let capabilities = caps("PLAIN EXTERNAL", false, true);
        let server = FakeServer::start(
            Transport::ImplicitTls(config.clone()),
            &capabilities,
            vec![
                expect("AUTHENTICATE \"EXTERNAL\" \"\"", "OK\r\n"),
                expect("CAPABILITY", &capabilities),
            ],
        );
        let connector = ManageSieveConnector::new(pinned(&der, server.port()));
        let session = connector
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &certificate_login(&client_der, &client_key),
            )
            .unwrap();
        drop(session);
        server.finish();

        // Without one the server ends the handshake.
        let server = FakeServer::start(Transport::ImplicitTls(config), &capabilities, vec![]);
        let error = ManageSieveConnector::new(pinned(&der, server.port()))
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &password(),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
    }

    #[test]
    fn a_server_that_does_not_take_a_certificate_by_external_is_a_protocol_error() {
        let (client_der, client_key) = client_identity();
        let (der, config) = self_signed_server_asking_for("localhost", &client_der);
        let server = FakeServer::start(Transport::ImplicitTls(config), &modern(), vec![]);
        let error = ManageSieveConnector::new(pinned(&der, server.port()))
            .connect(
                &endpoint("localhost", server.port(), Security::Tls),
                &certificate_login(&client_der, &client_key),
            )
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        assert!(error.message.contains("client certificate"), "{error}");
        assert!(server.finish().is_empty());
    }
}

mod scripts {
    use super::*;

    #[test]
    fn list_reads_quoted_and_literal_names_and_the_active_mark() {
        let reply = format!(
            "\"summer\"\r\n{}\r\n\"Ünï\"\r\n\"say \\\"hi\\\" \\\\o/\"\r\n{} ACTIVE\r\nOK\r\n",
            literal("clever\"script"),
            literal("hello"),
        );
        let (server, mut session) = session(&modern(), vec![expect("LISTSCRIPTS", &reply)]);
        assert_eq!(
            session.list().unwrap(),
            [
                ("summer".to_owned(), false),
                ("clever\"script".to_owned(), false),
                ("Ünï".to_owned(), false),
                ("say \"hi\" \\o/".to_owned(), false),
                ("hello".to_owned(), true),
            ]
        );
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["LISTSCRIPTS"]);
    }

    #[test]
    fn list_tolerates_bare_line_feeds_lowercase_words_and_no_scripts() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("LISTSCRIPTS", "\"a\"\n\"b\" active\nok\n"),
                expect("LISTSCRIPTS", "Ok \"Nothing here.\"\r\n"),
            ],
        );
        assert_eq!(
            session.list().unwrap(),
            [("a".to_owned(), false), ("b".to_owned(), true)]
        );
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn list_refuses_a_listing_it_cannot_read_but_stays_usable() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("LISTSCRIPTS", "\"a\" \"b\" \"c\"\r\nOK\r\n"),
                expect("LISTSCRIPTS", "\"a\" ACTIVE\r\nOK\r\n"),
            ],
        );
        let error = session.list().unwrap_err();
        assert!(protocol_error(&error).contains("listing"), "{error}");
        assert_eq!(session.list().unwrap(), [("a".to_owned(), true)]);
        drop(session);
        server.finish();
    }

    #[test]
    fn get_returns_the_literal_with_non_ascii_text_and_crlf_intact() {
        let (server, mut session) = session(
            &modern(),
            vec![expect(
                "GETSCRIPT \"work\"",
                &format!("{}\r\nOK\r\n", literal(SCRIPT)),
            )],
        );
        assert_eq!(session.get("work").unwrap(), SCRIPT);
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["GETSCRIPT \"work\""]);
    }

    #[test]
    fn get_reads_quoted_and_empty_scripts() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("GETSCRIPT \"a\"", "\"keep;\"\r\nOK\r\n"),
                expect("GETSCRIPT \"b\"", "{0}\r\n\r\nOK\r\n"),
            ],
        );
        assert_eq!(session.get("a").unwrap(), "keep;");
        assert_eq!(session.get("b").unwrap(), "");
        drop(session);
        server.finish();
    }

    #[test]
    fn get_of_a_missing_script_carries_the_servers_message() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(
                    "GETSCRIPT \"nope\"",
                    "NO (NONEXISTENT) \"There is no script by that name\"\r\n",
                ),
                expect("LISTSCRIPTS", "OK\r\n"),
            ],
        );
        let error = session.get("nope").unwrap_err();
        let message = protocol_error(&error);
        assert!(
            message.contains("There is no script by that name"),
            "{error}"
        );
        assert!(message.contains("NONEXISTENT"), "{error}");
        // A refusal leaves the session usable.
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn get_refuses_text_that_is_not_utf8() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect_bytes("GETSCRIPT \"a\"", b"{2}\r\n\xff\xfe\r\nOK\r\n"),
                expect("LISTSCRIPTS", "OK\r\n"),
            ],
        );
        let error = session.get("a").unwrap_err();
        assert!(protocol_error(&error).contains("UTF-8"), "{error}");
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn put_sends_the_script_as_a_literal_and_asks_for_no_room() {
        let (server, mut session) = session(
            &modern(),
            vec![expect(
                &format!("PUTSCRIPT \"work\" {}", client_literal(SCRIPT)),
                "OK\r\n",
            )],
        );
        session.put("work", SCRIPT).unwrap();
        drop(session);
        assert_eq!(
            after_sign_in(server.finish()),
            [format!("PUTSCRIPT \"work\" {}", client_literal(SCRIPT))]
        );
    }

    #[test]
    fn have_space_asks_without_storing() {
        let (server, mut session) =
            session(&modern(), vec![expect("HAVESPACE \"work\" 5", "OK\r\n")]);
        session.have_space("work", 5).unwrap();
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["HAVESPACE \"work\" 5"]);
    }

    #[test]
    fn have_space_reports_a_full_quota_as_over_quota() {
        let (server, mut session) = session(
            &modern(),
            vec![expect(
                "HAVESPACE \"work\" 5",
                "NO (QUOTA/MAXSIZE) \"Script too large\"\r\n",
            )],
        );
        let error = session.have_space("work", 5).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::OverQuota, "{error}");
        assert!(error.message.contains("Script too large"), "{error}");
        assert!(error.message.contains("QUOTA/MAXSIZE"), "{error}");
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["HAVESPACE \"work\" 5"]);
    }

    #[test]
    fn a_server_that_does_not_know_havespace_is_unsupported_and_stays_usable() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("HAVESPACE \"work\" 5", "NO \"Unknown command\"\r\n"),
                expect("PUTSCRIPT \"work\" {5+}\r\nkeep;", "OK\r\n"),
            ],
        );
        let error = session.have_space("work", 5).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        assert!(session.put("work", "keep;").unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn put_of_a_refused_script_carries_every_line_of_the_servers_message() {
        let message = "line 2: syntax error\r\nline 7: unknown command";
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(
                    "PUTSCRIPT \"work\" {5+}\r\nbad;;",
                    &format!("NO {}\r\n", literal(message)),
                ),
                expect("LISTSCRIPTS", "OK\r\n"),
            ],
        );
        let error = session.put("work", "bad;;").unwrap_err();
        let reported = protocol_error(&error);
        assert!(reported.contains(message), "{error}");
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn put_and_check_return_the_servers_warnings_one_per_line() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(
                    &format!("CHECKSCRIPT {}", client_literal("keep;")),
                    &format!(
                        "OK (WARNINGS) {}\r\n",
                        literal("line 8: redirect limit is 2\r\n\r\nline 9: unused variable")
                    ),
                ),
                expect(
                    "PUTSCRIPT \"work\" {5+}\r\nkeep;",
                    "OK (WARNINGS) \"line 8: redirect limit is 2\"\r\n",
                ),
                expect("PUTSCRIPT \"work\" {5+}\r\nkeep;", "OK (WARNINGS)\r\n"),
                expect("PUTSCRIPT \"work\" {5+}\r\nkeep;", "OK \"Stored.\"\r\n"),
            ],
        );
        assert_eq!(
            session.check("keep;").unwrap(),
            ["line 8: redirect limit is 2", "line 9: unused variable"]
        );
        assert_eq!(
            session.put("work", "keep;").unwrap(),
            ["line 8: redirect limit is 2"]
        );
        // A warning code without words still warns.
        assert_eq!(session.put("work", "keep;").unwrap().len(), 1);
        assert!(session.put("work", "keep;").unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn put_reports_a_full_quota_of_scripts_as_over_quota() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(
                    "PUTSCRIPT \"work\" {5+}\r\nkeep;",
                    "NO (QUOTA/MAXSCRIPTS) \"Too many scripts\"\r\n",
                ),
                expect("LISTSCRIPTS", "OK\r\n"),
            ],
        );
        let error = session.put("work", "keep;").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::OverQuota, "{error}");
        assert!(error.message.contains("Too many scripts"), "{error}");
        // A refusal leaves the session usable.
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn trylater_is_deferred_and_leaves_the_session_usable() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(
                    "PUTSCRIPT \"work\" {5+}\r\nkeep;",
                    "NO (TRYLATER) \"Busy\"\r\n",
                ),
                expect("CHECKSCRIPT {5+}\r\nkeep;", "NO (TRYLATER) \"Busy\"\r\n"),
                expect("HAVESPACE \"work\" 5", "NO (TRYLATER) \"Busy\"\r\n"),
                expect("LISTSCRIPTS", "NO (TRYLATER) \"Busy\"\r\n"),
                expect("LISTSCRIPTS", "OK\r\n"),
            ],
        );
        for error in [
            session.put("work", "keep;").unwrap_err(),
            session.check("keep;").unwrap_err(),
            session.have_space("work", 5).unwrap_err(),
            session.list().unwrap_err(),
        ] {
            assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");
            assert!(error.message.contains("Busy"), "{error}");
        }
        assert!(session.list().unwrap().is_empty());
        drop(session);
        server.finish();
    }

    #[test]
    fn a_bye_with_trylater_is_deferred_and_ends_the_session() {
        let (server, mut session) = session(
            &modern(),
            vec![expect("LISTSCRIPTS", "BYE (TRYLATER) \"Restarting\"\r\n")],
        );
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn check_sends_the_script_without_a_name() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect(&format!("CHECKSCRIPT {}", client_literal(SCRIPT)), "OK\r\n"),
                expect(
                    "CHECKSCRIPT {4+}\r\nfoo;",
                    "NO \"line 1: unknown command 'foo'\"\r\n",
                ),
            ],
        );
        session.check(SCRIPT).unwrap();
        let error = session.check("foo;").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{error}");
        assert!(
            error.message.contains("line 1: unknown command 'foo'"),
            "{error}"
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn check_on_a_server_that_predates_checkscript_is_unsupported() {
        let (server, mut session) = session(&legacy(), vec![]);
        let error = session.check("keep;").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        assert!(error.message.contains("CHECKSCRIPT"), "{error}");
        drop(session);
        assert!(after_sign_in(server.finish()).is_empty());
    }

    #[test]
    fn capabilities_report_everything_the_server_announced_after_sign_in() {
        let announced = "\"IMPLEMENTATION\" \"Dovecot Pigeonhole\"\r\n\
            \"SASL\" \"PLAIN\"\r\n\
            \"SIEVE\" \"fileinto vacation body comparator-i;unicode-casemap\"\r\n\
            \"MAXREDIRECTS\" \"5\"\r\n\
            \"NOTIFY\" \"mailto xmpp\"\r\n\
            \"OWNER\" \"ada@example.com\"\r\n\
            \"LANGUAGE\" \"en-US\"\r\n\
            \"VERSION\" \"1.0\"\r\n\
            \"X-UNKNOWN\" \"ignored\"\r\n\
            OK \"Ready.\"\r\n";
        let (server, session) = session(announced, vec![]);
        let capabilities = session.capabilities();
        assert_eq!(
            capabilities.implementation.as_deref(),
            Some("Dovecot Pigeonhole")
        );
        assert_eq!(
            capabilities.extensions,
            [
                "fileinto",
                "vacation",
                "body",
                "comparator-i;unicode-casemap"
            ]
        );
        assert!(capabilities.supports("FILEINTO"));
        assert!(!capabilities.supports("copy"));
        assert_eq!(capabilities.max_redirects, Some(5));
        assert_eq!(capabilities.notify, ["mailto", "xmpp"]);
        assert_eq!(capabilities.owner.as_deref(), Some("ada@example.com"));
        assert_eq!(capabilities.language.as_deref(), Some("en-US"));
        assert_eq!(capabilities.version.as_deref(), Some("1.0"));
        drop(session);
        server.finish();
    }

    #[test]
    fn capabilities_of_a_legacy_server_have_no_version() {
        let (server, session) = session(&legacy(), vec![]);
        let capabilities = session.capabilities();
        assert_eq!(capabilities.version, None);
        assert_eq!(capabilities.max_redirects, None);
        assert_eq!(capabilities.extensions, ["fileinto", "vacation"]);
        drop(session);
        server.finish();
    }

    #[test]
    fn delete_and_activate_send_their_commands() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("SETACTIVE \"work\"", "OK\r\n"),
                expect("SETACTIVE \"\"", "OK\r\n"),
                expect("DELETESCRIPT \"old\"", "OK\r\n"),
                expect(
                    "DELETESCRIPT \"work\"",
                    "NO (ACTIVE) \"You may not delete an active script\"\r\n",
                ),
                expect(
                    "SETACTIVE \"baz\"",
                    "NO (NONEXISTENT) \"There is no script by that name\"\r\n",
                ),
            ],
        );
        session.activate(Some("work")).unwrap();
        session.activate(None).unwrap();
        session.delete("old").unwrap();
        let error = session.delete("work").unwrap_err();
        assert!(
            protocol_error(&error).contains("You may not delete an active script"),
            "{error}"
        );
        let error = session.activate(Some("baz")).unwrap_err();
        assert!(protocol_error(&error).contains("NONEXISTENT"), "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn names_are_escaped_or_sent_as_literals() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("DELETESCRIPT \"we\\\"ird\\\\ Ünï\"", "OK\r\n"),
                expect("DELETESCRIPT {3+}\r\na\nb", "OK\r\n"),
            ],
        );
        session.delete("we\"ird\\ Ünï").unwrap();
        session.delete("a\nb").unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn empty_names_never_reach_the_server() {
        let (server, mut session) = session(&modern(), vec![]);
        assert!(session.get("").is_err());
        assert!(session.put("", "keep;").is_err());
        assert!(session.delete("").is_err());
        assert!(session.rename("", "b").is_err());
        assert!(session.rename("a", "").is_err());
        assert!(session.activate(Some("")).is_err());
        drop(session);
        assert!(after_sign_in(server.finish()).is_empty());
    }

    #[test]
    fn rename_uses_renamescript_when_the_server_has_it() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("RENAMESCRIPT \"foo\" \"bar\"", "OK\r\n"),
                expect(
                    "RENAMESCRIPT \"baz\" \"bar\"",
                    "NO (ALREADYEXISTS) \"bar already exists\"\r\n",
                ),
            ],
        );
        session.rename("foo", "bar").unwrap();
        let error = session.rename("baz", "bar").unwrap_err();
        assert!(
            protocol_error(&error).contains("bar already exists"),
            "{error}"
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn rename_is_emulated_on_servers_that_predate_it() {
        let size = SCRIPT.len();
        let (server, mut session) = session(
            &legacy(),
            vec![
                // The server reads both commands before it answers: they
                // went out in one group.
                expect("LISTSCRIPTS", ""),
                expect(
                    "GETSCRIPT \"old\"",
                    &format!(
                        "\"old\" ACTIVE\r\n\"other\"\r\nOK\r\n{}\r\nOK\r\n",
                        literal(SCRIPT)
                    ),
                ),
                expect(&format!("HAVESPACE \"new\" {size}"), "OK\r\n"),
                expect(
                    &format!("PUTSCRIPT \"new\" {}", client_literal(SCRIPT)),
                    "OK\r\n",
                ),
                expect("SETACTIVE \"new\"", "OK\r\n"),
                expect("DELETESCRIPT \"old\"", "OK\r\n"),
            ],
        );
        session.rename("old", "new").unwrap();
        drop(session);
        assert_eq!(after_sign_in(server.finish()).len(), 6);
    }

    #[test]
    fn emulated_rename_of_an_inactive_script_leaves_the_active_mark_alone() {
        let (server, mut session) = session(
            &legacy(),
            vec![
                expect("LISTSCRIPTS", ""),
                expect(
                    "GETSCRIPT \"old\"",
                    "\"old\"\r\n\"other\" ACTIVE\r\nOK\r\n\"keep;\"\r\nOK\r\n",
                ),
                expect("HAVESPACE \"new\" 5", "OK\r\n"),
                expect("PUTSCRIPT \"new\" {5+}\r\nkeep;", "OK\r\n"),
                expect("DELETESCRIPT \"old\"", "OK\r\n"),
            ],
        );
        session.rename("old", "new").unwrap();
        drop(session);
        server.finish();
    }

    #[test]
    fn emulated_rename_never_overwrites_and_never_invents() {
        let (server, mut session) = session(
            &legacy(),
            vec![
                expect("LISTSCRIPTS", ""),
                expect(
                    "GETSCRIPT \"old\"",
                    "\"old\"\r\n\"new\"\r\nOK\r\n\"keep;\"\r\nOK\r\n",
                ),
                expect("LISTSCRIPTS", ""),
                expect(
                    "GETSCRIPT \"ghost\"",
                    "\"other\"\r\nOK\r\nNO (NONEXISTENT) \"No such script\"\r\n",
                ),
            ],
        );
        let error = session.rename("old", "new").unwrap_err();
        assert!(protocol_error(&error).contains("already exists"), "{error}");
        let error = session.rename("ghost", "new").unwrap_err();
        assert!(
            protocol_error(&error).contains("no script named"),
            "{error}"
        );
        drop(session);
        server.finish();
    }

    #[test]
    fn emulated_rename_removes_its_copy_when_the_switch_fails() {
        let (server, mut session) = session(
            &legacy(),
            vec![
                expect("LISTSCRIPTS", ""),
                expect(
                    "GETSCRIPT \"old\"",
                    "\"old\" ACTIVE\r\nOK\r\n\"keep;\"\r\nOK\r\n",
                ),
                expect("HAVESPACE \"new\" 5", "OK\r\n"),
                expect("PUTSCRIPT \"new\" {5+}\r\nkeep;", "OK\r\n"),
                expect("SETACTIVE \"new\"", "NO \"Cannot switch\"\r\n"),
                expect("DELETESCRIPT \"new\"", "OK\r\n"),
            ],
        );
        let error = session.rename("old", "new").unwrap_err();
        assert!(protocol_error(&error).contains("Cannot switch"), "{error}");
        drop(session);
        server.finish();
    }
}

mod lifetime {
    use super::*;

    #[test]
    fn logout_says_goodbye_and_ends_the_session() {
        let (server, mut session) = session(&modern(), vec![expect("LOGOUT", "OK \"Bye\"\r\n")]);
        session.logout();
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        session.logout();
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["LOGOUT"]);
    }

    #[test]
    fn a_bye_ends_the_session() {
        let (server, mut session) = session(
            &modern(),
            vec![expect("LISTSCRIPTS", "BYE \"Idle timeout exceeded\"\r\n")],
        );
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        assert!(error.message.contains("Idle timeout exceeded"), "{error}");
        // Nothing more goes over the wire.
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["LISTSCRIPTS"]);
    }

    #[test]
    fn a_dropped_connection_is_unreachable() {
        let (server, mut session) =
            session(&modern(), vec![expect("LISTSCRIPTS", ""), Step::Hangup]);
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn a_server_that_stops_answering_times_out_and_closes_the_session() {
        let (server, mut session) = session_with(
            &modern(),
            vec![expect("LISTSCRIPTS", "")],
            Duration::from_millis(500),
        );
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        assert!(error.message.contains("timed out"), "{error}");
        // A late answer would be taken for the next command's: closed.
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["LISTSCRIPTS"]);
    }

    #[test]
    fn the_largest_script_is_read_whole() {
        let largest = "#".repeat(16 * 1024 * 1024);
        let (server, mut session) = session(
            &modern(),
            vec![expect(
                "GETSCRIPT \"a\"",
                &format!("{}\r\nOK \"done\"\r\n", literal(&largest)),
            )],
        );
        assert_eq!(session.get("a").unwrap().len(), largest.len());
        drop(session);
        server.finish();
    }

    /// Each string and each line is within its own limit; the response as a
    /// whole is not.
    #[test]
    fn a_response_larger_than_any_script_is_refused() {
        let name = "a".repeat(9 * 1024 * 1024);
        let listing = format!("{}\r\n{}\r\nOK\r\n", literal(&name), literal(&name));
        // The client hangs up in the middle of the listing, so the server is
        // not waited for: its write may fail.
        let (_server, mut session) = session(&modern(), vec![expect("LISTSCRIPTS", &listing)]);
        let error = session.list().unwrap_err();
        assert!(protocol_error(&error).contains("larger than"), "{error}");
    }

    #[test]
    fn an_oversized_literal_is_refused_and_closes_the_session() {
        let (server, mut session) = session(
            &modern(),
            vec![expect("GETSCRIPT \"a\"", "{4000000000}\r\n")],
        );
        let error = session.get("a").unwrap_err();
        assert!(protocol_error(&error).contains("at most"), "{error}");
        let error = session.get("a").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn a_malformed_response_closes_the_session() {
        let (server, mut session) =
            session(&modern(), vec![expect("LISTSCRIPTS", "\"unterminated\r\n")]);
        let error = session.list().unwrap_err();
        assert!(protocol_error(&error).contains("malformed"), "{error}");
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        server.finish();
    }

    #[test]
    fn interrupting_ends_a_blocked_call_and_every_later_one() {
        let (notify, notified) = mpsc::channel();
        let (server, mut session) = session(
            &modern(),
            vec![expect("LISTSCRIPTS", ""), Step::Notify(notify)],
        );
        let interrupter = session.interrupter().unwrap();
        let worker = std::thread::spawn(move || {
            let outcome = session.list();
            (outcome, session)
        });
        notified.recv_timeout(Duration::from_secs(10)).unwrap();
        interrupter.interrupt();
        let (outcome, mut session) = worker.join().unwrap();
        let error = outcome.unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        assert!(error.message.contains("interrupted"), "{error}");
        let error = session.get("a").unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["LISTSCRIPTS"]);
    }
}

mod referrals {
    use super::*;

    fn referral_to(url: &str) -> String {
        format!("BYE (REFERRAL \"{url}\") \"Try Remote.\"\r\n")
    }

    /// The steps of a server that is reached by `STARTTLS` and then
    /// answers `AUTHENTICATE` with `answer`.
    fn upgraded(authenticate: &str, answer: &str) -> Vec<Step> {
        vec![
            expect("STARTTLS", "OK \"Begin TLS negotiation now.\"\r\n"),
            Step::Upgrade,
            Step::Send(modern()),
            expect(authenticate, answer),
        ]
    }

    #[test]
    fn a_referral_is_followed_over_starttls() {
        let (network, config) = self_signed("localhost");
        let target = FakeServer::bind();
        let first = FakeServer::start(
            Transport::ImplicitTls(config.clone()),
            &modern(),
            vec![expect(
                &plain_auth(),
                &referral_to(&format!("sieve://localhost:{}", target.port())),
            )],
        );
        let mut steps = upgraded(&plain_auth(), "OK\r\n");
        steps.extend([
            expect("CAPABILITY", &modern()),
            expect("LISTSCRIPTS", "\"work\" ACTIVE\r\nOK\r\n"),
        ]);
        let second = target.serve(Transport::StartTls(config), &caps("", true, true), steps);
        let mut session = connect(network, first.port(), Security::Tls, &password()).unwrap();
        assert_eq!(session.list().unwrap(), [("work".to_owned(), true)]);
        drop(session);
        assert_eq!(first.finish(), [plain_auth()]);
        assert_eq!(
            second.finish(),
            [
                "STARTTLS",
                plain_auth().as_str(),
                "CAPABILITY",
                "LISTSCRIPTS"
            ]
            .map(str::to_owned)
        );
    }

    #[test]
    fn the_login_name_of_the_url_replaces_the_accounts() {
        let (network, config) = self_signed("localhost");
        let target = FakeServer::bind();
        let first = FakeServer::start(
            Transport::ImplicitTls(config.clone()),
            &modern(),
            vec![expect(
                &plain_auth(),
                // The password in the URL is never used.
                &referral_to(&format!(
                    "sieve://grace%40example.com:other@localhost:{}",
                    target.port()
                )),
            )],
        );
        let renamed = auth("PLAIN", &sasl::plain("", "grace@example.com", "hunter2"));
        let mut steps = upgraded(&renamed, "OK\r\n");
        steps.push(expect("CAPABILITY", &modern()));
        let second = target.serve(Transport::StartTls(config), &caps("", true, true), steps);
        let session = connect(network, first.port(), Security::Tls, &password()).unwrap();
        drop(session);
        first.finish();
        second.finish();
    }

    #[test]
    fn at_most_three_referrals_are_followed() {
        let (network, config) = self_signed("localhost");
        let bound: Vec<_> = (0..3).map(|_| FakeServer::bind()).collect();
        let ports: Vec<u16> = bound.iter().map(|bound| bound.port()).collect();
        let first = FakeServer::start(
            Transport::ImplicitTls(config.clone()),
            &modern(),
            vec![expect(
                &plain_auth(),
                &referral_to(&format!("sieve://localhost:{}", ports[0])),
            )],
        );
        let mut servers = Vec::new();
        for (index, bound) in bound.into_iter().enumerate() {
            // The last one refers on, to a server nobody listens on.
            let next = ports.get(index + 1).copied().unwrap_or(1);
            servers.push(bound.serve(
                Transport::StartTls(config.clone()),
                &caps("", true, true),
                upgraded(
                    &plain_auth(),
                    &referral_to(&format!("sieve://localhost:{next}")),
                ),
            ));
        }
        let error = connect_error(network, first.port(), Security::Tls, &password());
        let message = protocol_error(&error);
        assert!(message.contains("after 3 referrals"), "{error}");
        first.finish();
        for server in servers {
            server.finish();
        }
    }

    #[test]
    fn a_referral_that_is_not_a_sieve_url_is_refused() {
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(
            Transport::ImplicitTls(config),
            &modern(),
            vec![expect(&plain_auth(), &referral_to("imap://elsewhere"))],
        );
        let error = connect_error(network, server.port(), Security::Tls, &password());
        assert!(
            protocol_error(&error).contains("imap://elsewhere"),
            "{error}"
        );
        server.finish();
    }

    #[test]
    fn a_referred_server_that_offers_no_starttls_gets_no_credentials() {
        let (network, config) = self_signed("localhost");
        let target = FakeServer::bind();
        let first = FakeServer::start(
            Transport::ImplicitTls(config),
            &modern(),
            vec![expect(
                &plain_auth(),
                &referral_to(&format!("sieve://localhost:{}", target.port())),
            )],
        );
        let second = target.serve(Transport::Plain, &caps("PLAIN", false, true), vec![]);
        let error = connect_error(network, first.port(), Security::Tls, &password());
        assert!(protocol_error(&error).contains("STARTTLS"), "{error}");
        first.finish();
        assert!(second.finish().is_empty());
    }
}

mod signing_out {
    use super::*;

    #[test]
    fn unauthenticate_takes_the_sign_in_back_and_blocks_script_commands() {
        let announced = format!("\"UNAUTHENTICATE\"\r\n{}", modern());
        let (server, mut session) = session(
            &announced,
            vec![
                expect("UNAUTHENTICATE", "OK\r\n"),
                expect("LOGOUT", "OK \"Bye\"\r\n"),
            ],
        );
        session.unauthenticate().unwrap();
        let error = session.list().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
        session.logout();
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["UNAUTHENTICATE", "LOGOUT"]);
    }

    #[test]
    fn unauthenticate_needs_the_servers_announcement() {
        let (server, mut session) = session(&modern(), vec![]);
        let error = session.unauthenticate().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        assert!(error.message.contains("UNAUTHENTICATE"), "{error}");
        // Nothing was sent, and the session is as it was.
        drop(session);
        assert!(after_sign_in(server.finish()).is_empty());
    }
}

mod probing {
    use super::*;

    #[test]
    fn noop_asks_the_server_and_keeps_the_session_usable() {
        let (server, mut session) = session(
            &modern(),
            vec![
                expect("NOOP", "OK\r\n"),
                expect("LISTSCRIPTS", "OK\r\n"),
                expect("LOGOUT", "OK \"Bye\"\r\n"),
            ],
        );
        session.noop().unwrap();
        assert!(session.list().unwrap().is_empty());
        session.logout();
        drop(session);
        assert_eq!(
            after_sign_in(server.finish()),
            ["NOOP", "LISTSCRIPTS", "LOGOUT"]
        );
    }

    #[test]
    fn noop_on_a_server_that_predates_rfc_5804_sends_nothing() {
        let (server, mut session) = session(&legacy(), vec![]);
        let error = session.noop().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error}");
        assert!(error.message.contains("NOOP"), "{error}");
        drop(session);
        assert!(after_sign_in(server.finish()).is_empty());
    }

    #[test]
    fn noop_on_a_dropped_connection_ends_the_session() {
        let (server, mut session) = session(&modern(), vec![expect("NOOP", "BYE \"Idle\"\r\n")]);
        let error = session.noop().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
        let again = session.list().unwrap_err();
        assert_eq!(again.kind, RemoteErrorKind::Unreachable, "{again}");
        drop(session);
        assert_eq!(after_sign_in(server.finish()), ["NOOP"]);
    }
}
