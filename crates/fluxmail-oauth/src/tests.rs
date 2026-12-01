use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_engine::{AuthErrorKind, Authorizer, Clock, PendingGrant, Token, TokenPurpose};
use fluxmail_proto::OAuthProvider::{Google, Microsoft, Yahoo};

use crate::fake::FakeToken;
use crate::pkce::{Pkce, challenge_of};
use crate::{ClientConfig, OAuthAuthorizer, OAuthClients, id_token, redirect};

const NOW: i64 = 1_800_000_000;
const WAIT: Duration = Duration::from_secs(10);

const MICROSOFT_MAIL_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All \
     https://outlook.office.com/POP.AccessAsUser.All \
     https://outlook.office.com/SMTP.Send offline_access openid email";
const MICROSOFT_GRAPH_SCOPE: &str = "https://graph.microsoft.com/Mail.ReadWrite \
     https://graph.microsoft.com/Mail.Send \
     https://graph.microsoft.com/MailboxSettings.Read offline_access openid email";

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

fn client(id: &str, secret: Option<&str>) -> Option<ClientConfig> {
    Some(ClientConfig {
        client_id: id.to_owned(),
        client_secret: secret.map(str::to_owned),
    })
}

fn clients() -> OAuthClients {
    OAuthClients {
        google: client("google-id", Some("google-secret")),
        microsoft: client("ms-id", None),
        microsoft_tenant: None,
        yahoo: client("yahoo-id", Some("yahoo-secret")),
    }
}

fn authorizer(clients: OAuthClients, token_url: String) -> OAuthAuthorizer {
    OAuthAuthorizer::with_token_url(clients, Arc::new(TestClock(AtomicI64::new(NOW))), token_url)
}

fn harness() -> (FakeToken, OAuthAuthorizer) {
    let server = FakeToken::start();
    let auth = authorizer(clients(), server.url());
    (server, auth)
}

/// A sign-in under way, and the parameters of its authorization address.
struct Begun {
    pending: Box<dyn PendingGrant>,
    params: HashMap<String, String>,
}

impl Begun {
    fn redirect_uri(&self) -> String {
        self.params["redirect_uri"].clone()
    }

    fn state(&self) -> String {
        self.params["state"].clone()
    }

    /// The address the provider redirects the browser to, with `query`.
    fn redirect(&self, query: &str) -> String {
        format!("{}?{query}", self.redirect_uri())
    }

    /// The query of a good answer.
    fn answer(&self, code: &str) -> String {
        format!("code={code}&state={}", self.state())
    }
}

fn query_params(url: &str) -> HashMap<String, String> {
    redirect::pairs(redirect::query_of(url).unwrap()).collect()
}

fn begin(
    auth: &OAuthAuthorizer,
    provider: fluxmail_proto::OAuthProvider,
    purpose: TokenPurpose,
) -> Begun {
    let pending = auth.begin(provider, purpose, None).unwrap();
    let params = query_params(pending.url());
    Begun { pending, params }
}

/// What a browser does: sends `request` (a request line) to the port of
/// `redirect_uri` and reads the answer as (status line, body).
fn browser(redirect_uri: &str, request: &str) -> (String, String) {
    let port: u16 = redirect_uri
        .trim_start_matches("http://")
        .split_once('/')
        .unwrap()
        .0
        .rsplit_once(':')
        .unwrap()
        .1
        .parse()
        .unwrap();
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream
        .write_all(format!("{request}\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes())
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_owned(), body.to_owned())
}

fn visit(redirect_uri: &str, query: &str) -> (String, String) {
    browser(redirect_uri, &format!("GET /?{query} HTTP/1.1"))
}

fn jwt(claims: &str) -> String {
    format!(
        "{}.{}.signature",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#),
        URL_SAFE_NO_PAD.encode(claims)
    )
}

const TOKENS: &str = r#"{"access_token":"access-1","expires_in":3599,"refresh_token":"refresh-1","token_type":"Bearer"}"#;

// --- the authorization address ---

#[test]
fn authorization_addresses_carry_each_providers_endpoint_scope_and_parameters() {
    let (_server, auth) = harness();
    let cases = [
        (
            Google,
            TokenPurpose::Mail,
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://mail.google.com/ openid email",
            "google-id",
            "http://127.0.0.1:",
        ),
        (
            Microsoft,
            TokenPurpose::Mail,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            MICROSOFT_MAIL_SCOPE,
            "ms-id",
            "http://localhost:",
        ),
        (
            Microsoft,
            TokenPurpose::Graph,
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            MICROSOFT_GRAPH_SCOPE,
            "ms-id",
            "http://localhost:",
        ),
        (
            Yahoo,
            TokenPurpose::Mail,
            "https://api.login.yahoo.com/oauth2/request_auth",
            "mail-w openid email",
            "yahoo-id",
            "http://localhost:",
        ),
    ];
    for (provider, purpose, endpoint, scope, client_id, redirect_prefix) in cases {
        let pending = auth
            .begin(provider, purpose, Some(" me@example.com "))
            .unwrap();
        let url = pending.url();
        assert!(url.starts_with(&format!("{endpoint}?")), "{url}");
        let params = query_params(url);
        assert_eq!(params["response_type"], "code", "{url}");
        assert_eq!(params["client_id"], client_id, "{url}");
        assert_eq!(params["scope"], scope, "{url}");
        assert_eq!(params["login_hint"], "me@example.com", "{url}");
        assert_eq!(params["code_challenge_method"], "S256", "{url}");
        assert_eq!(params["code_challenge"].len(), 43, "{url}");
        assert!(params["state"].len() >= 43, "{url}");
        let redirect_uri = &params["redirect_uri"];
        assert!(redirect_uri.starts_with(redirect_prefix), "{redirect_uri}");
        assert!(redirect_uri.ends_with('/'), "{redirect_uri}");
        let google = provider == Google;
        assert_eq!(
            params.get("access_type").map(String::as_str),
            google.then_some("offline"),
            "{url}"
        );
        assert_eq!(
            params.get("prompt").map(String::as_str),
            google.then_some("consent"),
            "{url}"
        );
    }
}

#[test]
fn the_scope_is_percent_encoded_with_spaces_as_percent_20() {
    let (_server, auth) = harness();
    let pending = auth.begin(Google, TokenPurpose::Mail, None).unwrap();
    assert!(
        pending
            .url()
            .contains("scope=https%3A%2F%2Fmail.google.com%2F%20openid%20email&"),
        "{}",
        pending.url()
    );
    assert!(!pending.url().contains("login_hint"));
}

#[test]
fn every_sign_in_has_its_own_state_and_challenge() {
    let (_server, auth) = harness();
    let first = begin(&auth, Google, TokenPurpose::Mail);
    let second = begin(&auth, Google, TokenPurpose::Mail);
    assert_ne!(first.state(), second.state());
    assert_ne!(
        first.params["code_challenge"],
        second.params["code_challenge"]
    );
    assert_ne!(first.redirect_uri(), second.redirect_uri());
}

#[test]
fn the_microsoft_tenant_is_part_of_the_endpoint() {
    let server = FakeToken::start();
    let cases = [
        (None, "common"),
        (Some("  "), "common"),
        (Some("consumers"), "consumers"),
        (Some("contoso.onmicrosoft.com"), "contoso.onmicrosoft.com"),
        (Some("a/b"), "a%2Fb"),
    ];
    for (tenant, segment) in cases {
        let auth = authorizer(
            OAuthClients {
                microsoft_tenant: tenant.map(str::to_owned),
                ..clients()
            },
            server.url(),
        );
        let pending = auth.begin(Microsoft, TokenPurpose::Mail, None).unwrap();
        let expected =
            format!("https://login.microsoftonline.com/{segment}/oauth2/v2.0/authorize?");
        assert!(pending.url().starts_with(&expected), "{}", pending.url());
    }
}

#[test]
fn a_provider_without_a_client_is_not_configured() {
    let server = FakeToken::start();
    let none = authorizer(OAuthClients::default(), server.url());
    let blank = authorizer(
        OAuthClients {
            google: client("", Some("secret")),
            ..OAuthClients::default()
        },
        server.url(),
    );
    for auth in [&none, &blank] {
        let error = auth.begin(Google, TokenPurpose::Mail, None).err().unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
        let error = auth.refresh(Google, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    for provider in [Microsoft, Yahoo] {
        let error = none
            .begin(provider, TokenPurpose::Mail, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn only_microsoft_has_graph() {
    let (server, auth) = harness();
    for provider in [Google, Yahoo] {
        let error = auth
            .begin(provider, TokenPurpose::Graph, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        let error = auth
            .refresh(provider, TokenPurpose::Graph, "r")
            .unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    }
    assert!(server.requests().is_empty());
}

// --- finishing a sign-in ---

#[test]
fn the_browser_redirect_finishes_a_blocked_wait() {
    let (server, auth) = harness();
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"access-1","expires_in":3599,"refresh_token":"refresh-1","id_token":"{}"}}"#,
            jwt(r#"{"email":"me@gmail.com","sub":"1"}"#)
        ),
    );
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let redirect_uri = begun.redirect_uri();
    let query = begun.answer("the-code");
    let visitor = {
        let redirect_uri = redirect_uri.clone();
        thread::spawn(move || visit(&redirect_uri, &query))
    };
    let grant = begun.pending.wait(WAIT).unwrap();
    let (status, page) = visitor.join().unwrap();
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(page.contains("close this window"), "{page}");
    assert!(!page.contains("the-code"));

    assert_eq!(grant.refresh_token, "refresh-1");
    assert_eq!(
        grant.token,
        Token {
            access_token: "access-1".to_owned(),
            expires_at: NOW + 3599,
        }
    );
    assert_eq!(grant.email.as_deref(), Some("me@gmail.com"));

    let request = server.last();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/token");
    assert_eq!(request.get("grant_type"), Some("authorization_code"));
    assert_eq!(request.get("code"), Some("the-code"));
    assert_eq!(request.get("redirect_uri"), Some(redirect_uri.as_str()));
    assert_eq!(request.get("client_id"), Some("google-id"));
    assert_eq!(request.get("client_secret"), Some("google-secret"));
    assert_eq!(request.get("scope"), None);
    let verifier = request.get("code_verifier").unwrap();
    assert_eq!(challenge_of(verifier), begun.params["code_challenge"]);
}

#[test]
fn an_early_redirect_waits_for_the_wait() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let (status, _) = visit(&begun.redirect_uri(), &begun.answer("c"));
    assert_eq!(status, "HTTP/1.1 200 OK");
    let grant = begun.pending.wait(WAIT).unwrap();
    assert_eq!(grant.refresh_token, "refresh-1");
    assert_eq!(grant.email, None);
}

#[test]
fn a_finished_sign_in_cannot_be_finished_again() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    visit(&begun.redirect_uri(), &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
    let error = begun.pending.wait(Duration::ZERO).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_pasted_redirect_completes_the_sign_in() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    // Percent-escapes, a fragment and padding whitespace, as pasted.
    let pasted = format!(
        "  {}&scope=email%20profile#ignored \n",
        begun.redirect(&begun.answer("4%2F0Ab+Cd"))
    );
    let grant = begun.pending.complete(&pasted).unwrap();
    assert_eq!(grant.refresh_token, "refresh-1");
    assert_eq!(server.last().get("code"), Some("4/0Ab Cd"));
}

#[test]
fn microsoft_token_requests_name_the_scope_and_send_no_secret() {
    let (server, auth) = harness();
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"graph-token","expires_in":"3600","refresh_token":"r","id_token":"{}"}}"#,
            jwt(r#"{"preferred_username":"me@outlook.com"}"#)
        ),
    );
    let mut begun = begin(&auth, Microsoft, TokenPurpose::Graph);
    let grant = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@outlook.com"));
    assert_eq!(grant.token.expires_at, NOW + 3600);
    let request = server.last();
    assert_eq!(request.get("scope"), Some(MICROSOFT_GRAPH_SCOPE));
    assert_eq!(request.get("client_id"), Some("ms-id"));
    assert_eq!(request.get("client_secret"), None);
}

#[test]
fn a_missing_lifetime_defaults_to_an_hour() {
    let (server, auth) = harness();
    server.reply(200, r#"{"access_token":"a","refresh_token":"r"}"#);
    let mut begun = begin(&auth, Yahoo, TokenPurpose::Mail);
    let grant = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
    assert_eq!(grant.token.expires_at, NOW + 3600);
}

#[test]
fn a_grant_without_a_refresh_token_is_invalid() {
    let (server, auth) = harness();
    server.reply(200, r#"{"access_token":"a","expires_in":60}"#);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid);
    assert!(error.message.contains("refresh token"), "{error}");
    assert!(error.message.starts_with("Google: "), "{error}");
}

#[test]
fn a_token_endpoint_refusal_fails_the_exchange_with_its_kind() {
    let (server, auth) = harness();
    server.reply(
        400,
        r#"{"error":"invalid_grant","error_description":"Bad code"}"#,
    );
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied);
    assert_eq!(error.message, "Google: invalid_grant: Bad code");
}

// --- redirects that are not a grant ---

#[test]
fn a_redirect_with_another_state_is_refused_and_may_be_retried() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    for forged in ["code=evil&state=other", "error=access_denied&state=other"] {
        let error = begun.pending.complete(&begun.redirect(forged)).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        assert!(error.message.contains("state"), "{error}");
    }
    let error = begun
        .pending
        .complete(&begun.redirect("code=evil"))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(server.requests().is_empty());
    // The genuine redirect still works.
    begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
}

#[test]
fn a_redirect_without_a_code_or_query_is_invalid() {
    let (server, auth) = harness();
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    for address in [
        begun.redirect_uri(),
        begun.redirect(&format!("state={}", begun.state())),
        begun.redirect(&format!("code=&state={}", begun.state())),
    ] {
        let error = begun.pending.complete(&address).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{address}: {error}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn a_declined_authorization_is_denied_for_good() {
    let (server, auth) = harness();
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let declined = begun.redirect(&format!(
        "error=access_denied&error_description=The+user+said+no&state={}",
        begun.state()
    ));
    let error = begun.pending.complete(&declined).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied);
    assert_eq!(error.message, "access_denied: The user said no");
    let error = begun.pending.complete(&declined).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(server.requests().is_empty());
}

#[test]
fn an_error_answer_without_a_state_is_believed() {
    let (_server, auth) = harness();
    let mut begun = begin(&auth, Microsoft, TokenPurpose::Mail);
    let error = begun
        .pending
        .complete(&begun.redirect("error=access_denied"))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
}

#[test]
fn provider_error_codes_map_to_error_kinds() {
    let (_server, auth) = harness();
    let cases = [
        ("interaction_required", AuthErrorKind::Denied),
        ("login_required", AuthErrorKind::Denied),
        ("unauthorized_client", AuthErrorKind::NotConfigured),
        ("temporarily_unavailable", AuthErrorKind::Unreachable),
        ("invalid_scope", AuthErrorKind::Invalid),
    ];
    for (code, kind) in cases {
        let mut begun = begin(&auth, Google, TokenPurpose::Mail);
        let error = begun
            .pending
            .complete(&begun.redirect(&format!("error={code}&state={}", begun.state())))
            .unwrap_err();
        assert_eq!(error.kind, kind, "{code}: {error}");
    }
}

// --- the loopback listener ---

#[test]
fn a_redirect_with_another_state_ends_a_waiting_sign_in() {
    let (server, auth) = harness();
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let (status, page) = visit(&begun.redirect_uri(), "code=evil&state=other");
    assert_eq!(status, "HTTP/1.1 400 Bad Request");
    assert!(!page.contains("evil"));
    let error = begun.pending.wait(WAIT).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(server.requests().is_empty());
    // The listener took its one request: the sign-in is over.
    let error = begun.pending.wait(Duration::ZERO).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
}

#[test]
fn a_declined_redirect_ends_a_waiting_sign_in_as_denied() {
    let (_server, auth) = harness();
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let query = format!("error=access_denied&state={}", begun.state());
    let (status, page) = visit(&begun.redirect_uri(), &query);
    assert_eq!(status, "HTTP/1.1 400 Bad Request");
    assert!(page.contains("did not complete"), "{page}");
    let error = begun.pending.wait(WAIT).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
}

#[test]
fn stray_requests_do_not_end_the_wait() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let redirect_uri = begun.redirect_uri();
    assert_eq!(
        browser(&redirect_uri, "GET /favicon.ico HTTP/1.1").0,
        "HTTP/1.1 404 Not Found"
    );
    assert_eq!(
        browser(&redirect_uri, "POST /?code=c HTTP/1.1").0,
        "HTTP/1.1 405 Method Not Allowed"
    );
    assert_eq!(
        browser(&redirect_uri, "GET / HTTP/1.1").0,
        "HTTP/1.1 400 Bad Request"
    );
    assert_eq!(
        browser(&redirect_uri, "GET /other?code=c HTTP/1.1").0,
        "HTTP/1.1 404 Not Found"
    );
    assert_eq!(
        browser(&redirect_uri, "GET /?a=b HTTP/1.1").0,
        "HTTP/1.1 400 Bad Request"
    );
    visit(&redirect_uri, &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
}

#[test]
fn a_silent_connection_only_delays_the_redirect() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let redirect_uri = begun.redirect_uri();
    let port: u16 = redirect_uri
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    // A browser's speculative connection: open, never a byte.
    let _silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    visit(&redirect_uri, &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
}

#[test]
fn a_wait_times_out_and_can_be_repeated() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let error = begun.pending.wait(Duration::from_millis(20)).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::TimedOut);
    assert!(error.message.contains("timed out"), "{error}");
    let error = begun.pending.wait(Duration::ZERO).unwrap_err();
    assert!(error.message.contains("timed out"), "{error}");
    // Still pending: the browser may come back after all.
    visit(&begun.redirect_uri(), &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
}

#[test]
fn an_interrupt_ends_a_blocked_wait_and_every_later_call() {
    let (server, auth) = harness();
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let interrupter = begun.pending.interrupter();
    let (go, ready) = mpsc::channel();
    let canceller = thread::spawn(move || {
        ready.recv().unwrap();
        interrupter.interrupt();
    });
    go.send(()).unwrap();
    // Far longer than the test may take: only the interrupt ends it.
    let error = begun.pending.wait(Duration::from_secs(600)).unwrap_err();
    canceller.join().unwrap();
    assert_eq!(error.kind, AuthErrorKind::Denied);
    assert!(error.message.contains("cancelled"), "{error}");

    let error = begun.pending.wait(Duration::ZERO).unwrap_err();
    assert!(error.message.contains("cancelled"), "{error}");
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(server.requests().is_empty());
}

#[test]
fn dropping_a_pending_sign_in_frees_its_port() {
    let (_server, auth) = harness();
    let begun = begin(&auth, Google, TokenPurpose::Mail);
    let port: u16 = begun
        .redirect_uri()
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    drop(begun);
    // The listener thread ends once woken; a port that is ours again can be
    // bound. Waking is asynchronous, so try until the thread has let go.
    let mut freed = false;
    for _ in 0..200_000 {
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            freed = true;
            break;
        }
        thread::yield_now();
    }
    assert!(freed, "port {port} is still held");
}

// --- refreshing ---

#[test]
fn refreshing_without_rotation_returns_no_new_refresh_token() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"access-2","expires_in":3600,"token_type":"Bearer"}"#,
    );
    let refreshed = auth
        .refresh(Google, TokenPurpose::Mail, "refresh-1")
        .unwrap();
    assert_eq!(
        refreshed.token,
        Token {
            access_token: "access-2".to_owned(),
            expires_at: NOW + 3600,
        }
    );
    assert_eq!(refreshed.refresh_token, None);
    let request = server.last();
    assert_eq!(request.method, "POST");
    assert_eq!(request.get("grant_type"), Some("refresh_token"));
    assert_eq!(request.get("refresh_token"), Some("refresh-1"));
    assert_eq!(request.get("client_id"), Some("google-id"));
    assert_eq!(request.get("client_secret"), Some("google-secret"));
    assert_eq!(request.get("scope"), None);
    assert_eq!(request.get("redirect_uri"), None);

    // A provider that repeats the refresh token rotated nothing either.
    server.reply(
        200,
        r#"{"access_token":"access-3","expires_in":60,"refresh_token":"refresh-1"}"#,
    );
    let refreshed = auth
        .refresh(Google, TokenPurpose::Mail, "refresh-1")
        .unwrap();
    assert_eq!(refreshed.refresh_token, None);
}

#[test]
fn refreshing_with_rotation_returns_the_new_refresh_token() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"access-2","expires_in":3600,"refresh_token":"refresh-2"}"#,
    );
    let refreshed = auth
        .refresh(Microsoft, TokenPurpose::Mail, "refresh-1")
        .unwrap();
    assert_eq!(refreshed.refresh_token.as_deref(), Some("refresh-2"));
    assert_eq!(refreshed.token.access_token, "access-2");
    let request = server.last();
    // One Microsoft refresh token serves several resources: the scope picks
    // the one the access token is for.
    assert_eq!(request.get("scope"), Some(MICROSOFT_MAIL_SCOPE));
    assert_eq!(request.get("client_secret"), None);

    server.reply(
        200,
        r#"{"access_token":"graph","expires_in":3600,"refresh_token":"refresh-3"}"#,
    );
    auth.refresh(Microsoft, TokenPurpose::Graph, "refresh-2")
        .unwrap();
    assert_eq!(server.last().get("scope"), Some(MICROSOFT_GRAPH_SCOPE));
}

#[test]
fn a_yahoo_refresh_names_the_out_of_band_redirect() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"a","expires_in":3600,"refresh_token":"new"}"#,
    );
    let refreshed = auth.refresh(Yahoo, TokenPurpose::Mail, "old").unwrap();
    assert_eq!(refreshed.refresh_token.as_deref(), Some("new"));
    let request = server.last();
    assert_eq!(request.get("redirect_uri"), Some("oob"));
    assert_eq!(request.get("client_secret"), Some("yahoo-secret"));
}

#[test]
fn a_revoked_refresh_token_is_denied_with_the_first_line_of_the_reason() {
    let (server, auth) = harness();
    server.reply(
        400,
        r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked.\r\nTrace ID: 1f2e\r\nTimestamp: 2026-12-01"}"#,
    );
    let error = auth.refresh(Google, TokenPurpose::Mail, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied);
    assert_eq!(
        error.message,
        "Google: invalid_grant: Token has been expired or revoked."
    );
}

#[test]
fn token_endpoint_failures_map_to_error_kinds() {
    let (server, auth) = harness();
    let cases = [
        (400, r#"{"error":"invalid_grant"}"#, AuthErrorKind::Denied),
        (
            400,
            r#"{"error":"interaction_required","error_description":"MFA needed"}"#,
            AuthErrorKind::Denied,
        ),
        (
            401,
            r#"{"error":"invalid_client"}"#,
            AuthErrorKind::NotConfigured,
        ),
        (
            400,
            r#"{"error":"unauthorized_client"}"#,
            AuthErrorKind::NotConfigured,
        ),
        (
            400,
            r#"{"error":"invalid_request"}"#,
            AuthErrorKind::Invalid,
        ),
        (
            400,
            r#"{"error":"temporarily_unavailable"}"#,
            AuthErrorKind::Unreachable,
        ),
        (503, "upstream down", AuthErrorKind::Unreachable),
        // A server error is the server's, whatever it says.
        (
            500,
            r#"{"error":"invalid_grant"}"#,
            AuthErrorKind::Unreachable,
        ),
        (429, "slow down", AuthErrorKind::Unreachable),
        (400, "<html>nope</html>", AuthErrorKind::Invalid),
        (200, r#"{"token_type":"Bearer"}"#, AuthErrorKind::Invalid),
        (200, "not json", AuthErrorKind::Invalid),
        (200, r#"{"error":"invalid_grant"}"#, AuthErrorKind::Denied),
    ];
    for (status, body, kind) in cases {
        server.reply(status, body);
        let error = auth.refresh(Google, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, kind, "{status} {body}: {error}");
        assert!(error.message.starts_with("Google: "), "{error}");
    }
}

#[test]
fn a_token_endpoint_that_cannot_be_reached_is_unreachable() {
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}/token", closed.local_addr().unwrap());
    drop(closed);
    let auth = authorizer(clients(), url);
    let error = auth.refresh(Google, TokenPurpose::Mail, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
}

#[test]
fn the_registry_uses_https_token_endpoints_and_the_client_refuses_plain_http() {
    assert_eq!(
        crate::provider::spec(Microsoft, TokenPurpose::Graph, "common")
            .unwrap()
            .token_url,
        "https://login.microsoftonline.com/common/oauth2/v2.0/token"
    );
    assert_eq!(
        crate::provider::spec(Google, TokenPurpose::Mail, "common")
            .unwrap()
            .token_url,
        "https://oauth2.googleapis.com/token"
    );
    assert_eq!(
        crate::provider::spec(Yahoo, TokenPurpose::Mail, "common")
            .unwrap()
            .token_url,
        "https://api.login.yahoo.com/oauth2/get_token"
    );
    // The production client sends nothing to a plain-http endpoint: the
    // request would carry the client secret and the refresh token.
    let plain = crate::http::Http::new(true);
    let error = plain
        .token(
            "http://127.0.0.1:1/token",
            &[("grant_type", "refresh_token")],
        )
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    // The public constructor needs no test server to begin a sign-in.
    let auth = OAuthAuthorizer::new(clients(), Arc::new(TestClock(AtomicI64::new(NOW))));
    let pending = auth.begin(Google, TokenPurpose::Mail, None).unwrap();
    assert!(
        pending
            .url()
            .starts_with("https://accounts.google.com/o/oauth2/v2/auth?")
    );
}

#[test]
fn secrets_stay_out_of_debug_output() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"access-secret","expires_in":60,"refresh_token":"refresh-secret"}"#,
    );
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let grant = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
    let shown = format!("{grant:?} {:?}", clients());
    for secret in [
        "access-secret",
        "refresh-secret",
        "google-secret",
        "yahoo-secret",
    ] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains("google-id"));
}

// --- parts ---

#[test]
fn the_challenge_is_the_s256_of_the_verifier_per_rfc_7636() {
    assert_eq!(
        challenge_of("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let pkce = Pkce::generate().unwrap();
    assert_eq!(pkce.verifier.len(), 43);
    assert!(
        pkce.verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    assert_eq!(pkce.challenge, challenge_of(&pkce.verifier));
}

#[test]
fn the_email_comes_from_the_identity_token() {
    assert_eq!(
        id_token::email(&jwt(
            r#"{"email":"a@b.example","preferred_username":"c@d.example"}"#
        ))
        .as_deref(),
        Some("a@b.example")
    );
    assert_eq!(
        id_token::email(&jwt(r#"{"preferred_username":"c@d.example"}"#)).as_deref(),
        Some("c@d.example")
    );
    // A user name that is no address says nothing.
    assert_eq!(
        id_token::email(&jwt(r#"{"preferred_username":"jdoe"}"#)),
        None
    );
    assert_eq!(id_token::email(&jwt(r#"{"email":"@x"}"#)), None);
    assert_eq!(id_token::email(&jwt(r#"{"sub":"1"}"#)), None);
    // Padded payloads and garbage.
    let padded = format!(
        "h.{}=.s",
        URL_SAFE_NO_PAD.encode(r#"{"email":"p@q.example"}"#)
    );
    assert_eq!(id_token::email(&padded).as_deref(), Some("p@q.example"));
    assert_eq!(id_token::email("not-a-jwt"), None);
    assert_eq!(id_token::email("a.!!!.c"), None);
    assert_eq!(
        id_token::email(&format!("h.{}.s", URL_SAFE_NO_PAD.encode("[]"))),
        None
    );
}

#[test]
fn queries_round_trip_through_encoding() {
    let url = redirect::with_query(
        "https://example.test/auth",
        &[("a b", "x&y=z"), ("scope", "one two/three"), ("u", "é~-._")],
    );
    assert_eq!(
        url,
        "https://example.test/auth?a%20b=x%26y%3Dz&scope=one%20two%2Fthree&u=%C3%A9~-._"
    );
    let pairs: Vec<_> = redirect::pairs(redirect::query_of(&url).unwrap()).collect();
    assert_eq!(
        pairs,
        [
            ("a b".to_owned(), "x&y=z".to_owned()),
            ("scope".to_owned(), "one two/three".to_owned()),
            ("u".to_owned(), "é~-._".to_owned()),
        ]
    );
    assert_eq!(redirect::query_of("http://h/?a=1#f?b=2"), Some("a=1"));
    assert_eq!(redirect::query_of("http://h/#f"), None);
    let plus: Vec<_> = redirect::pairs("k=a+b&flag&&=v").collect();
    assert_eq!(
        plus,
        [
            ("k".to_owned(), "a b".to_owned()),
            ("flag".to_owned(), String::new()),
            (String::new(), "v".to_owned()),
        ]
    );
}
