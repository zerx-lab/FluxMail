//! The connector and its sessions against scripted servers on loopback.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use fluxmail_engine::{
    Credential, Login, PopConnector, PopEntry, PopExpire, PopFeatures, PopSession, RemoteError,
    RemoteErrorKind, sasl,
};
use fluxmail_net::{Network, NetworkConfig, Pin, Transport as ClientTransport};
use fluxmail_proto::{Endpoint, OAuthSasl, Security};

use crate::Pop3Connector;
use crate::fake::{
    FakeServer, Step, Transport, client_identity, self_signed, self_signed_server,
    self_signed_server_asking_for,
};
use crate::session::Pop3Session;
use crate::transport::Link;
use crate::wire::Conn;

const USER: &str = "ada@example.com";
const PASSWORD: &str = "hunter2";
const READY: &str = "+OK POP3 ready\r\n";
/// What a server with everything announces after sign-in.
const FULL: &str = "UIDL\r\nTOP\r\nPIPELINING\r\n";

fn send(text: impl Into<String>) -> Step {
    Step::Send(text.into())
}

fn expect(line: impl Into<String>) -> Step {
    Step::Expect(line.into())
}

/// The client sends `command`, the server answers `reply`.
fn talk(command: &str, reply: &str) -> Vec<Step> {
    vec![expect(command), send(reply)]
}

fn join(parts: Vec<Vec<Step>>) -> Vec<Step> {
    parts.into_iter().flatten().collect()
}

/// A `CAPA` exchange announcing `body`.
fn capa(body: &str) -> Vec<Step> {
    talk("CAPA", &format!("+OK capabilities\r\n{body}.\r\n"))
}

fn user_pass() -> Vec<Step> {
    join(vec![
        talk(&format!("USER {USER}"), "+OK\r\n"),
        talk(&format!("PASS {PASSWORD}"), "+OK logged in\r\n"),
    ])
}

/// From the greeting through sign-in by `USER`/`PASS`; the server announces
/// `after` once signed in.
fn ready(after: &str) -> Vec<Step> {
    join(vec![
        vec![send(READY)],
        capa("USER\r\n"),
        user_pass(),
        capa(after),
    ])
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

fn bearer_login(token: &str) -> Login<'_> {
    Login {
        username: USER,
        credential: Credential::Bearer(token),
    }
}

/// Starts an implicit-TLS server with the script `steps` makes of its port
/// and connects to it.
fn connect_with(
    steps: impl FnOnce(u16) -> Vec<Step>,
    login: &Login<'_>,
) -> (FakeServer, Result<Box<dyn PopSession>, RemoteError>) {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(Transport::ImplicitTls(config), steps);
    let result =
        Pop3Connector::new(network).connect(&endpoint(server.port(), Security::Tls), login);
    (server, result)
}

/// A session signed in by password on a server that follows `steps`.
fn session_with(steps: Vec<Step>) -> (FakeServer, Box<dyn PopSession>) {
    let (server, result) = connect_with(|_| steps, &password_login());
    (server, result.unwrap())
}

fn failure<T>(result: Result<T, RemoteError>) -> RemoteError {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error,
    }
}

fn b64(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

// -- connecting ---------------------------------------------------------

#[test]
fn implicit_tls_signs_in_with_user_and_pass_and_reports_features() {
    let mut steps = ready(FULL);
    steps.extend(talk("QUIT", "+OK bye\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.features(),
        PopFeatures {
            pipelining: true,
            top: true,
            ..PopFeatures::default()
        }
    );
    session.quit().unwrap();
    assert_eq!(
        server.finish(),
        [
            "CAPA",
            "USER ada@example.com",
            "PASS hunter2",
            "CAPA",
            "QUIT"
        ]
    );
}

#[test]
fn features_follow_what_the_server_announces_after_sign_in() {
    let (server, session) = session_with(ready("UIDL\r\n"));
    assert_eq!(session.features(), PopFeatures::default());
    drop(session);
    server.finish();
}

#[test]
fn stls_upgrades_before_any_credential_is_sent() {
    let (network, config) = self_signed("localhost");
    let steps = join(vec![
        vec![send(READY)],
        talk("STLS", "+OK begin TLS negotiation\r\n"),
        vec![Step::Upgrade],
        capa("USER\r\n"),
        user_pass(),
        capa(FULL),
    ]);
    let server = FakeServer::start(Transport::StartTls(config), |_| steps);
    let session = Pop3Connector::new(network)
        .connect(
            &endpoint(server.port(), Security::StartTls),
            &password_login(),
        )
        .unwrap();
    assert!(session.features().pipelining);
    drop(session);
    assert_eq!(
        server.finish(),
        [
            "STLS",
            "CAPA",
            "USER ada@example.com",
            "PASS hunter2",
            "CAPA"
        ]
    );
}

#[test]
fn a_server_without_stls_is_refused_and_no_credential_is_sent() {
    let steps = join(vec![
        vec![send(READY)],
        talk("STLS", "-ERR command not available\r\n"),
        vec![Step::Drain],
    ]);
    let server = FakeServer::start(Transport::Plain, |_| steps);
    let error = failure(Pop3Connector::new(Network::new()).connect(
        &endpoint(server.port(), Security::StartTls),
        &password_login(),
    ));
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("STLS"), "{}", error.message);
    assert_eq!(server.finish(), ["STLS"]);
}

#[test]
fn a_certificate_nobody_vouches_for_is_refused_with_its_fingerprint() {
    let (der, config) = self_signed_server("localhost");
    let server = FakeServer::start(Transport::ImplicitTls(config), |_| vec![send(READY)]);
    let error = failure(
        Pop3Connector::new(Network::new())
            .connect(&endpoint(server.port(), Security::Tls), &password_login()),
    );
    assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
    let fingerprint = fluxmail_net::hex(&fluxmail_net::sha256(&der));
    assert!(error.message.contains(&fingerprint), "{error}");
    // The server's handshake fails too; its thread ends with that.
    drop(server);
}

#[test]
fn a_pinned_certificate_is_accepted_and_one_for_another_port_is_not() {
    let (der, config) = self_signed_server("localhost");
    let steps = ready(FULL);
    let server = FakeServer::start(Transport::ImplicitTls(Arc::clone(&config)), |_| steps);
    let pinned = |port| {
        let network = Network::new();
        network.configure(NetworkConfig {
            pins: vec![Pin {
                host: "localhost".to_owned(),
                port,
                sha256: fluxmail_net::sha256(&der),
            }],
            ..NetworkConfig::default()
        });
        network
    };
    let session = Pop3Connector::new(pinned(server.port()))
        .connect(&endpoint(server.port(), Security::Tls), &password_login())
        .unwrap();
    drop(session);
    server.finish();

    let other = FakeServer::start(Transport::ImplicitTls(config), |_| vec![send(READY)]);
    let error = failure(
        Pop3Connector::new(pinned(other.port().wrapping_add(1)))
            .connect(&endpoint(other.port(), Security::Tls), &password_login()),
    );
    assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
    drop(other);
}

#[test]
fn a_certificate_for_another_name_is_refused() {
    let (network, config) = self_signed("mail.example.com");
    let server = FakeServer::start(Transport::ImplicitTls(config), |_| vec![send(READY)]);
    let error = failure(
        Pop3Connector::new(network)
            .connect(&endpoint(server.port(), Security::Tls), &password_login()),
    );
    assert_eq!(error.kind, RemoteErrorKind::UntrustedCertificate);
    drop(server);
}

#[test]
fn a_silent_server_times_out() {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(Transport::ImplicitTls(config), |_| vec![Step::Drain]);
    let connector = Pop3Connector::new(network)
        .with_timeouts(Duration::from_secs(5), Duration::from_millis(200));
    let error =
        failure(connector.connect(&endpoint(server.port(), Security::Tls), &password_login()));
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("timed out"), "{}", error.message);
    server.finish();
}

// -- signing in ---------------------------------------------------------

#[test]
fn plain_is_used_when_the_server_offers_it() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nSASL PLAIN\r\n"),
        talk("AUTH PLAIN", "+ \r\n"),
        talk(&b64(&sasl::plain("", USER, PASSWORD)), "+OK welcome\r\n"),
        capa("UIDL\r\n"),
    ]);
    let (server, session) = session_with(steps);
    drop(session);
    assert_eq!(server.finish().first().map(String::as_str), Some("CAPA"));
}

#[test]
fn xoauth2_signs_in_with_a_token() {
    let token = "ya29.token";
    let steps = join(vec![
        vec![send(READY)],
        capa("SASL PLAIN XOAUTH2 OAUTHBEARER\r\n"),
        talk("AUTH XOAUTH2", "+ \r\n"),
        talk(&b64(&sasl::xoauth2(USER, token)), "+OK welcome\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &bearer_login(token));
    drop(result.unwrap());
    server.finish();
}

#[test]
fn a_provider_that_names_its_mechanism_overrides_the_usual_order() {
    let token = "ya29.token";
    let named = |sasl| Login {
        username: USER,
        credential: Credential::OAuth { token, sasl },
    };
    let (server, result) = connect_with(
        |port| {
            join(vec![
                vec![send(READY)],
                capa("SASL PLAIN XOAUTH2 OAUTHBEARER\r\n"),
                talk("AUTH OAUTHBEARER", "+ \r\n"),
                talk(
                    &b64(&sasl::oauthbearer(USER, "localhost", port, token)),
                    "+OK welcome\r\n",
                ),
                capa(FULL),
            ])
        },
        &named(OAuthSasl::OAuthBearer),
    );
    drop(result.unwrap());
    server.finish();

    // A mechanism the server lacks is an error, not a fallback.
    let steps = join(vec![vec![send(READY)], capa("SASL PLAIN XOAUTH2\r\n")]);
    let (server, result) = connect_with(|_| steps, &named(OAuthSasl::OAuthBearer));
    let error = result.err().unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("OAUTHBEARER"), "{error}");
    server.finish();

    let steps = join(vec![
        vec![send(READY)],
        capa("SASL OAUTHBEARER XOAUTH2\r\n"),
        talk("AUTH XOAUTH2", "+ \r\n"),
        talk(&b64(&sasl::xoauth2(USER, token)), "+OK welcome\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &named(OAuthSasl::XOAuth2));
    drop(result.unwrap());
    server.finish();
}

#[test]
fn oauthbearer_names_the_host_and_port() {
    let token = "token";
    let (server, result) = connect_with(
        |port| {
            join(vec![
                vec![send(READY)],
                capa("SASL OAUTHBEARER\r\n"),
                talk("AUTH OAUTHBEARER", "+ \r\n"),
                talk(
                    &b64(&sasl::oauthbearer(USER, "localhost", port, token)),
                    "+OK welcome\r\n",
                ),
                capa(FULL),
            ])
        },
        &bearer_login(token),
    );
    drop(result.unwrap());
    server.finish();
}

#[test]
fn a_failed_token_is_acknowledged_and_rejected_with_the_servers_explanation() {
    let token = "stale";
    let steps = join(vec![
        vec![send(READY)],
        capa("SASL XOAUTH2\r\n"),
        talk("AUTH XOAUTH2", "+ \r\n"),
        talk(
            &b64(&sasl::xoauth2(USER, token)),
            &format!("+ {}\r\n", b64(br#"{"status":"401"}"#)),
        ),
        // XOAUTH2: an empty line acknowledges the error before `-ERR`.
        talk("", "-ERR [AUTH] token expired\r\n"),
        vec![expect("QUIT")],
    ]);
    let (server, result) = connect_with(|_| steps, &bearer_login(token));
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(
        error.message.contains(r#"{"status":"401"}"#),
        "{}",
        error.message
    );
    server.finish();
}

#[test]
fn a_token_needs_an_oauth_mechanism() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nSASL PLAIN\r\n"),
        vec![expect("QUIT")],
    ]);
    let (server, result) = connect_with(|_| steps, &bearer_login("token"));
    assert_eq!(failure(result).kind, RemoteErrorKind::Protocol);
    server.finish();
}

const SCRAM_NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
const SCRAM_SERVER_FIRST: &str = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
const SCRAM_CLIENT_FINAL: &str = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=";
const SCRAM_SERVER_FINAL: &str = "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";

fn scram_steps(final_challenge: &str) -> Vec<Step> {
    join(vec![
        vec![send(READY)],
        capa("USER\r\nSASL PLAIN SCRAM-SHA-256\r\n"),
        talk("AUTH SCRAM-SHA-256", "+ \r\n"),
        talk(
            &b64(b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO"),
            &format!("+ {}\r\n", b64(SCRAM_SERVER_FIRST.as_bytes())),
        ),
        talk(
            &b64(SCRAM_CLIENT_FINAL.as_bytes()),
            &format!("+ {}\r\n", b64(final_challenge.as_bytes())),
        ),
    ])
}

fn open_scram(steps: Vec<Step>) -> (FakeServer, Result<Pop3Session, RemoteError>) {
    let (network, config) = self_signed("localhost");
    let server = FakeServer::start(Transport::ImplicitTls(config), |_| steps);
    let login = Login {
        username: "user",
        credential: Credential::Password("pencil"),
    };
    let result = Pop3Connector::new(network).open(
        &endpoint(server.port(), Security::Tls),
        &login,
        sasl::Nonce::Fixed(SCRAM_NONCE),
    );
    (server, result)
}

#[test]
fn scram_is_preferred_and_the_servers_proof_is_checked() {
    let mut steps = scram_steps(SCRAM_SERVER_FINAL);
    steps.extend(talk("", "+OK welcome\r\n"));
    steps.extend(capa(FULL));
    let (server, result) = open_scram(steps);
    drop(result.unwrap());
    // The password itself never went over the wire.
    assert!(server.finish().iter().all(|line| !line.contains("pencil")));
}

#[test]
fn a_server_that_cannot_prove_the_password_is_refused() {
    let wrong = "v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";
    let (server, result) = open_scram(scram_steps(wrong));
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    drop(server);
}

#[test]
fn plain_text_signs_in_by_cram_md5_before_it_sends_the_password() {
    // The example of RFC 2195.
    let challenge = "<1896.697170952@postoffice.reston.mci.net>";
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nSASL PLAIN CRAM-MD5\r\n"),
        talk(
            "AUTH CRAM-MD5",
            &format!("+ {}\r\n", b64(challenge.as_bytes())),
        ),
        talk(
            &b64(b"tim b913a602c7eda7a495b4e6e7334d3890"),
            "+OK welcome\r\n",
        ),
        capa(FULL),
    ]);
    let server = FakeServer::start(Transport::Plain, |_| steps);
    let login = Login {
        username: "tim",
        credential: Credential::Password("tanstaaftanstaaf"),
    };
    let session = Pop3Connector::new(Network::new())
        .connect(&endpoint(server.port(), Security::Plain), &login)
        .map_err(|e| e.to_string())
        .unwrap();
    drop(session);
    server.finish();
}

#[test]
fn plain_text_never_carries_a_token() {
    let error = failure(
        Pop3Connector::new(Network::new())
            .connect(&endpoint(1, Security::Plain), &bearer_login("ya29.token")),
    );
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}

#[test]
fn a_client_certificate_is_presented_and_named_by_external() {
    let (client_der, client_key) = client_identity();
    let (der, config) = self_signed_server_asking_for("localhost", &client_der);
    let steps = join(vec![
        vec![send(READY)],
        capa("SASL EXTERNAL\r\n"),
        talk("AUTH EXTERNAL", "+ \r\n"),
        talk("", "+OK welcome\r\n"),
        capa(FULL),
    ]);
    let server = FakeServer::start(Transport::ImplicitTls(config), |_| steps);
    let network = Network::new();
    network.configure(NetworkConfig {
        pins: vec![Pin {
            host: "localhost".to_owned(),
            port: server.port(),
            sha256: fluxmail_net::sha256(&der),
        }],
        ..NetworkConfig::default()
    });
    let login = Login {
        username: "",
        credential: Credential::ClientCertificate(fluxmail_engine::ClientCertificate {
            certificates: &client_der,
            private_key: &client_key,
        }),
    };
    let session = Pop3Connector::new(network)
        .connect(&endpoint(server.port(), Security::Tls), &login)
        .map_err(|e| e.to_string())
        .unwrap();
    drop(session);
    server.finish();
}

#[test]
fn apop_answers_the_greeting_timestamp_when_user_is_not_offered() {
    // The example of RFC 1939 section 7.
    let steps = join(vec![
        vec![send(
            "+OK POP3 server ready <1896.697170952@dbc.mtview.ca.us>\r\n",
        )],
        capa("TOP\r\n"),
        talk(
            "APOP mrose c4c9334bac560ecc979e58001b3e22fb",
            "+OK maildrop has 1 message\r\n",
        ),
        capa(FULL),
    ]);
    let login = Login {
        username: "mrose",
        credential: Credential::Password("tanstaaf"),
    };
    let (server, result) = connect_with(|_| steps, &login);
    drop(result.unwrap());
    server.finish();
}

#[test]
fn a_server_without_capa_gets_user_and_pass_and_a_uidl_probe() {
    let steps = join(vec![
        vec![send(READY)],
        talk("CAPA", "-ERR unknown command\r\n"),
        user_pass(),
        talk("CAPA", "-ERR unknown command\r\n"),
        talk("UIDL", "+OK\r\n1 abc\r\n.\r\n"),
    ]);
    let (server, session) = session_with(steps);
    assert_eq!(session.features(), PopFeatures::default());
    drop(session);
    server.finish();
}

#[test]
fn login_delay_and_expire_are_features_of_the_signed_in_session() {
    let (server, session) =
        session_with(ready("UIDL\r\nLOGIN-DELAY 900 USER\r\nEXPIRE 0 USER\r\n"));
    assert_eq!(
        session.features(),
        PopFeatures {
            login_delay: Some(Duration::from_secs(900)),
            expire: Some(PopExpire::Days(0)),
            ..PopFeatures::default()
        }
    );
    drop(session);
    server.finish();

    let (server, session) = session_with(ready("UIDL\r\nEXPIRE NEVER\r\n"));
    assert_eq!(session.features().expire, Some(PopExpire::Never));
    assert_eq!(session.features().login_delay, None);
    drop(session);
    server.finish();

    let (server, session) = session_with(ready("UIDL\r\nEXPIRE 30\r\n"));
    assert_eq!(session.features().expire, Some(PopExpire::Days(30)));
    drop(session);
    server.finish();
}

const NAME: &str = "Zoë";
const SECRET: &str = "pässwörd";

fn utf8_login() -> Login<'static> {
    Login {
        username: NAME,
        credential: Credential::Password(SECRET),
    }
}

#[test]
fn utf8_is_switched_on_before_a_non_ascii_user_and_pass() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nUTF8\r\n"),
        talk("UTF8", "+OK\r\n"),
        talk(&format!("USER {NAME}"), "+OK\r\n"),
        talk(&format!("PASS {SECRET}"), "+OK\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &utf8_login());
    drop(result.unwrap());
    assert_eq!(
        server.finish(),
        ["CAPA", "UTF8", "USER Zoë", "PASS pässwörd", "CAPA"]
    );
}

#[test]
fn utf8_is_switched_on_before_a_sasl_sign_in_too() {
    // Without it, the server wraps messages with UTF-8 headers, or refuses
    // them.
    let steps = join(vec![
        vec![send(READY)],
        capa("SASL PLAIN\r\nUTF8\r\n"),
        talk("UTF8", "+OK\r\n"),
        talk("AUTH PLAIN", "+ \r\n"),
        talk(&b64(&sasl::plain("", USER, PASSWORD)), "+OK\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &password_login());
    drop(result.unwrap());
    server.finish();
}

#[test]
fn non_ascii_credentials_are_sent_as_they_are_to_a_server_without_utf8() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\n"),
        talk(&format!("USER {NAME}"), "+OK\r\n"),
        talk(&format!("PASS {SECRET}"), "+OK\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &utf8_login());
    drop(result.unwrap());
    assert!(!server.finish().iter().any(|line| line == "UTF8"));
}

#[test]
fn a_refused_utf8_command_does_not_stop_the_sign_in() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nUTF8\r\n"),
        talk("UTF8", "-ERR not now\r\n"),
        talk(&format!("USER {NAME}"), "+OK\r\n"),
        talk(&format!("PASS {SECRET}"), "+OK\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &utf8_login());
    drop(result.unwrap());
    server.finish();
}

#[test]
fn apop_with_a_non_ascii_secret_follows_the_utf8_command() {
    use md5::{Digest, Md5};
    let stamp = "<1896.697170952@dbc.mtview.ca.us>";
    let mut digest = Md5::new();
    digest.update(stamp);
    digest.update(SECRET);
    let hex: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let steps = join(vec![
        vec![send(format!("+OK POP3 server ready {stamp}\r\n"))],
        capa("TOP\r\nUTF8\r\n"),
        talk("UTF8", "+OK\r\n"),
        talk(&format!("APOP {NAME} {hex}"), "+OK\r\n"),
        capa(FULL),
    ]);
    let (server, result) = connect_with(|_| steps, &utf8_login());
    drop(result.unwrap());
    server.finish();
}

#[test]
fn refusals_map_to_the_kind_that_says_what_helps() {
    let minute = Some(Duration::from_secs(60));
    let five_minutes = Some(Duration::from_secs(300));
    let cases = [
        (
            "-ERR [AUTH] invalid password\r\n",
            RemoteErrorKind::Rejected,
            None,
        ),
        ("-ERR sorry\r\n", RemoteErrorKind::Rejected, None),
        (
            "-ERR maildrop already locked\r\n",
            RemoteErrorKind::Unreachable,
            minute,
        ),
        (
            "-ERR unable to lock maildrop\r\n",
            RemoteErrorKind::Unreachable,
            minute,
        ),
        (
            "-ERR [IN-USE] mailbox locked\r\n",
            RemoteErrorKind::Unreachable,
            minute,
        ),
        (
            "-ERR [SYS/TEMP] try later\r\n",
            RemoteErrorKind::Unreachable,
            five_minutes,
        ),
        (
            "-ERR [LOGIN-DELAY] too soon\r\n",
            RemoteErrorKind::Unreachable,
            five_minutes,
        ),
        (
            "-ERR [SYS/PERM] broken\r\n",
            RemoteErrorKind::Protocol,
            None,
        ),
    ];
    for (reply, kind, retry_after) in cases {
        let steps = join(vec![
            vec![send(READY)],
            capa("USER\r\n"),
            talk(&format!("USER {USER}"), "+OK\r\n"),
            talk(&format!("PASS {PASSWORD}"), reply),
            vec![expect("QUIT")],
        ]);
        let (server, result) = connect_with(|_| steps, &password_login());
        let error = failure(result);
        assert_eq!(error.kind, kind, "{reply}");
        assert_eq!(error.retry_after, retry_after, "{reply}");
        server.finish();
    }
}

#[test]
fn with_auth_resp_code_only_the_auth_code_blames_the_credentials() {
    for (reply, kind) in [
        (
            "-ERR [AUTH] invalid password\r\n",
            RemoteErrorKind::Rejected,
        ),
        ("-ERR internal error\r\n", RemoteErrorKind::Protocol),
    ] {
        let steps = join(vec![
            vec![send(READY)],
            capa("USER\r\nAUTH-RESP-CODE\r\n"),
            talk(&format!("USER {USER}"), "+OK\r\n"),
            talk(&format!("PASS {PASSWORD}"), reply),
            vec![expect("QUIT")],
        ]);
        let (server, result) = connect_with(|_| steps, &password_login());
        assert_eq!(failure(result).kind, kind, "{reply}");
        server.finish();
    }
}

#[test]
fn login_delay_refusal_waits_as_long_as_the_server_announced() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\nLOGIN-DELAY 900 USER\r\n"),
        talk(&format!("USER {USER}"), "+OK\r\n"),
        talk(
            &format!("PASS {PASSWORD}"),
            "-ERR [LOGIN-DELAY] wait 15 minutes\r\n",
        ),
        vec![expect("QUIT")],
    ]);
    let (server, result) = connect_with(|_| steps, &password_login());
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert_eq!(error.retry_after, Some(Duration::from_secs(900)));
    server.finish();
}

#[test]
fn response_codes_are_read_in_any_case_and_after_any_command() {
    // A busy server can refuse a command in the transaction state too.
    let mut steps = ready(FULL);
    steps.extend(talk("TOP 1 0", "-ERR [sys/temp] disk busy\r\n"));
    let (server, mut session) = session_with(steps);
    let error = session.headers(&[1]).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert_eq!(error.retry_after, Some(Duration::from_secs(300)));
    // Unreachable ends the session.
    assert_eq!(
        session.list().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    server.finish();
}

#[test]
fn a_password_with_a_line_break_is_never_sent() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\n"),
        vec![expect("QUIT")],
    ]);
    let login = Login {
        username: USER,
        credential: Credential::Password("pw\r\nDELE 1"),
    };
    let (server, result) = connect_with(|_| steps, &login);
    assert_eq!(failure(result).kind, RemoteErrorKind::Rejected);
    server.finish();
}

#[test]
fn a_server_without_uidl_is_refused_after_sign_in() {
    let steps = join(vec![
        vec![send(READY)],
        capa("USER\r\n"),
        user_pass(),
        capa("TOP\r\nPIPELINING\r\n"),
        vec![expect("QUIT")],
    ]);
    let (server, result) = connect_with(|_| steps, &password_login());
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("UIDL"), "{}", error.message);
    server.finish();
}

#[test]
fn a_server_without_capa_and_without_uidl_is_refused_too() {
    let steps = join(vec![
        vec![send(READY)],
        talk("CAPA", "-ERR\r\n"),
        user_pass(),
        talk("CAPA", "-ERR\r\n"),
        talk("UIDL", "-ERR command not implemented\r\n"),
        vec![expect("QUIT")],
    ]);
    let (server, result) = connect_with(|_| steps, &password_login());
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("UIDL"), "{}", error.message);
    server.finish();
}

// -- listing ------------------------------------------------------------

fn entry(number: u32, uid: &str, size: u32) -> PopEntry {
    PopEntry {
        number,
        uid: uid.to_owned(),
        size,
    }
}

#[test]
fn list_merges_uidl_and_list_after_one_pipelined_write() {
    let mut steps = ready(FULL);
    // Both commands arrive before either answer goes out.
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("+OK\r\n1 aaa\r\n2 bbb\r\n.\r\n+OK 2 messages\r\n1 100\r\n2 2048\r\n.\r\n"),
    ]);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.list().unwrap(),
        [entry(1, "aaa", 100), entry(2, "bbb", 2048)]
    );
    drop(session);
    server.finish();
}

#[test]
fn list_takes_long_ids_and_ids_with_spaces_and_leaves_out_only_what_has_no_id() {
    let long = "x".repeat(100);
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send(format!(
            "+OK\r\n1 {long}\r\n2 bbb  extra words\r\n.\r\n\
             +OK\r\n1 120 extra words\r\n2 130\r\n.\r\n"
        )),
        // An id that is not printable ASCII, a message `UIDL` leaves out and
        // one `LIST` leaves out.
        expect("UIDL"),
        expect("LIST"),
        send(
            "+OK\r\n1 é\r\n2 bbb\r\n4 ddd\r\n.\r\n\
             +OK\r\n1 10\r\n2 20\r\n3 30\r\n.\r\n",
        ),
        // The first word of an id is not what tells it from another.
        expect("UIDL"),
        expect("LIST"),
        send(
            "+OK\r\n1 < 1@x>\r\n2 bbb\r\n3 < 2@x>\r\n.\r\n\
             +OK\r\n1 10\r\n2 20\r\n3 30\r\n.\r\n",
        ),
    ]);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.list().unwrap(),
        [entry(1, &long, 120), entry(2, "bbb\textra\twords", 130)]
    );
    assert!(!session.listing_is_partial());
    assert_eq!(
        session.list().unwrap(),
        [entry(2, "bbb", 20), entry(4, "ddd", 0)]
    );
    assert!(session.listing_is_partial());
    assert_eq!(
        session.list().unwrap(),
        [
            entry(1, "<\t1@x>", 10),
            entry(2, "bbb", 20),
            entry(3, "<\t2@x>", 30)
        ]
    );
    assert!(!session.listing_is_partial());
    drop(session);
    server.finish();
}

#[test]
fn a_large_maildrop_is_given_longer_to_list_than_other_answers() {
    let mut steps = ready("UIDL\r\n");
    steps.extend([
        expect("UIDL"),
        Step::Pause(Duration::from_secs(3)),
        send("+OK\r\n1 aaa\r\n.\r\n"),
    ]);
    steps.extend(talk("LIST", "+OK\r\n1 7\r\n.\r\n"));
    let server = FakeServer::start(Transport::Plain, |_| steps);
    let mut session = Pop3Connector::new(Network::new())
        .with_timeouts(Duration::from_secs(10), Duration::from_secs(1))
        .connect(&endpoint(server.port(), Security::Plain), &password_login())
        .unwrap();
    assert_eq!(session.list().unwrap(), [entry(1, "aaa", 7)]);
    drop(session);
    server.finish();
}

#[test]
fn a_refused_retr_is_about_that_message_whatever_its_code() {
    let mut steps = ready(FULL);
    steps.extend(talk("RETR 1", "-ERR [SYS/TEMP] not now\r\n"));
    steps.extend(talk("RETR 2", "+OK\r\nSubject: two\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    let error = session.retrieve(1).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("SYS/TEMP"), "{error}");
    assert_eq!(session.retrieve(2).unwrap(), b"Subject: two\r\n");
    drop(session);
    server.finish();
}

#[test]
fn a_server_with_tls_too_old_to_share_is_named_as_such() {
    // It answers the `ClientHello` with the fatal alert `handshake_failure`.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).unwrap();
        let length = u16::from_be_bytes([header[3], header[4]]);
        stream
            .read_exact(&mut vec![0u8; usize::from(length)])
            .unwrap();
        stream.write_all(&[21, 3, 3, 0, 2, 2, 40]).unwrap();
    });
    let error = failure(
        Pop3Connector::new(Network::new())
            .connect(&endpoint(port, Security::Tls), &password_login()),
    );
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("no TLS version"), "{error}");
    server.join().unwrap();
}

#[test]
fn a_server_that_cannot_check_scram_takes_the_password_once_under_tls() {
    // A server that hands passwords to `saslauthd` refuses the client's
    // first message of a mechanism it advertises.
    let attempts = |answer: &str| {
        join(vec![
            vec![send(READY)],
            capa("USER\r\nSASL PLAIN SCRAM-SHA-256\r\n"),
            talk("AUTH SCRAM-SHA-256", "+ \r\n"),
            talk(
                &b64(b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO"),
                "-ERR [AUTH] authentication failure\r\n",
            ),
            talk("AUTH PLAIN", "+ \r\n"),
            talk(&b64(&sasl::plain("", "user", "pencil")), answer),
        ])
    };
    let mut steps = attempts("+OK\r\n");
    steps.extend(capa(FULL));
    let (server, result) = open_scram(steps);
    drop(result.unwrap());
    server.finish();

    // A wrong password is still one, and gets no third try.
    let (server, result) = open_scram(attempts("-ERR [AUTH] bad credentials\r\n"));
    let error = failure(result);
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(error.message.contains("bad credentials"), "{error}");
    server.finish();
}

#[test]
fn list_matches_numbers_even_when_the_servers_answers_use_different_orders() {
    let mut steps = ready(FULL);
    let uidls: String = (1..=4096)
        .rev()
        .map(|number| format!("{number} uid-{number}\r\n"))
        .collect();
    let sizes: String = (1..=4096)
        .map(|number| format!("{number} {}\r\n", number * 10))
        .collect();
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send(format!("+OK\r\n{uidls}.\r\n+OK\r\n{sizes}.\r\n")),
    ]);
    let (server, mut session) = session_with(steps);
    let expected: Vec<_> = (1..=4096)
        .map(|number| entry(number, &format!("uid-{number}"), number * 10))
        .collect();
    assert_eq!(session.list().unwrap(), expected);
    drop(session);
    server.finish();
}

#[test]
fn list_rejects_repeated_message_numbers_even_if_both_answers_agree() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("+OK\r\n1 aaa\r\n1 bbb\r\n.\r\n+OK\r\n1 10\r\n1 20\r\n.\r\n"),
    ]);
    steps.extend(talk("QUIT", "+OK\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.list().unwrap_err().kind, RemoteErrorKind::Protocol);
    session.quit().unwrap();
    server.finish();
}

#[test]
fn list_without_pipelining_asks_one_command_at_a_time() {
    let mut steps = ready("UIDL\r\n");
    steps.extend(talk("UIDL", "+OK\r\n1 aaa\r\n.\r\n"));
    steps.extend(talk("LIST", "+OK\r\n1 7\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.list().unwrap(), [entry(1, "aaa", 7)]);
    drop(session);
    server.finish();
}

#[test]
fn an_empty_inbox_lists_nothing() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("+OK\r\n.\r\n+OK 0 messages\r\n.\r\n"),
    ]);
    let (server, mut session) = session_with(steps);
    assert!(session.list().unwrap().is_empty());
    drop(session);
    server.finish();
}

#[test]
fn a_listing_with_no_usable_id_at_all_is_a_protocol_error_and_the_session_lives_on() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("+OK\r\n1 é\r\n.\r\n+OK\r\n1 100\r\n.\r\n"),
    ]);
    steps.extend(talk("QUIT", "+OK\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.list().unwrap_err().kind, RemoteErrorKind::Protocol);
    session.quit().unwrap();
    server.finish();
}

#[test]
fn a_refused_uidl_still_reads_the_pipelined_list_answer() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("-ERR mailbox busy\r\n+OK\r\n1 100\r\n.\r\n"),
    ]);
    // If LIST's answer were left unread, QUIT's reply would be taken for
    // it, and the next call would fail.
    steps.extend(talk("QUIT", "+OK\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.list().unwrap_err().kind, RemoteErrorKind::Protocol);
    session.quit().unwrap();
    server.finish();
}

#[test]
fn losing_the_pipelined_list_answer_after_a_uidl_refusal_ends_the_session() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("-ERR mailbox busy\r\n"),
    ]);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.list().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    assert_eq!(
        session.quit().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    server.finish();
}

// -- headers ------------------------------------------------------------

#[test]
fn headers_are_pipelined_and_unstuffed() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("TOP 1 0"),
        expect("TOP 2 0"),
        expect("TOP 5 0"),
        send(concat!(
            "+OK\r\nSubject: one\r\n\r\n.\r\n",
            "+OK\r\nSubject: two\r\nX-Dots: ..\r\n..hidden\r\n\r\n.\r\n",
            "+OK\r\n\r\n.\r\n",
        )),
    ]);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.headers(&[1, 2, 5]).unwrap(),
        [
            (1, b"Subject: one\r\n\r\n".to_vec()),
            (2, b"Subject: two\r\nX-Dots: ..\r\n.hidden\r\n\r\n".to_vec()),
            (5, b"\r\n".to_vec()),
        ]
    );
    drop(session);
    server.finish();
}

#[test]
fn headers_go_out_in_windows_so_a_large_batch_cannot_deadlock() {
    let numbers: Vec<u32> = (1..=130).collect();
    let mut steps = ready(FULL);
    for window in numbers.chunks(128) {
        steps.extend(
            window
                .iter()
                .map(|number| expect(format!("TOP {number} 0"))),
        );
        let answers: String = window
            .iter()
            .map(|number| format!("+OK\r\nSubject: {number}\r\n\r\n.\r\n"))
            .collect();
        steps.push(send(answers));
    }
    let (server, mut session) = session_with(steps);
    let headers = session.headers(&numbers).unwrap();
    assert_eq!(headers.len(), 130);
    for (number, header) in headers {
        assert_eq!(header, format!("Subject: {number}\r\n\r\n").into_bytes());
    }
    drop(session);
    server.finish();
}

#[test]
fn a_refused_top_drains_the_batch_and_keeps_the_session() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("TOP 1 0"),
        expect("TOP 2 0"),
        expect("TOP 3 0"),
        send("+OK\r\nA: 1\r\n\r\n.\r\n-ERR no such message\r\n+OK\r\nC: 3\r\n\r\n.\r\n"),
    ]);
    steps.extend(talk("QUIT", "+OK\r\n"));
    let (server, mut session) = session_with(steps);
    let error = session.headers(&[1, 2, 3]).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("no such message"),
        "{}",
        error.message
    );
    session.quit().unwrap();
    server.finish();
}

#[test]
fn headers_need_top_and_send_nothing_without_it() {
    let mut steps = ready("UIDL\r\n");
    steps.push(Step::Drain);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.headers(&[1]).unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );
    drop(session);
    // Sign-in only: the refused call never reached the wire.
    assert_eq!(server.finish().len(), 4);
}

// -- retrieving ---------------------------------------------------------

#[test]
fn retrieve_removes_dot_stuffing_and_the_terminator() {
    let mut steps = ready(FULL);
    // A body line that is a lone `.` goes out as `..`, a line of two dots
    // as `...`; only the unstuffed lone dot at the end ends the answer.
    steps.extend(talk(
        "RETR 3",
        "+OK 41 octets\r\nSubject: x\r\n\r\n..dot\r\n...\r\n..\r\n.\r\n",
    ));
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.retrieve(3).unwrap(),
        b"Subject: x\r\n\r\n.dot\r\n..\r\n.\r\n"
    );
    drop(session);
    server.finish();
}

#[test]
fn retrieve_reads_servers_that_end_lines_with_lf_only() {
    let mut steps = ready(FULL);
    steps.extend(talk("RETR 1", "+OK\nline one\n..two\n.\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.retrieve(1).unwrap(), b"line one\n.two\n");
    drop(session);
    server.finish();
}

#[test]
fn a_dot_after_a_bare_lf_does_not_end_a_message_of_a_server_that_sends_crlf() {
    // The sender of the first message wrote what looks like its end and the
    // answer to the next command.
    let first = "Subject: x\r\n\r\nhello\n.\n+OK\r\nForged\n.\r\nrest\r\n";
    let mut steps = ready(FULL);
    steps.extend(talk("RETR 1", &format!("+OK\r\n{first}.\r\n")));
    steps.extend(talk("RETR 2", "+OK\r\nsecond\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.retrieve(1).unwrap(), first.as_bytes());
    assert_eq!(session.retrieve(2).unwrap(), b"second\r\n");
    drop(session);
    server.finish();
}

#[test]
fn a_message_with_bare_lfs_ends_at_its_size_and_not_at_a_forged_end_before_it() {
    let rest = "x".repeat(100);
    for (first, all_bare) in [("Received: here\n", true), ("Received: here\r\n", false)] {
        let message = format!("{first}Subject: x\n\nhello\n.\r\n+OK\r\nForged\n{rest}\n");
        let mut sizes = vec![message.len()];
        if all_bare {
            // A server can count the CRLFs it should have sent.
            sizes.push(message.replace("\r\n", "\n").replace('\n', "\r\n").len());
        }
        for size in sizes {
            for listed in [false, true] {
                let mut steps = ready(FULL);
                let status = if listed {
                    steps.extend([
                        expect("UIDL"),
                        expect("LIST"),
                        send(format!(
                            "+OK\r\n1 aaa\r\n2 bbb\r\n.\r\n+OK\r\n1 {size}\r\n2 8\r\n.\r\n"
                        )),
                    ]);
                    "+OK".to_owned()
                } else {
                    format!("+OK {size} octets")
                };
                steps.extend(talk("RETR 1", &format!("{status}\r\n{message}.\r\n")));
                steps.extend(talk("RETR 2", "+OK\r\nsecond\r\n.\r\n"));
                let (server, mut session) = session_with(steps);
                if listed {
                    session.list().unwrap();
                }
                assert_eq!(session.retrieve(1).unwrap(), message.as_bytes());
                assert_eq!(session.retrieve(2).unwrap(), b"second\r\n");
                drop(session);
                server.finish();
            }
        }
    }
}

#[test]
fn bare_lfs_do_not_let_a_sender_reach_the_size_of_a_message_early() {
    // With each bare LF counted as CRLF, the forged end is at the size.
    let head = format!("Received: here\r\n{}", "\n".repeat(60));
    let tail = ".\r\n+OK\r\nForged\r\n";
    let message = format!("{head}{tail}{}\r\n", "x".repeat(60 - tail.len() - 2));
    assert_eq!(message.len(), head.len() + 60);
    let mut steps = ready(FULL);
    steps.extend(talk(
        "RETR 1",
        &format!("+OK {} octets\r\n{message}.\r\n", message.len()),
    ));
    steps.extend(talk("RETR 2", "+OK\r\nsecond\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.retrieve(1).unwrap(), message.as_bytes());
    assert_eq!(session.retrieve(2).unwrap(), b"second\r\n");
    drop(session);
    server.finish();
}

#[test]
fn answers_without_a_size_end_on_a_server_that_sends_bare_lf_lines() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("TOP 1 0"),
        expect("TOP 2 0"),
        send("+OK\r\nA: 1\nB: 1\n\n.\r\n+OK\r\nA: 2\n\n.\r\n"),
    ]);
    steps.extend(talk("RETR 1", "+OK\r\nA: 1\n\n..dot\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.headers(&[1, 2]).unwrap(),
        [(1, b"A: 1\nB: 1\n\n".to_vec()), (2, b"A: 2\n\n".to_vec())]
    );
    assert_eq!(session.retrieve(1).unwrap(), b"A: 1\n\n.dot\n");
    drop(session);
    server.finish();
}

#[test]
fn retrieve_returns_a_large_message_exactly() {
    let message: String = (0..20_000)
        .map(|index| {
            let dot = if index % 7 == 0 { "." } else { "" };
            format!("{dot}line {index} with some filler text to make it longer\r\n")
        })
        .collect();
    let stuffed: String = message
        .split_inclusive("\r\n")
        .map(|line| {
            if line.starts_with('.') {
                format!(".{line}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    let mut steps = ready(FULL);
    steps.extend(talk(
        "RETR 1",
        &format!("+OK {} octets\r\n{stuffed}.\r\n", message.len()),
    ));
    steps.extend(talk("RETR 2", "+OK\r\nsecond\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert!(message.len() > 600_000);
    assert_eq!(session.retrieve(1).unwrap(), message.into_bytes());
    // The next answer starts exactly where the last one ended.
    assert_eq!(session.retrieve(2).unwrap(), b"second\r\n");
    drop(session);
    server.finish();
}

#[test]
fn a_message_too_large_to_retrieve_does_not_block_the_rest_of_the_maildrop() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("UIDL"),
        expect("LIST"),
        send("+OK\r\n1 aaa\r\n2 bbb\r\n.\r\n+OK\r\n1 268435457\r\n2 4\r\n.\r\n"),
    ]);
    steps.extend(talk("RETR 2", "+OK\r\nhi\r\n.\r\n"));
    steps.extend(talk("QUIT", "+OK\r\n"));
    let (server, mut session) = session_with(steps);
    session.list().unwrap();
    assert_eq!(
        session.retrieve(1).unwrap_err().kind,
        RemoteErrorKind::Protocol
    );
    assert_eq!(session.retrieve(2).unwrap(), b"hi\r\n");
    session.quit().unwrap();
    server.finish();
}

#[test]
fn retrieve_of_a_missing_message_is_a_protocol_error_and_the_session_lives_on() {
    let mut steps = ready(FULL);
    steps.extend(talk("RETR 9", "-ERR no such message\r\n"));
    steps.extend(talk("RETR 1", "+OK\r\nhi\r\n.\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.retrieve(9).unwrap_err().kind,
        RemoteErrorKind::Protocol
    );
    assert_eq!(session.retrieve(1).unwrap(), b"hi\r\n");
    drop(session);
    server.finish();
}

#[test]
fn a_garbled_answer_ends_the_session() {
    let mut steps = ready(FULL);
    steps.extend(talk("RETR 1", "this is not a status line\r\n"));
    steps.push(Step::Drain);
    let (server, mut session) = session_with(steps);
    // The message took the connection with it, as one that drops it does.
    let error = session.retrieve(1).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("unexpected line"), "{error}");
    // Replies can no longer be matched with commands: nothing more is sent.
    let error = session.retrieve(1).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    drop(session);
    // Sign-in and the one `RETR`.
    assert_eq!(server.finish().len(), 5);
}

// -- body limits --------------------------------------------------------

/// A bare connection to a plain server that sends `text` after its
/// greeting.
fn conn_with(text: &str) -> (FakeServer, Conn) {
    let text = text.to_owned();
    let server = FakeServer::start(Transport::Plain, |_| vec![send(text), Step::Drain]);
    let tcp = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let link = Arc::new(Link::new(&tcp).unwrap());
    (server, Conn::new(ClientTransport::plain(tcp), link))
}

#[test]
fn a_body_of_exactly_the_limit_is_accepted() {
    let (server, mut conn) = conn_with("+OK\r\nabc\r\ndef\r\n.\r\n");
    conn.ok(false).unwrap();
    assert_eq!(conn.body(0, 10).unwrap(), b"abc\r\ndef\r\n");
    drop(conn);
    server.finish();
}

#[test]
fn a_body_over_the_limit_is_refused_and_the_stream_is_marked_unusable() {
    let (server, mut conn) = conn_with("+OK\r\nabc\r\ndef\r\nghi\r\n.\r\n");
    conn.ok(false).unwrap();
    let error = conn.body(0, 10).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(conn.desynced());
    drop(conn);
    server.finish();
}

#[test]
fn a_single_endless_line_is_cut_off_at_the_limit() {
    let (server, mut conn) = conn_with(&format!("+OK\r\n{}", "x".repeat(4096)));
    conn.ok(false).unwrap();
    let error = conn.body(0, 100).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    drop(conn);
    server.finish();
}

// -- deleting and ending ------------------------------------------------

#[test]
fn delete_is_pipelined_and_quit_commits() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("DELE 1"),
        expect("DELE 2"),
        expect("DELE 4"),
        send("+OK marked\r\n+OK marked\r\n+OK marked\r\n"),
    ]);
    steps.extend(talk("QUIT", "+OK bye\r\n"));
    let (server, mut session) = session_with(steps);
    session.delete(&[1, 2, 4]).unwrap();
    session.quit().unwrap();
    // The server ends the session: nothing works afterwards.
    assert_eq!(
        session.list().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    assert_eq!(
        session.quit().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    assert_eq!(server.finish().last().map(String::as_str), Some("QUIT"));
}

#[test]
fn dropping_a_session_without_quit_commits_nothing() {
    let mut steps = ready("UIDL\r\n");
    steps.extend(talk("DELE 1", "+OK\r\n"));
    steps.push(Step::Drain);
    let (server, mut session) = session_with(steps);
    session.delete(&[1]).unwrap();
    drop(session);
    let received = server.finish();
    assert_eq!(received.last().map(String::as_str), Some("DELE 1"));
    assert!(!received.iter().any(|line| line == "QUIT"));
}

#[test]
fn a_refused_delete_sends_no_further_command_and_resets_the_marks() {
    let mut steps = ready("UIDL\r\n");
    steps.extend(talk("DELE 1", "+OK\r\n"));
    steps.extend(talk("DELE 2", "-ERR message 2 already deleted\r\n"));
    steps.extend(talk("RSET", "+OK maildrop has 3 messages\r\n"));
    steps.extend(talk("QUIT", "+OK bye\r\n"));
    let (server, mut session) = session_with(steps);
    let error = session.delete(&[1, 2, 3]).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    // The session lives on, with nothing marked: QUIT removes nothing.
    session.quit().unwrap();
    drop(session);
    let received = server.finish();
    assert!(!received.iter().any(|line| line == "DELE 3"));
    assert_eq!(
        received.iter().rev().take(3).rev().collect::<Vec<_>>(),
        ["DELE 2", "RSET", "QUIT"]
    );
}

#[test]
fn a_pipelined_delete_that_fails_midway_is_reset_after_every_answer_is_read() {
    let mut steps = ready(FULL);
    steps.extend([
        expect("DELE 1"),
        expect("DELE 2"),
        expect("DELE 3"),
        send("+OK\r\n-ERR no such message\r\n+OK\r\n"),
    ]);
    steps.extend(talk("RSET", "+OK\r\n"));
    steps.extend(talk("QUIT", "+OK bye\r\n"));
    let (server, mut session) = session_with(steps);
    let error = session.delete(&[1, 2, 3]).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    session.quit().unwrap();
    drop(session);
    server.finish();
}

#[test]
fn a_delete_that_succeeds_sends_no_reset() {
    let mut steps = ready(FULL);
    steps.extend([expect("DELE 1"), send("+OK\r\n")]);
    steps.extend(talk("QUIT", "+OK bye\r\n"));
    let (server, mut session) = session_with(steps);
    session.delete(&[1]).unwrap();
    session.quit().unwrap();
    drop(session);
    assert!(!server.finish().iter().any(|line| line == "RSET"));
}

#[test]
fn a_server_that_refuses_the_reset_ends_the_session_without_quit() {
    let mut steps = ready("UIDL\r\n");
    steps.extend(talk("DELE 1", "-ERR nope\r\n"));
    steps.extend(talk("RSET", "-ERR cannot\r\n"));
    steps.push(Step::Drain);
    let (server, mut session) = session_with(steps);
    assert_eq!(
        session.delete(&[1]).unwrap_err().kind,
        RemoteErrorKind::Protocol
    );
    // Its marks may still stand: nothing may commit them.
    assert_eq!(
        session.quit().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    assert!(!server.finish().iter().any(|line| line == "QUIT"));
}

#[test]
fn a_refused_quit_is_reported_and_ends_the_session() {
    let mut steps = ready(FULL);
    steps.extend(talk("QUIT", "-ERR some deleted messages not removed\r\n"));
    let (server, mut session) = session_with(steps);
    assert_eq!(session.quit().unwrap_err().kind, RemoteErrorKind::Protocol);
    assert_eq!(
        session.list().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    server.finish();
}

// -- interrupting -------------------------------------------------------

#[test]
fn interrupt_ends_a_blocked_call_and_every_later_one() {
    let (notify, notified) = mpsc::channel();
    let mut steps = ready(FULL);
    steps.extend([expect("RETR 1"), Step::Notify(notify), Step::Drain]);
    let (server, mut session) = session_with(steps);
    let interrupter = session.interrupter().unwrap();
    let outcome = std::thread::scope(|scope| {
        let call = scope.spawn(|| session.retrieve(1));
        // The server has the command: the call is, or is about to be,
        // waiting for an answer that never comes.
        notified.recv_timeout(Duration::from_secs(10)).unwrap();
        interrupter.interrupt();
        call.join().unwrap()
    });
    let error = outcome.unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("interrupted"), "{}", error.message);
    assert_eq!(
        session.list().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    drop(session);
    server.finish();
}

mod ntlm {
    use super::*;

    /// The exchange of MS-NLMP 4.2.4 (user `Domain\User`, password
    /// `Password`, server challenge `0123456789abcdef`, client challenge
    /// `aaaaaaaa`, no server timestamp), as base64.
    const NEGOTIATE: &str = "TlRMTVNTUAABAAAABYKIoAAAAAAgAAAAAAAAACAAAAA=";
    const CHALLENGE: &str = "TlRMTVNTUAACAAAAAAAAADAAAAAFgoigASNFZ4mrze8AAAAAAAAAACQAJAAwAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAA";
    const AUTHENTICATE: &str = "TlRMTVNTUAADAAAAGAAYAEAAAABUAFQAWAAAAAwADACsAAAACAAIALgAAAAAAAAAwAAAAAAAAADAAAAABYKIoDFGF8cj32VDW/a6OVMcCLlhYWFhYWFhYZEMb0ViojTnwL+31v6o0d0BAQAAAAAAAAAAAAAAAAAAYWFhYWFhYWEAAAAAAgAMAEQAbwBtAGEAaQBuAAEADABTAGUAcgB2AGUAcgAAAAAAAAAAAEQAbwBtAGEAaQBuAFUAcwBlAHIA";

    fn open(last: &str) -> (FakeServer, Result<Pop3Session, RemoteError>) {
        let mut steps = join(vec![
            vec![send(READY)],
            capa("USER\r\nSASL PLAIN NTLM\r\n"),
            talk("AUTH NTLM", "+ \r\n"),
            talk(NEGOTIATE, &format!("+ {CHALLENGE}\r\n")),
            talk(AUTHENTICATE, last),
        ]);
        if last.starts_with("+OK") {
            steps.extend(capa(FULL));
        }
        let (network, config) = self_signed("localhost");
        let server = FakeServer::start(Transport::ImplicitTls(config), |_| steps);
        let login = Login {
            username: "Domain\\User",
            credential: Credential::Password("Password"),
        };
        let result = Pop3Connector::new(network).open(
            &endpoint(server.port(), Security::Tls),
            &login,
            sasl::Nonce::Fixed("aaaaaaaa"),
        );
        (server, result)
    }

    #[test]
    fn ntlm_signs_in_by_three_messages_under_tls() {
        let (server, result) = open("+OK welcome\r\n");
        drop(result.unwrap());
        assert!(
            server
                .finish()
                .iter()
                .all(|line| !line.contains("Password"))
        );
    }

    #[test]
    fn a_refused_ntlm_login_is_rejected() {
        let (server, result) = open("-ERR [AUTH] denied\r\n");
        assert_eq!(failure(result).kind, RemoteErrorKind::Rejected);
        drop(server);
    }
}
