use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use fluxmail_engine::{
    AuthErrorKind, Authorizer, Clock, DevicePoll, Grant, IdentityClaim, PendingDevice,
    PendingGrant, Token, TokenPurpose,
};
use fluxmail_net::Network;
use fluxmail_proto::OAuthProvider::{self, Aol, Fastmail, Google, Microsoft, Yahoo, Yandex};
use fluxmail_proto::{CustomOAuth, OAuthClientAuth, OAuthSasl};

use crate::fake::FakeToken;
use crate::pkce::{Pkce, challenge_of};
use crate::{ClientConfig, OAuthAuthorizer, OAuthClients, Redirect, id_token, redirect};

const NOW: i64 = 1_800_000_000;
const WAIT: Duration = Duration::from_secs(10);

const MICROSOFT_MAIL_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All \
     https://outlook.office.com/POP.AccessAsUser.All \
     https://outlook.office.com/SMTP.Send offline_access openid email";
const MICROSOFT_GRAPH_SCOPE: &str = "https://graph.microsoft.com/Mail.ReadWrite \
     https://graph.microsoft.com/Mail.ReadWrite.Shared \
     https://graph.microsoft.com/Mail.Send \
     https://graph.microsoft.com/Mail.Send.Shared \
     https://graph.microsoft.com/MailboxSettings.ReadWrite offline_access openid email";
/// What a Graph sign-in asks consent for: the mail scopes, then the contacts'.
const MICROSOFT_GRAPH_SIGN_IN_SCOPE: &str = "https://graph.microsoft.com/Mail.ReadWrite \
     https://graph.microsoft.com/Mail.ReadWrite.Shared \
     https://graph.microsoft.com/Mail.Send \
     https://graph.microsoft.com/Mail.Send.Shared \
     https://graph.microsoft.com/MailboxSettings.ReadWrite offline_access openid email \
     https://graph.microsoft.com/Contacts.ReadWrite \
     https://graph.microsoft.com/Contacts.ReadWrite.Shared";
const MICROSOFT_CONTACTS_SCOPE: &str = "https://graph.microsoft.com/Contacts.ReadWrite \
     https://graph.microsoft.com/Contacts.ReadWrite.Shared offline_access";
const GOOGLE_CONTACTS_SCOPE: &str = "https://www.googleapis.com/auth/contacts";

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

fn client(id: &str, secret: Option<&str>) -> Option<ClientConfig> {
    client_at(id, secret, Redirect::default())
}

fn client_at(id: &str, secret: Option<&str>, redirect: Redirect) -> Option<ClientConfig> {
    Some(ClientConfig {
        client_id: id.to_owned(),
        client_secret: secret.map(str::to_owned),
        redirect,
    })
}

fn clients() -> OAuthClients {
    OAuthClients {
        google: client("google-id", Some("google-secret")),
        microsoft: client("ms-id", None),
        microsoft_tenant: None,
        yahoo: client("yahoo-id", Some("yahoo-secret")),
        aol: client("aol-id", Some("aol-secret")),
        yandex: client("yandex-id", Some("yandex-secret")),
        fastmail: client("fastmail-id", None),
    }
}

fn authorizer(clients: OAuthClients, server: String) -> OAuthAuthorizer {
    OAuthAuthorizer::with_fake_server(clients, Arc::new(TestClock(AtomicI64::new(NOW))), server)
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
    let pending = auth.begin(&provider, purpose, None).unwrap();
    let params = query_params(pending.url());
    Begun { pending, params }
}

/// What a browser does: sends `request` (a request line) to the port of
/// `redirect_uri` and reads the answer as (status line, body).
fn browser(redirect_uri: &str, request: &str) -> (String, String) {
    browser_on(Ipv4Addr::LOCALHOST.into(), redirect_uri, request)
}

/// What a browser does when the redirect address names `localhost`: it
/// reaches whichever loopback interface (`ip`) the listener is on.
fn browser_on(ip: IpAddr, redirect_uri: &str, request: &str) -> (String, String) {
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
    let mut stream = TcpStream::connect((ip, port)).unwrap();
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

fn visit_on(ip: IpAddr, redirect_uri: &str, query: &str) -> (String, String) {
    browser_on(ip, redirect_uri, &format!("GET /?{query} HTTP/1.1"))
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
            "https://mail.google.com/ https://www.googleapis.com/auth/gmail.settings.basic https://www.googleapis.com/auth/contacts openid email",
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
            MICROSOFT_GRAPH_SIGN_IN_SCOPE,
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
        (
            Aol,
            TokenPurpose::Mail,
            "https://api.login.aol.com/oauth2/request_auth",
            "mail-w openid email",
            "aol-id",
            "http://localhost:",
        ),
        (
            Yandex,
            TokenPurpose::Mail,
            "https://oauth.yandex.com/authorize",
            "mail:imap_full mail:smtp login:email",
            "yandex-id",
            "http://127.0.0.1:",
        ),
        (
            Fastmail,
            TokenPurpose::Mail,
            "https://api.fastmail.com/oauth/authorize",
            FASTMAIL_SCOPES,
            "fastmail-id",
            "http://127.0.0.1:",
        ),
    ];
    for (provider, purpose, endpoint, scope, client_id, redirect_prefix) in cases {
        let pending = auth
            .begin(&provider, purpose, Some(" me@example.com "))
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
    let pending = auth.begin(&Google, TokenPurpose::Mail, None).unwrap();
    assert!(
        pending
            .url()
            .contains("scope=https%3A%2F%2Fmail.google.com%2F%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fgmail.settings.basic%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcontacts%20openid%20email&"),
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
        let pending = auth.begin(&Microsoft, TokenPurpose::Mail, None).unwrap();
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
        let error = auth.begin(&Google, TokenPurpose::Mail, None).err().unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
        let error = auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    for provider in [Microsoft, Yahoo, Aol, Yandex, Fastmail] {
        let error = none
            .begin(&provider, TokenPurpose::Mail, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn only_microsoft_has_graph() {
    let (server, auth) = harness();
    for provider in [Google, Yahoo, Aol, Yandex, Fastmail] {
        let error = auth
            .begin(&provider, TokenPurpose::Graph, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        let error = auth
            .refresh(&provider, TokenPurpose::Graph, "r")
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
    assert!(begun.pending.is_open());
    // The genuine redirect still works.
    begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
    assert!(!begun.pending.is_open());
}

#[test]
fn an_answer_of_the_provider_ends_the_sign_in_even_when_it_is_invalid() {
    let (server, auth) = harness();
    // The code was for this sign-in, but the exchange came to nothing.
    server.reply(200, "not json");
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(!begun.pending.is_open());

    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let refusal = format!("error=invalid_request&state={}", begun.state());
    let error = begun
        .pending
        .complete(&begun.redirect(&refusal))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(!begun.pending.is_open());

    let begun = begin(&auth, Google, TokenPurpose::Mail);
    assert!(begun.pending.is_open());
    begun.pending.interrupter().interrupt();
    assert!(!begun.pending.is_open());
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
fn a_redirect_that_is_not_the_answer_leaves_a_waiting_sign_in_open() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let no_code = format!("code=&state={}", begun.state());
    for query in [
        "code=evil&state=other",
        "error=access_denied&state=other",
        "code=evil",
        no_code.as_str(),
    ] {
        let (status, page) = visit(&begun.redirect_uri(), query);
        assert_eq!(status, "HTTP/1.1 400 Bad Request", "{query}");
        assert!(!page.contains("evil"), "{query}");
        let error = begun.pending.wait(Duration::ZERO).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::TimedOut, "{query}: {error}");
    }
    assert!(server.requests().is_empty());
    visit(&begun.redirect_uri(), &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
}

/// Calls `act` on a thread of its own, every few milliseconds, until the
/// returned sender is dropped.
fn repeat(mut act: impl FnMut() + Send + 'static) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    let (running, stopped) = mpsc::channel();
    let thread = thread::spawn(move || {
        while stopped.recv_timeout(Duration::from_millis(5)) == Err(mpsc::RecvTimeoutError::Timeout)
        {
            act();
        }
    });
    (running, thread)
}

#[test]
fn unrelated_requests_neither_prolong_the_wait_nor_hold_up_a_cancel() {
    let server = FakeToken::start();
    let port = free_port();
    let auth = authorizer_redirecting(Redirect::LoopbackPort(port), &server);
    let address = (Ipv4Addr::LOCALHOST, port.get());
    // One client keeps coming back with a stale redirect.
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let (running, stale) = repeat(move || {
        if let Ok(mut stream) = TcpStream::connect(address) {
            let request = b"GET /?code=c&state=stale HTTP/1.1\r\n\r\n";
            if stream.write_all(request).is_ok() {
                drop(stream.read_to_end(&mut Vec::new()));
            }
        }
    });
    let error = begun.pending.wait(Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::TimedOut, "{error}");
    begun.pending.interrupter().interrupt();
    let error = begun.pending.wait(WAIT).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    drop(running);
    stale.join().unwrap();

    // Another never finishes its request. The port is free after the cancel
    // all the same: the next sign-in begins on it.
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let mut slow = TcpStream::connect(address).unwrap();
    let (running, dripping) = repeat(move || drop(slow.write_all(b"G")));
    let error = begun.pending.wait(Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::TimedOut, "{error}");
    begun.pending.interrupter().interrupt();
    begin(&auth, Google, TokenPurpose::Mail);
    drop(running);
    dripping.join().unwrap();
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
fn the_page_speaks_the_browsers_language() {
    let (server, auth) = harness();
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let redirect_uri = begun.redirect_uri();
    let ask = |query: &str, languages: &str| {
        let request = format!("GET /?{query} HTTP/1.1\r\naccept-language: {languages}");
        browser(&redirect_uri, &request).1
    };
    let stale = ask("code=c&state=stale", "en-US,en;q=0.9,zh;q=0.8");
    assert!(stale.contains("lang=\"en\""), "{stale}");
    let answer = ask(&begun.answer("c"), "zh-CN,zh;q=0.9,en;q=0.8");
    assert!(answer.contains("lang=\"zh-CN\""), "{answer}");
    assert!(answer.contains("授权已完成"), "{answer}");
    begun.pending.wait(WAIT).unwrap();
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
        .refresh(&Google, TokenPurpose::Mail, "refresh-1")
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
        .refresh(&Google, TokenPurpose::Mail, "refresh-1")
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
        .refresh(&Microsoft, TokenPurpose::Mail, "refresh-1")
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
    auth.refresh(&Microsoft, TokenPurpose::Graph, "refresh-2")
        .unwrap();
    assert_eq!(server.last().get("scope"), Some(MICROSOFT_GRAPH_SCOPE));
}

#[test]
fn the_graph_contacts_scopes_are_consented_at_sign_in_and_only_the_contacts_token_names_them() {
    let (server, auth) = harness();
    // Mail refreshes never name the contacts: a grant made before they were
    // asked for still refreshes (Entra refuses a scope it never consented to).
    server.reply(
        200,
        r#"{"access_token":"graph","expires_in":3600,"refresh_token":"r2"}"#,
    );
    auth.refresh(&Microsoft, TokenPurpose::Graph, "r").unwrap();
    assert_eq!(server.last().get("scope"), Some(MICROSOFT_GRAPH_SCOPE));
    server.reply(
        200,
        r#"{"access_token":"contacts","expires_in":3600,"refresh_token":"r3"}"#,
    );
    auth.refresh(&Microsoft, TokenPurpose::GraphContacts, "r2")
        .unwrap();
    assert_eq!(server.last().get("scope"), Some(MICROSOFT_CONTACTS_SCOPE));
    // The code exchange of a Graph sign-in names the mail scopes too, not
    // the consent-only ones.
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"graph-token","expires_in":"3600","refresh_token":"r","id_token":"{}"}}"#,
            jwt(r#"{"preferred_username":"me@outlook.com"}"#)
        ),
    );
    let mut begun = begin(&auth, Microsoft, TokenPurpose::Graph);
    assert_eq!(begun.params["scope"], MICROSOFT_GRAPH_SIGN_IN_SCOPE);
    begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap();
    assert_eq!(server.last().get("scope"), Some(MICROSOFT_GRAPH_SCOPE));
}

#[test]
fn only_microsoft_has_graph_contacts() {
    let (server, auth) = harness();
    for provider in [Google, Yahoo, Aol, Yandex, Fastmail] {
        let error = auth
            .begin(&provider, TokenPurpose::GraphContacts, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        let error = auth
            .refresh(&provider, TokenPurpose::GraphContacts, "r")
            .unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn a_google_grant_without_the_contacts_scope_still_serves_mail() {
    let (server, auth) = harness();
    server.reply(
        200,
        &answer_with_scope(&format!(
            "https://mail.google.com/ {GOOGLE_SETTINGS_SCOPE} openid"
        )),
    );
    auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap();
    let mail = query_params(auth.begin(&Google, TokenPurpose::Mail, None).unwrap().url());
    assert!(
        mail["scope"].contains(GOOGLE_CONTACTS_SCOPE),
        "{}",
        mail["scope"]
    );
}

#[test]
fn a_yahoo_refresh_names_the_out_of_band_redirect() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"a","expires_in":3600,"refresh_token":"new"}"#,
    );
    let refreshed = auth.refresh(&Yahoo, TokenPurpose::Mail, "old").unwrap();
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
    let error = auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap_err();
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
        let error = auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, kind, "{status} {body}: {error}");
        assert!(error.message.starts_with("Google: "), "{error}");
    }
}

#[test]
fn a_token_endpoint_that_cannot_be_reached_is_unreachable() {
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let auth = authorizer(clients(), url);
    let error = auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
}

#[test]
fn the_registry_uses_https_token_endpoints_and_the_client_refuses_plain_http() {
    assert_eq!(
        crate::provider::spec(&Microsoft, TokenPurpose::Graph, "common")
            .unwrap()
            .token_url,
        "https://login.microsoftonline.com/common/oauth2/v2.0/token"
    );
    assert_eq!(
        crate::provider::spec(&Google, TokenPurpose::Mail, "common")
            .unwrap()
            .token_url,
        "https://oauth2.googleapis.com/token"
    );
    assert_eq!(
        crate::provider::spec(&Yahoo, TokenPurpose::Mail, "common")
            .unwrap()
            .token_url,
        "https://api.login.yahoo.com/oauth2/get_token"
    );
    // The production client sends nothing to a plain-http endpoint: the
    // request would carry the client secret and the refresh token.
    let plain = crate::http::Http::new(&Network::new(), true);
    let error = plain
        .token(
            "http://127.0.0.1:1/token",
            &[("grant_type", "refresh_token")],
            None,
        )
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    // The public constructor needs no test server to begin a sign-in.
    let auth = OAuthAuthorizer::new(
        clients(),
        &Network::new(),
        Arc::new(TestClock(AtomicI64::new(NOW))),
    );
    let pending = auth.begin(&Google, TokenPurpose::Mail, None).unwrap();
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
    assert!(matches!(
        id_token::claim(&jwt(
            r#"{"email":"a@b.example","preferred_username":"c@d.example"}"#
        )),
        IdentityClaim::Address(email) if email == "a@b.example"
    ));
    assert!(matches!(
        id_token::claim(&jwt(r#"{"preferred_username":"c@d.example"}"#)),
        IdentityClaim::Address(email) if email == "c@d.example"
    ));
    for payload in [
        r#"{"preferred_username":"jdoe"}"#,
        r#"{"email":"@x"}"#,
        r#"{"sub":"1"}"#,
    ] {
        assert!(matches!(
            id_token::claim(&jwt(payload)),
            IdentityClaim::Lookup
        ));
    }
    let padded = format!(
        "h.{}=.s",
        URL_SAFE_NO_PAD.encode(r#"{"email":"p@q.example"}"#)
    );
    assert!(matches!(
        id_token::claim(&padded),
        IdentityClaim::Address(email) if email == "p@q.example"
    ));
    for token in ["not-a-jwt", "a.!!!.c", &jwt(r#"["p@q.example"]"#)] {
        assert!(matches!(id_token::claim(token), IdentityClaim::Rejected));
    }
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
    // An endpoint's own query stays, and the parameters join it.
    assert_eq!(
        redirect::with_query(
            "https://example.test/auth?p=policy1",
            &[("response_type", "code"), ("scope", "mail")],
        ),
        "https://example.test/auth?p=policy1&response_type=code&scope=mail"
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

// --- redirects the app does not listen for, and where it listens ---

const APP_REDIRECT: &str = "com.example.fluxmail:/oauth2redirect";

fn authorizer_redirecting(google: Redirect, server: &FakeToken) -> OAuthAuthorizer {
    authorizer(
        OAuthClients {
            google: client_at("google-id", Some("google-secret"), google),
            ..clients()
        },
        server.url(),
    )
}

fn free_port() -> NonZeroU16 {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    NonZeroU16::new(probe.local_addr().unwrap().port()).unwrap()
}

#[test]
fn a_registered_redirect_address_is_sent_to_the_provider_and_completed_with_the_caught_redirect() {
    for uri in [APP_REDIRECT, "https://app.example.com/oauth2redirect"] {
        let server = FakeToken::start();
        server.reply(200, TOKENS);
        let auth = authorizer_redirecting(Redirect::Uri(uri.to_owned()), &server);
        let mut begun = begin(&auth, Google, TokenPurpose::Mail);
        assert_eq!(begun.redirect_uri(), uri);
        assert!(
            begun
                .pending
                .url()
                .starts_with("https://accounts.google.com/o/oauth2/v2/auth?")
        );

        // Nothing listens: a wait only runs out.
        let error = begun.pending.wait(Duration::from_millis(20)).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::TimedOut, "{error}");

        // A forged or stale redirect is refused before any request is made.
        let error = begun
            .pending
            .complete(&begun.redirect("code=evil&state=other"))
            .unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        assert!(error.message.contains("state"), "{error}");
        assert!(server.requests().is_empty());

        let grant = begun
            .pending
            .complete(&begun.redirect(&begun.answer("the-code")))
            .unwrap();
        assert_eq!(grant.refresh_token, "refresh-1");
        let request = server.last();
        assert_eq!(request.get("code"), Some("the-code"));
        assert_eq!(request.get("redirect_uri"), Some(uri));
    }
}

#[test]
fn an_interrupt_cancels_a_sign_in_that_has_no_listener() {
    let server = FakeToken::start();
    let auth = authorizer_redirecting(Redirect::Uri(APP_REDIRECT.to_owned()), &server);
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    begun.pending.interrupter().interrupt();
    let error = begun.pending.wait(WAIT).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    let error = begun
        .pending
        .complete(&begun.redirect(&begun.answer("c")))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(server.requests().is_empty());
}

#[test]
fn a_registered_redirect_that_is_no_app_address_is_not_configured() {
    let server = FakeToken::start();
    for uri in [
        "",
        "   ",
        "no-scheme",
        "http://127.0.0.1:8080/",
        "HTTP://localhost/",
        "1app:/cb",
        "my app:/cb",
        "app:/cb#fragment",
        "app:/c b",
    ] {
        let auth = authorizer_redirecting(Redirect::Uri(uri.to_owned()), &server);
        let error = auth.begin(&Google, TokenPurpose::Mail, None).err().unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{uri:?}: {error}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn a_registered_loopback_port_is_the_port_listened_on() {
    let server = FakeToken::start();
    server.reply(200, TOKENS);
    server.reply(200, TOKENS);
    let port = free_port();
    let auth = authorizer(
        OAuthClients {
            google: client_at(
                "google-id",
                Some("google-secret"),
                Redirect::LoopbackPort(port),
            ),
            microsoft: client_at("ms-id", None, Redirect::LoopbackPort(port)),
            ..clients()
        },
        server.url(),
    );
    let mut google = begin(&auth, Google, TokenPurpose::Mail);
    assert_eq!(google.redirect_uri(), format!("http://127.0.0.1:{port}/"));
    visit(&google.redirect_uri(), &google.answer("c"));
    google.pending.wait(WAIT).unwrap();
    assert_eq!(
        server.last().get("redirect_uri"),
        Some(format!("http://127.0.0.1:{port}/").as_str())
    );
    drop(google);

    // The same port, a moment later, for a provider that names `localhost`.
    let mut microsoft = begin(&auth, Microsoft, TokenPurpose::Mail);
    assert_eq!(
        microsoft.redirect_uri(),
        format!("http://localhost:{port}/")
    );
    visit(&microsoft.redirect_uri(), &microsoft.answer("c"));
    microsoft.pending.wait(WAIT).unwrap();
}

#[test]
fn the_page_of_a_replaced_sign_in_does_not_end_the_new_one_on_the_same_port() {
    let server = FakeToken::start();
    server.reply(200, TOKENS);
    let auth = authorizer_redirecting(Redirect::LoopbackPort(free_port()), &server);
    let first = begin(&auth, Google, TokenPurpose::Mail);
    first.pending.interrupter().interrupt();
    let mut second = begin(&auth, Google, TokenPurpose::Mail);
    assert_eq!(first.redirect_uri(), second.redirect_uri());
    // The person approves in the tab the first sign-in opened.
    let (status, _) = visit(&first.redirect_uri(), &first.answer("old"));
    assert_eq!(status, "HTTP/1.1 400 Bad Request");
    let error = second.pending.wait(Duration::ZERO).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::TimedOut, "{error}");
    assert!(server.requests().is_empty());

    let (status, _) = visit(&second.redirect_uri(), &second.answer("new"));
    assert_eq!(status, "HTTP/1.1 200 OK");
    second.pending.wait(WAIT).unwrap();
    assert_eq!(server.last().get("code"), Some("new"));
}

#[test]
fn a_sign_in_takes_the_fixed_port_over_from_the_one_it_interrupts() {
    let server = FakeToken::start();
    server.reply(200, TOKENS);
    let port = free_port();
    let auth = authorizer_redirecting(Redirect::LoopbackPort(port), &server);
    let first = begin(&auth, Google, TokenPurpose::Mail);
    // The browser's silent speculative connection keeps the listener busy,
    // so that it does not let go of the port at once.
    let _silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).unwrap();
    // Nothing tells when the listener has taken it: give it a moment.
    let (_sender, nothing) = mpsc::channel::<()>();
    nothing
        .recv_timeout(Duration::from_millis(100))
        .unwrap_err();
    first.pending.interrupter().interrupt();
    let mut second = begin(&auth, Google, TokenPurpose::Mail);
    visit(&second.redirect_uri(), &second.answer("c"));
    second.pending.wait(WAIT).unwrap();
}

#[test]
fn a_registered_loopback_port_that_is_taken_fails_instead_of_listening_elsewhere() {
    let server = FakeToken::start();
    let holder = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = NonZeroU16::new(holder.local_addr().unwrap().port()).unwrap();
    let auth = authorizer_redirecting(Redirect::LoopbackPort(port), &server);
    let error = auth.begin(&Google, TokenPurpose::Mail, None).err().unwrap();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
    assert!(
        error.message.contains(&format!("127.0.0.1:{port}")),
        "{error}"
    );
}

/// A host with no IPv4 loopback interface.
fn no_ipv4(addr: SocketAddr) -> io::Result<TcpListener> {
    if addr.is_ipv4() {
        Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "no IPv4 loopback",
        ))
    } else {
        TcpListener::bind(addr)
    }
}

#[test]
fn without_an_ipv4_loopback_the_listener_moves_to_ipv6_and_each_provider_gets_its_host() {
    // Needs `[::1]` on the machine running the tests.
    let server = FakeToken::start();
    server.reply(200, TOKENS);
    server.reply(200, TOKENS);
    let auth = authorizer(clients(), server.url()).with_bind(no_ipv4);

    // Google has both loopback literals on record.
    let mut google = begin(&auth, Google, TokenPurpose::Mail);
    let uri = google.redirect_uri();
    assert!(uri.starts_with("http://[::1]:"), "{uri}");
    assert!(uri.ends_with('/'), "{uri}");
    let (status, _) = visit_on(Ipv6Addr::LOCALHOST.into(), &uri, &google.answer("c"));
    assert_eq!(status, "HTTP/1.1 200 OK");
    google.pending.wait(WAIT).unwrap();
    assert_eq!(server.last().get("redirect_uri"), Some(uri.as_str()));

    // Microsoft's registration matches `localhost` and refuses `[::1]`: the
    // browser resolves the name to the interface that listens.
    let mut microsoft = begin(&auth, Microsoft, TokenPurpose::Mail);
    let uri = microsoft.redirect_uri();
    assert!(uri.starts_with("http://localhost:"), "{uri}");
    let (status, _) = visit_on(Ipv6Addr::LOCALHOST.into(), &uri, &microsoft.answer("c"));
    assert_eq!(status, "HTTP/1.1 200 OK");
    microsoft.pending.wait(WAIT).unwrap();
    assert_eq!(server.last().get("redirect_uri"), Some(uri.as_str()));
}

static IPV6_TRIED: AtomicBool = AtomicBool::new(false);

/// Another process holds the port on IPv4.
fn ipv4_in_use(addr: SocketAddr) -> io::Result<TcpListener> {
    if addr.is_ipv4() {
        Err(io::Error::new(io::ErrorKind::AddrInUse, "in use"))
    } else {
        IPV6_TRIED.store(true, Ordering::SeqCst);
        TcpListener::bind(addr)
    }
}

fn no_loopback(_: SocketAddr) -> io::Result<TcpListener> {
    Err(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        "no loopback",
    ))
}

#[test]
fn a_taken_ipv4_port_does_not_move_the_listener_and_no_loopback_at_all_fails() {
    let server = FakeToken::start();
    let taken = authorizer(clients(), server.url()).with_bind(ipv4_in_use);
    let error = taken
        .begin(&Google, TokenPurpose::Mail, None)
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
    assert!(error.message.contains("127.0.0.1"), "{error}");
    assert!(!IPV6_TRIED.load(Ordering::SeqCst));

    let none = authorizer(clients(), server.url()).with_bind(no_loopback);
    let error = none.begin(&Google, TokenPurpose::Mail, None).err().unwrap();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
    assert!(
        error.message.contains("IPv4") && error.message.contains("IPv6"),
        "{error}"
    );
}

// --- the device authorization grant ---

const DEVICE_REPLY: &str = r#"{"device_code":"dc-secret","user_code":"WDJB-MJHT","verification_uri":"https://microsoft.com/devicelogin","expires_in":900,"interval":5,"message":"To sign in, use a web browser"}"#;
const PENDING: &str = r#"{"error":"authorization_pending","error_description":"Not yet"}"#;
const SLOW_DOWN: &str = r#"{"error":"slow_down"}"#;

/// A server that plays the device authorization and token endpoints, and the
/// clock the authorizer reads.
fn device_harness() -> (FakeToken, Arc<TestClock>, OAuthAuthorizer) {
    let server = FakeToken::start();
    let clock = Arc::new(TestClock(AtomicI64::new(NOW)));
    let shared: Arc<dyn Clock> = Arc::<TestClock>::clone(&clock);
    let auth = OAuthAuthorizer::with_fake_server(clients(), shared, server.url())
        .with_device_url(server.url());
    (server, clock, auth)
}

fn begin_device(server: &FakeToken, auth: &OAuthAuthorizer) -> Box<dyn PendingDevice> {
    server.reply(200, DEVICE_REPLY);
    auth.begin_device(&Microsoft, TokenPurpose::Mail).unwrap()
}

fn assert_pending(poll: DevicePoll, seconds: u64) {
    match poll {
        DevicePoll::Pending { retry_after } => {
            assert_eq!(retry_after, Duration::from_secs(seconds));
        }
        DevicePoll::Approved(_) => panic!("approved, expected a pause of {seconds} s"),
    }
}

fn approved(poll: DevicePoll) -> Grant {
    match poll {
        DevicePoll::Approved(grant) => grant,
        DevicePoll::Pending { retry_after } => panic!("still pending for {retry_after:?}"),
    }
}

#[test]
fn a_device_sign_in_shows_the_code_and_polls_until_the_person_approves() {
    let (server, _clock, auth) = device_harness();
    let mut device = begin_device(&server, &auth);
    let request = server.last();
    assert_eq!(request.method, "POST");
    assert_eq!(request.get("client_id"), Some("ms-id"));
    assert_eq!(request.get("client_secret"), None);
    assert_eq!(request.get("scope"), Some(MICROSOFT_MAIL_SCOPE));

    let code = device.code();
    assert_eq!(code.user_code, "WDJB-MJHT");
    assert_eq!(code.verification_uri, "https://microsoft.com/devicelogin");
    assert_eq!(code.expires_at, NOW + 900);
    assert_eq!(code.interval, Duration::from_secs(5));

    server.reply(400, PENDING);
    assert_pending(device.poll().unwrap(), 5);
    let poll = server.last();
    assert_eq!(
        poll.get("grant_type"),
        Some("urn:ietf:params:oauth:grant-type:device_code")
    );
    assert_eq!(poll.get("device_code"), Some("dc-secret"));
    assert_eq!(poll.get("client_id"), Some("ms-id"));
    assert_eq!(poll.get("client_secret"), None);

    server.reply(
        200,
        &format!(
            r#"{{"access_token":"access-1","expires_in":3599,"refresh_token":"refresh-1","id_token":"{}"}}"#,
            jwt(r#"{"preferred_username":"me@outlook.com"}"#)
        ),
    );
    let grant = approved(device.poll().unwrap());
    assert_eq!(grant.refresh_token, "refresh-1");
    assert_eq!(grant.token.access_token, "access-1");
    assert_eq!(grant.token.expires_at, NOW + 3599);
    assert_eq!(grant.email.as_deref(), Some("me@outlook.com"));
}

#[test]
fn slow_down_adds_five_seconds_to_every_later_poll() {
    let (server, _clock, auth) = device_harness();
    let mut device = begin_device(&server, &auth);
    server.reply(400, SLOW_DOWN);
    assert_pending(device.poll().unwrap(), 10);
    server.reply(400, PENDING);
    assert_pending(device.poll().unwrap(), 10);
    server.reply(400, SLOW_DOWN);
    assert_pending(device.poll().unwrap(), 15);
    server.reply(200, TOKENS);
    assert_eq!(approved(device.poll().unwrap()).refresh_token, "refresh-1");
    // The code the person sees keeps its first interval.
    assert_eq!(device.code().interval, Duration::from_secs(5));
}

#[test]
fn the_interval_defaults_to_five_seconds_and_is_never_zero() {
    let (server, _clock, auth) = device_harness();
    for (reply, seconds) in [
        (
            r#"{"device_code":"d","user_code":"u","verification_uri":"https://v.example/","expires_in":600}"#,
            5,
        ),
        (
            r#"{"device_code":"d","user_code":"u","verification_uri":"https://v.example/","expires_in":"600","interval":"0"}"#,
            1,
        ),
        (
            r#"{"device_code":"d","user_code":"u","verification_uri":"https://v.example/","expires_in":600,"interval":"30"}"#,
            30,
        ),
    ] {
        server.reply(200, reply);
        let mut device = auth.begin_device(&Microsoft, TokenPurpose::Mail).unwrap();
        assert_eq!(device.code().interval, Duration::from_secs(seconds));
        assert_eq!(device.code().expires_at, NOW + 600);
        server.reply(400, PENDING);
        assert_pending(device.poll().unwrap(), seconds);
    }
}

#[test]
fn a_device_code_that_expired_is_told_from_one_that_was_declined() {
    let (server, clock, auth) = device_harness();
    for (code, kind) in [
        ("expired_token", AuthErrorKind::Expired),
        ("access_denied", AuthErrorKind::Denied),
        ("authorization_declined", AuthErrorKind::Denied),
    ] {
        let mut device = begin_device(&server, &auth);
        server.reply(400, &format!(r#"{{"error":"{code}"}}"#));
        let error = device.poll().err().unwrap();
        assert_eq!(error.kind, kind, "{code}: {error}");
        assert!(error.message.starts_with("Microsoft: "), "{error}");
    }

    // The clock passing the lifetime ends it without asking the provider.
    let mut device = begin_device(&server, &auth);
    let before = server.requests().len();
    clock.0.store(NOW + 900, Ordering::SeqCst);
    let error = device.poll().err().unwrap();
    assert_eq!(error.kind, AuthErrorKind::Expired, "{error}");
    assert!(error.message.contains("expired"), "{error}");
    assert_eq!(server.requests().len(), before);
}

#[test]
fn a_provider_hiccup_does_not_end_a_device_sign_in_but_a_refusal_does() {
    let (server, _clock, auth) = device_harness();
    let mut device = begin_device(&server, &auth);
    server.reply(503, "upstream down");
    assert_pending(device.poll().unwrap(), 5);
    server.reply(400, r#"{"error":"invalid_client"}"#);
    let error = device.poll().err().unwrap();
    assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");

    // A grant that cannot keep the account signed in is no grant.
    let mut device = begin_device(&server, &auth);
    server.reply(200, r#"{"access_token":"a","expires_in":60}"#);
    let error = device.poll().err().unwrap();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(error.message.contains("refresh token"), "{error}");
}

#[test]
fn a_provider_without_a_device_grant_for_mail_is_unsupported() {
    let (server, _clock, auth) = device_harness();
    for provider in [Google, Yahoo] {
        let error = auth
            .begin_device(&provider, TokenPurpose::Mail)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::Unsupported, "{error}");
    }
    assert!(server.requests().is_empty());

    let none = OAuthAuthorizer::new(
        OAuthClients::default(),
        &Network::new(),
        Arc::new(TestClock(AtomicI64::new(NOW))),
    );
    let error = none
        .begin_device(&Microsoft, TokenPurpose::Mail)
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
}

#[test]
fn a_bad_device_authorization_answer_is_refused() {
    let (server, _clock, auth) = device_harness();
    let cases = [
        (
            400,
            r#"{"error":"invalid_client"}"#,
            AuthErrorKind::NotConfigured,
        ),
        (
            200,
            r#"{"device_code":"d","user_code":"u","verification_uri":"http://v.example/","expires_in":600}"#,
            AuthErrorKind::Invalid,
        ),
        (
            200,
            r#"{"device_code":"d","verification_uri":"https://v.example/","expires_in":600}"#,
            AuthErrorKind::Invalid,
        ),
        (
            200,
            r#"{"device_code":"d","user_code":"u","verification_uri":"https://v.example/"}"#,
            AuthErrorKind::Invalid,
        ),
        (200, "not json", AuthErrorKind::Invalid),
        (503, "upstream down", AuthErrorKind::Unreachable),
    ];
    for (status, body, kind) in cases {
        server.reply(status, body);
        let error = auth
            .begin_device(&Microsoft, TokenPurpose::Mail)
            .err()
            .unwrap();
        assert_eq!(error.kind, kind, "{status} {body}: {error}");
        assert!(error.message.starts_with("Microsoft: "), "{error}");
    }
}

#[test]
fn the_device_endpoint_follows_the_microsoft_tenant_and_google_has_none() {
    assert_eq!(
        crate::provider::device_url(&Microsoft, "contoso.onmicrosoft.com").as_deref(),
        Some("https://login.microsoftonline.com/contoso.onmicrosoft.com/oauth2/v2.0/devicecode")
    );
    assert_eq!(crate::provider::device_url(&Google, "common"), None);
    assert_eq!(crate::provider::device_url(&Yahoo, "common"), None);
}

// --- providers with their own quirks ---

const FASTMAIL_SCOPES: &str = "urn:ietf:params:jmap:core urn:ietf:params:jmap:mail \
     urn:ietf:params:jmap:submission urn:ietf:params:jmap:vacationresponse \
     urn:ietf:params:jmap:sieve urn:ietf:params:jmap:quota urn:ietf:params:jmap:mdn \
     urn:ietf:params:jmap:websocket";
const GOOGLE_SETTINGS_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic";

/// Yandex's token answer: no identity token, and no scope list when all that
/// was asked for was granted.
const YANDEX_TOKENS: &str = r#"{"access_token":"y-access","expires_in":3600,"refresh_token":"y-refresh","token_type":"bearer"}"#;

/// A token answer that lists `scope`.
fn answer_with_scope(scope: &str) -> String {
    format!(
        r#"{{"access_token":"scoped","expires_in":3600,"refresh_token":"r","scope":"{scope}"}}"#
    )
}

fn complete(begun: &mut Begun) -> Result<fluxmail_engine::Grant, fluxmail_engine::AuthError> {
    let redirect = begun.redirect(&begun.answer("code"));
    begun.pending.complete(&redirect)
}

#[test]
fn a_yandex_sign_in_names_a_device_and_reads_the_address_from_its_user_info() {
    let (server, auth) = harness();
    server.reply(200, YANDEX_TOKENS);
    server.reply(
        200,
        r#"{"login":"me","default_email":"me@yandex.com","emails":["me@yandex.com","me@yandex.ru","me@ya.ru"]}"#,
    );
    // The person signs in with the address they hold the account by, not the
    // account's default one.
    let pending = auth
        .begin(&Yandex, TokenPurpose::Mail, Some("Me@Yandex.ru"))
        .unwrap();
    let params = query_params(pending.url());
    let mut begun = Begun { pending, params };
    let device_id = begun.params["device_id"].clone();
    assert!((6..=50).contains(&device_id.len()), "{device_id}");
    assert_eq!(begun.params["device_name"], "FluxMail");
    assert_eq!(begun.params["login_hint"], "Me@Yandex.ru");

    let grant = complete(&mut begun).unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@yandex.ru"));
    assert_eq!(grant.refresh_token, "y-refresh");
    let requests = server.requests();
    let [token, info] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(token.path, "/token");
    assert_eq!(token.get("device_id"), Some(device_id.as_str()));
    assert_eq!(token.get("device_name"), Some("FluxMail"));
    assert_eq!(token.get("client_id"), Some("yandex-id"));
    assert_eq!(token.get("client_secret"), Some("yandex-secret"));
    assert_eq!(
        (info.method.as_str(), info.path.as_str()),
        ("GET", "/identity")
    );
    assert_eq!(info.header("authorization"), Some("OAuth y-access"));

    // Without a hint the account's default address answers, and every
    // sign-in is a device of its own.
    server.reply(200, YANDEX_TOKENS);
    server.reply(
        200,
        r#"{"default_email":"me@yandex.com","emails":["me@ya.ru","me@yandex.com"]}"#,
    );
    let mut again = begin(&auth, Yandex, TokenPurpose::Mail);
    assert_ne!(again.params["device_id"], device_id);
    assert!(!again.params.contains_key("login_hint"));
    let grant = complete(&mut again).unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@yandex.com"));
}

#[test]
fn yandex_ignores_an_unowned_hint_and_filters_its_address_list() {
    let (server, auth) = harness();
    server.reply(200, YANDEX_TOKENS);
    server.reply(
        200,
        r#"{"default_email":"not-an-address","emails":["@yandex.com"," me@ya.ru ","me@yandex.com"]}"#,
    );
    let pending = auth
        .begin(&Yandex, TokenPurpose::Mail, Some("someone-else@yandex.com"))
        .unwrap();
    let params = query_params(pending.url());
    let mut begun = Begun { pending, params };
    let grant = complete(&mut begun).unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@ya.ru"));
}

#[test]
fn a_fastmail_sign_in_reads_the_address_from_the_jmap_session() {
    let (server, auth) = harness();
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"fm-access","token_type":"bearer","expires_in":3600,"refresh_token":"fm-refresh","scope":"{FASTMAIL_SCOPES}"}}"#
        ),
    );
    server.reply(
        200,
        r#"{"username":"me@fastmail.com","accounts":{},"capabilities":{}}"#,
    );
    let mut begun = begin(&auth, Fastmail, TokenPurpose::Mail);
    assert!(!begun.params.contains_key("device_id"));
    let grant = complete(&mut begun).unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@fastmail.com"));
    assert_eq!(grant.refresh_token, "fm-refresh");
    let requests = server.requests();
    let [token, session] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    // A public client: its id, no secret.
    assert_eq!(token.get("client_id"), Some("fastmail-id"));
    assert_eq!(token.get("client_secret"), None);
    assert_eq!(token.get("code_verifier").map(str::len), Some(43));
    assert_eq!(session.header("authorization"), Some("Bearer fm-access"));

    // A session whose username is no address leaves the sign-in unidentified.
    server.reply(200, YANDEX_TOKENS);
    server.reply(200, r#"{"username":"","accounts":{}}"#);
    let mut begun = begin(&auth, Fastmail, TokenPurpose::Mail);
    assert_eq!(complete(&mut begun).unwrap().email, None);
}

#[test]
fn a_failed_address_lookup_fails_the_sign_in() {
    let (server, auth) = harness();
    server.reply(200, YANDEX_TOKENS);
    server.reply(503, "{}");
    let mut begun = begin(&auth, Yandex, TokenPurpose::Mail);
    let error = complete(&mut begun).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
    assert!(error.message.starts_with("Yandex: "), "{error}");

    server.reply(200, YANDEX_TOKENS);
    server.reply(200, "not json");
    let mut begun = begin(&auth, Yandex, TokenPurpose::Mail);
    let error = complete(&mut begun).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
}

// --- Gmail push through Cloud Pub/Sub ---

const GOOGLE_PUBSUB_SCOPE: &str = "https://www.googleapis.com/auth/pubsub";

#[test]
fn the_pubsub_permission_is_asked_for_only_by_the_pubsub_purpose() {
    let (_server, auth) = harness();
    let mail = query_params(auth.begin(&Google, TokenPurpose::Mail, None).unwrap().url());
    assert!(
        !mail["scope"].contains(GOOGLE_PUBSUB_SCOPE),
        "{}",
        mail["scope"]
    );
    let push = query_params(
        auth.begin(&Google, TokenPurpose::GmailPubSub, None)
            .unwrap()
            .url(),
    );
    assert_eq!(
        push["scope"],
        format!(
            "https://mail.google.com/ {GOOGLE_SETTINGS_SCOPE} {GOOGLE_CONTACTS_SCOPE} {GOOGLE_PUBSUB_SCOPE} openid email"
        )
    );
}

#[test]
fn a_grant_without_the_pubsub_permission_must_sign_in_again_for_push() {
    let (server, auth) = harness();
    let mail_only = answer_with_scope(&format!(
        "https://mail.google.com/ {GOOGLE_SETTINGS_SCOPE} openid"
    ));
    // The same grant serves mail, and is refused for push.
    server.reply(200, &mail_only);
    auth.refresh(&Google, TokenPurpose::Mail, "r").unwrap();
    server.reply(200, &mail_only);
    let error = auth
        .refresh(&Google, TokenPurpose::GmailPubSub, "r")
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(error.message.contains(GOOGLE_PUBSUB_SCOPE), "{error}");

    server.reply(
        200,
        &answer_with_scope(&format!(
            "https://mail.google.com/ {GOOGLE_SETTINGS_SCOPE} {GOOGLE_PUBSUB_SCOPE} openid"
        )),
    );
    auth.refresh(&Google, TokenPurpose::GmailPubSub, "r")
        .unwrap();
}

#[test]
fn only_google_has_gmail_push() {
    let (server, auth) = harness();
    for provider in [Microsoft, Yahoo, Aol, Yandex, Fastmail] {
        let error = auth
            .begin(&provider, TokenPurpose::GmailPubSub, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
        let error = auth
            .refresh(&provider, TokenPurpose::GmailPubSub, "r")
            .unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    }
    assert!(server.requests().is_empty());
}

// --- a grant that lacks a scope the app needs ---

#[test]
fn a_grant_lacking_a_needed_scope_must_sign_in_again() {
    let (server, auth) = harness();
    // A Google grant made before the settings scope was asked for.
    server.reply(
        200,
        &answer_with_scope(
            "https://mail.google.com/ openid https://www.googleapis.com/auth/userinfo.email",
        ),
    );
    let error = auth
        .refresh(&Google, TokenPurpose::Mail, "old")
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(error.message.starts_with("Google: "), "{error}");
    assert!(error.message.contains(GOOGLE_SETTINGS_SCOPE), "{error}");

    // The same grant, with the scope, refreshes.
    server.reply(
        200,
        &answer_with_scope(&format!(
            "https://mail.google.com/ {GOOGLE_SETTINGS_SCOPE} openid"
        )),
    );
    let refreshed = auth.refresh(&Google, TokenPurpose::Mail, "new").unwrap();
    assert_eq!(refreshed.token.access_token, "scoped");

    // An answer that lists no scopes says nothing against the grant.
    server.reply(200, r#"{"access_token":"a","expires_in":3600}"#);
    auth.refresh(&Google, TokenPurpose::Mail, "new").unwrap();

    // The person who trims the permissions at the sign-in is told to allow
    // them, and gets no grant.
    server.reply(200, &answer_with_scope("https://mail.google.com/ openid"));
    let mut begun = begin(&auth, Google, TokenPurpose::Mail);
    let error = complete(&mut begun).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(error.message.contains(GOOGLE_SETTINGS_SCOPE), "{error}");

    // Fastmail and Yandex list scopes too.
    server.reply(
        200,
        &answer_with_scope("urn:ietf:params:jmap:core urn:ietf:params:jmap:mail"),
    );
    let error = auth
        .refresh(&Fastmail, TokenPurpose::Mail, "r")
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(
        error.message.contains("urn:ietf:params:jmap:submission"),
        "{error}"
    );
    server.reply(200, &answer_with_scope("mail:imap_full login:email"));
    let error = auth.refresh(&Yandex, TokenPurpose::Mail, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Denied, "{error}");
    assert!(error.message.contains("mail:smtp"), "{error}");

    // Microsoft refuses such a refresh itself; what it lists proves nothing.
    server.reply(200, &answer_with_scope("openid"));
    auth.refresh(&Microsoft, TokenPurpose::Graph, "r").unwrap();
}

// --- revoking a grant ---

#[test]
fn google_revokes_the_refresh_token_alone() {
    let (server, auth) = harness();
    server.reply(200, "{}");
    auth.revoke(&Google, "refresh-1").unwrap();
    let request = server.last();
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/revoke")
    );
    assert_eq!(request.form, [("token".to_owned(), "refresh-1".to_owned())]);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn yahoo_aol_and_fastmail_revoke_per_rfc_7009_with_their_client() {
    let (server, auth) = harness();
    for (provider, id, secret) in [
        (Yahoo, "yahoo-id", Some("yahoo-secret")),
        (Aol, "aol-id", Some("aol-secret")),
        (Fastmail, "fastmail-id", None),
    ] {
        server.reply(200, "");
        auth.revoke(&provider, "refresh-1").unwrap();
        let request = server.last();
        assert_eq!(request.path, "/revoke");
        assert_eq!(request.get("token"), Some("refresh-1"));
        assert_eq!(request.get("token_type_hint"), Some("refresh_token"));
        assert_eq!(request.get("client_id"), Some(id));
        assert_eq!(request.get("client_secret"), secret);
    }
}

#[test]
fn yandex_revokes_an_access_token_traded_for_the_refresh_token() {
    let (server, auth) = harness();
    server.reply(
        200,
        r#"{"access_token":"y-access-2","expires_in":3600,"refresh_token":"y-refresh-2"}"#,
    );
    server.reply(200, r#"{"status":"ok"}"#);
    auth.revoke(&Yandex, "y-refresh").unwrap();
    let requests = server.requests();
    let [refresh, revoke] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(refresh.path, "/token");
    assert_eq!(refresh.get("grant_type"), Some("refresh_token"));
    assert_eq!(refresh.get("refresh_token"), Some("y-refresh"));
    assert_eq!(revoke.path, "/revoke");
    assert_eq!(revoke.get("access_token"), Some("y-access-2"));
    assert_eq!(revoke.get("client_id"), Some("yandex-id"));
    assert_eq!(revoke.get("client_secret"), Some("yandex-secret"));
    assert_eq!(revoke.get("token"), None);
}

#[test]
fn microsoft_has_no_revocation_endpoint_so_nothing_is_sent() {
    let (server, auth) = harness();
    auth.revoke(&Microsoft, "refresh-1").unwrap();
    // Not even a registration is needed to find that out.
    authorizer(OAuthClients::default(), server.url())
        .revoke(&Microsoft, "refresh-1")
        .unwrap();
    assert!(server.requests().is_empty());
}

#[test]
fn a_revocation_failure_is_reported_but_a_dead_token_is_as_good_as_revoked() {
    let (server, auth) = harness();
    for body in [
        r#"{"error":"invalid_token"}"#,
        r#"{"error":"invalid_grant"}"#,
    ] {
        server.reply(400, body);
        auth.revoke(&Google, "gone").unwrap();
    }
    server.reply(400, r#"{"error":"invalid_client"}"#);
    let error = auth.revoke(&Google, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    server.reply(503, "");
    let error = auth.revoke(&Google, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
    assert!(error.message.starts_with("Google: "), "{error}");

    // No registration, no request.
    let before = server.requests().len();
    let none = authorizer(OAuthClients::default(), server.url());
    let error = none.revoke(&Google, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    assert_eq!(server.requests().len(), before);

    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let error = authorizer(clients(), url).revoke(&Google, "r").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");
}

#[test]
fn the_registry_names_each_providers_documented_endpoints() {
    let spec = |provider: OAuthProvider| {
        crate::provider::spec(&provider, TokenPurpose::Mail, "common").unwrap()
    };
    let revocation = |provider| spec(provider).revocation.map(|revocation| revocation.url);
    assert_eq!(
        revocation(Google).as_deref(),
        Some("https://oauth2.googleapis.com/revoke")
    );
    assert_eq!(revocation(Microsoft), None);
    assert_eq!(
        revocation(Yahoo).as_deref(),
        Some("https://api.login.yahoo.com/oauth2/revoke")
    );
    let aol = spec(Aol);
    assert_eq!(
        aol.authorize_url,
        "https://api.login.aol.com/oauth2/request_auth"
    );
    assert_eq!(aol.token_url, "https://api.login.aol.com/oauth2/get_token");
    assert_eq!(
        revocation(Aol).as_deref(),
        Some("https://api.login.aol.com/oauth2/revoke")
    );
    let yandex = spec(Yandex);
    assert_eq!(yandex.token_url, "https://oauth.yandex.com/token");
    assert_eq!(
        revocation(Yandex).as_deref(),
        Some("https://oauth.yandex.com/revoke_token")
    );
    assert!(yandex.device_tokens);
    let fastmail = spec(Fastmail);
    // One endpoint trades codes and refresh tokens alike.
    assert_eq!(fastmail.token_url, "https://api.fastmail.com/oauth/refresh");
    assert_eq!(
        revocation(Fastmail).as_deref(),
        Some("https://api.fastmail.com/oauth/revoke")
    );
    for provider in [Google, Microsoft, Yahoo, Aol, Yandex, Fastmail] {
        let yandex = provider == Yandex;
        assert!(!spec(provider).device_tokens || yandex);
    }
    // Like the token endpoint, the revocation and lookup endpoints refuse
    // plain http: they carry the refresh token and the access token.
    let plain = crate::http::Http::new(&Network::new(), true);
    let error = plain
        .revoke("http://127.0.0.1:1/revoke", &[("token", "t")], None)
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    let error = plain
        .get("http://127.0.0.1:1/identity", "Bearer t")
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
}

// --- a provider of the person's own ---

fn custom(device: bool, client_auth: OAuthClientAuth) -> OAuthProvider {
    OAuthProvider::Custom(Box::new(CustomOAuth {
        issuer: Some("https://id.example.org".to_owned()),
        authorization_endpoint: "https://id.example.org/authorize".to_owned(),
        token_endpoint: "https://id.example.org/token".to_owned(),
        revocation_endpoint: Some("https://id.example.org/revoke".to_owned()),
        device_authorization_endpoint: device.then(|| "https://id.example.org/device".to_owned()),
        userinfo_endpoint: None,
        client_id: "custom-id".to_owned(),
        client_secret: Some("custom-secret".to_owned()),
        scopes: ["mail", "openid", "email"].map(str::to_owned).to_vec(),
        sasl: OAuthSasl::OAuthBearer,
        client_auth,
        registration_endpoint: None,
        auth_methods_supported: Vec::new(),
        initial_access_token: None,
        private_key: None,
        private_key_id: None,
    }))
}

fn edited(provider: &OAuthProvider, edit: impl FnOnce(&mut CustomOAuth)) -> OAuthProvider {
    let OAuthProvider::Custom(custom) = provider else {
        panic!("not a custom provider");
    };
    let mut custom = (**custom).clone();
    edit(&mut custom);
    OAuthProvider::Custom(Box::new(custom))
}

#[test]
fn a_custom_provider_signs_in_with_pkce_and_a_loopback_redirect_at_its_own_endpoints() {
    let (server, auth) = harness();
    let provider = custom(false, OAuthClientAuth::Post);
    let pending = auth
        .begin(&provider, TokenPurpose::Mail, Some("me@example.org"))
        .unwrap();
    let url = pending.url().to_owned();
    assert!(
        url.starts_with("https://id.example.org/authorize?"),
        "{url}"
    );
    assert!(!url.contains("custom-secret"), "{url}");
    let params = query_params(&url);
    assert_eq!(params["client_id"], "custom-id");
    assert_eq!(params["scope"], "mail openid email");
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["login_hint"], "me@example.org");
    assert!(params["redirect_uri"].starts_with("http://127.0.0.1:"));
    let mut begun = Begun { pending, params };

    server.reply(
        200,
        &format!(
            r#"{{"access_token":"access-1","expires_in":600,"refresh_token":"refresh-1","id_token":"{}"}}"#,
            jwt(r#"{"email":"me@example.org","sub":"1"}"#)
        ),
    );
    let (status, _) = visit(&begun.redirect_uri(), &begun.answer("the-code"));
    assert_eq!(status, "HTTP/1.1 200 OK");
    let grant = begun.pending.wait(WAIT).unwrap();
    assert_eq!(grant.refresh_token, "refresh-1");
    assert_eq!(grant.token.expires_at, NOW + 600);
    assert_eq!(grant.email.as_deref(), Some("me@example.org"));

    let request = server.last();
    assert_eq!(request.get("grant_type"), Some("authorization_code"));
    assert_eq!(request.get("code"), Some("the-code"));
    assert_eq!(request.get("client_id"), Some("custom-id"));
    assert_eq!(request.get("client_secret"), Some("custom-secret"));
    assert_eq!(request.header("authorization"), None);
    let verifier = request.get("code_verifier").unwrap();
    assert_eq!(challenge_of(verifier), begun.params["code_challenge"]);
}

#[test]
fn a_custom_provider_that_wants_http_basic_gets_its_secret_in_the_header_only() {
    let (server, auth) = harness();
    let provider = custom(false, OAuthClientAuth::Basic);
    server.reply(200, TOKENS);
    let mut begun = begin(&auth, provider.clone(), TokenPurpose::Mail);
    visit(&begun.redirect_uri(), &begun.answer("c"));
    begun.pending.wait(WAIT).unwrap();
    let basic = format!("Basic {}", STANDARD.encode("custom-id:custom-secret"));
    let request = server.last();
    assert_eq!(request.header("authorization"), Some(basic.as_str()));
    assert_eq!(request.get("client_secret"), None);
    assert_eq!(request.get("client_id"), None);

    server.reply(
        200,
        r#"{"access_token":"access-2","expires_in":60,"refresh_token":"refresh-2"}"#,
    );
    let refreshed = auth
        .refresh(&provider, TokenPurpose::Mail, "refresh-1")
        .unwrap();
    assert_eq!(refreshed.token.access_token, "access-2");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("refresh-2"));
    let request = server.last();
    assert_eq!(request.header("authorization"), Some(basic.as_str()));
    assert_eq!(request.get("client_secret"), None);
}

#[test]
fn a_custom_provider_refreshes_without_a_scope_and_keeps_a_repeated_refresh_token() {
    let (server, auth) = harness();
    let provider = custom(false, OAuthClientAuth::Post);
    server.reply(
        200,
        r#"{"access_token":"access-2","expires_in":3600,"refresh_token":"refresh-1"}"#,
    );
    let refreshed = auth
        .refresh(&provider, TokenPurpose::Mail, "refresh-1")
        .unwrap();
    assert_eq!(refreshed.token.access_token, "access-2");
    assert_eq!(refreshed.token.expires_at, NOW + 3600);
    assert_eq!(refreshed.refresh_token, None);
    let request = server.last();
    assert_eq!(request.path, "/token");
    assert_eq!(request.get("grant_type"), Some("refresh_token"));
    assert_eq!(request.get("refresh_token"), Some("refresh-1"));
    assert_eq!(request.get("client_id"), Some("custom-id"));
    assert_eq!(request.get("client_secret"), Some("custom-secret"));
    assert_eq!(request.get("scope"), None);
}

#[test]
fn a_custom_provider_revokes_the_refresh_token_at_its_revocation_endpoint() {
    let (server, auth) = harness();
    let provider = custom(false, OAuthClientAuth::Post);
    server.reply(200, "");
    auth.revoke(&provider, "refresh-1").unwrap();
    let request = server.last();
    assert_eq!(request.path, "/revoke");
    assert_eq!(request.get("token"), Some("refresh-1"));
    assert_eq!(request.get("token_type_hint"), Some("refresh_token"));
    assert_eq!(request.get("client_id"), Some("custom-id"));

    // Without an endpoint there is nothing to ask: the grant stays at the server.
    let (server, auth) = harness();
    let without = edited(&provider, |custom| custom.revocation_endpoint = None);
    auth.revoke(&without, "refresh-1").unwrap();
    assert!(server.requests().is_empty());
}

#[test]
fn a_custom_provider_that_is_unregistered_or_not_https_is_not_configured() {
    let (server, auth) = harness();
    let provider = custom(true, OAuthClientAuth::Post);
    let broken = [
        edited(&provider, |custom| custom.client_id.clear()),
        edited(&provider, |custom| {
            custom.token_endpoint = "http://id.example.org/token".to_owned();
        }),
        edited(&provider, |custom| {
            custom.authorization_endpoint = "ftp://id.example.org/authorize".to_owned();
        }),
        edited(&provider, |custom| {
            custom.revocation_endpoint = Some("http://id.example.org/revoke".to_owned());
        }),
        edited(&provider, |custom| {
            custom.scopes.push("two words".to_owned())
        }),
    ];
    for provider in &broken {
        let error = auth
            .begin(provider, TokenPurpose::Mail, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
        let error = auth.refresh(provider, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    let plain_device = edited(&provider, |custom| {
        custom.device_authorization_endpoint = Some("http://id.example.org/device".to_owned());
    });
    let error = auth
        .begin_device(&plain_device, TokenPurpose::Mail)
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    assert!(server.requests().is_empty());
}

#[test]
fn a_custom_provider_signs_in_with_a_device_code_only_when_its_metadata_names_the_endpoint() {
    let (server, _clock, auth) = device_harness();
    let without = custom(false, OAuthClientAuth::Post);
    let error = auth
        .begin_device(&without, TokenPurpose::Mail)
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::Unsupported, "{error}");
    assert!(server.requests().is_empty());

    let provider = custom(true, OAuthClientAuth::Post);
    server.reply(200, DEVICE_REPLY);
    let mut device = auth.begin_device(&provider, TokenPurpose::Mail).unwrap();
    let request = server.last();
    assert_eq!(request.get("client_id"), Some("custom-id"));
    assert_eq!(request.get("client_secret"), Some("custom-secret"));
    assert_eq!(request.get("scope"), Some("mail openid email"));
    assert_eq!(device.code().user_code, "WDJB-MJHT");

    server.reply(400, PENDING);
    assert_pending(device.poll().unwrap(), 5);
    server.reply(200, TOKENS);
    let grant = approved(device.poll().unwrap());
    assert_eq!(grant.refresh_token, "refresh-1");
    let poll = server.last();
    assert_eq!(poll.path, "/token");
    assert_eq!(poll.get("device_code"), Some("dc-secret"));
    assert_eq!(poll.get("client_id"), Some("custom-id"));
}

#[test]
fn discovery_reads_the_rfc_8414_document_then_the_openid_one_from_the_issuers_host() {
    let (server, auth) = harness();
    server.reply(404, "");
    server.reply(
        200,
        r#"{
            "issuer": "https://id.example.org",
            "authorization_endpoint": "https://id.example.org/authorize",
            "token_endpoint": "https://id.example.org/token",
            "revocation_endpoint": "https://id.example.org/revoke",
            "device_authorization_endpoint": "https://id.example.org/device",
            "userinfo_endpoint": "https://id.example.org/userinfo",
            "scopes_supported": ["openid", "email", "offline_access", "mail"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["client_secret_post"]
        }"#,
    );
    let found = auth.discover(" id.example.org/ ").unwrap();
    let paths: Vec<_> = server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration"
        ]
    );
    assert_eq!(found.issuer.as_deref(), Some("https://id.example.org"));
    assert_eq!(
        found.authorization_endpoint,
        "https://id.example.org/authorize"
    );
    assert_eq!(found.token_endpoint, "https://id.example.org/token");
    assert_eq!(
        found.revocation_endpoint.as_deref(),
        Some("https://id.example.org/revoke")
    );
    assert_eq!(
        found.device_authorization_endpoint.as_deref(),
        Some("https://id.example.org/device")
    );
    assert_eq!(
        found.userinfo_endpoint.as_deref(),
        Some("https://id.example.org/userinfo")
    );
    assert_eq!(found.scopes, ["openid", "email", "offline_access"]);
    assert_eq!(found.client_auth, OAuthClientAuth::Post);
    assert_eq!(found.client_id, "");
}

#[test]
fn discovery_refuses_a_document_of_another_issuer_and_reports_a_server_without_one() {
    let (server, auth) = harness();
    let foreign = r#"{"issuer":"https://evil.example.net","authorization_endpoint":"https://evil.example.net/a","token_endpoint":"https://evil.example.net/t"}"#;
    server.reply(200, foreign);
    server.reply(200, foreign);
    let error = auth.discover("id.example.org").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");

    server.reply(404, "");
    server.reply(404, "");
    let error = auth.discover("id.example.org").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unreachable, "{error}");

    let error = auth.discover("http://id.example.org").unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn a_custom_provider_without_an_id_token_reads_the_address_from_its_user_info_endpoint() {
    let (server, auth) = harness();
    let provider = edited(&custom(false, OAuthClientAuth::Post), |custom| {
        custom.userinfo_endpoint = Some("https://id.example.org/userinfo".to_owned());
    });
    server.reply(200, TOKENS);
    server.reply(
        200,
        r#"{"sub":"1","email":" me@example.org ","email_verified":"true"}"#,
    );
    let mut begun = begin(&auth, provider.clone(), TokenPurpose::Mail);
    let grant = complete(&mut begun).unwrap();
    assert_eq!(grant.email.as_deref(), Some("me@example.org"));
    let info = server.last();
    assert_eq!(
        (info.method.as_str(), info.path.as_str()),
        ("GET", "/identity")
    );
    assert_eq!(info.header("authorization"), Some("Bearer access-1"));

    for flag in ["false", r#"" FaLsE ""#, r#""unknown""#, "null", "1", "{}"] {
        server.reply(200, TOKENS);
        server.reply(
            200,
            &format!(r#"{{"email":"me@example.org","email_verified":{flag}}}"#),
        );
        let mut begun = begin(&auth, provider.clone(), TokenPurpose::Mail);
        assert_eq!(complete(&mut begun).unwrap().email, None, "{flag}");
    }
}

#[test]
fn a_token_email_takes_precedence_and_a_rejected_claim_cannot_fall_back() {
    let provider = edited(&custom(false, OAuthClientAuth::Post), |custom| {
        custom.userinfo_endpoint = Some("https://id.example.org/userinfo".to_owned());
    });
    for (flag, expected) in [
        ("true", Some("other@example.org")),
        ("false", None),
        (r#"" FALSE ""#, None),
        (r#""unrecognized""#, None),
        ("null", None),
        ("42", None),
        (r#"true,"email_verified":false"#, None),
    ] {
        let (server, auth) = harness();
        let token = jwt(&format!(
            r#"{{"email":"other@example.org","preferred_username":"me@example.org","email_verified":{flag}}}"#,
        ));
        server.reply(
            200,
            &format!(
                r#"{{"access_token":"access-1","refresh_token":"refresh-1","id_token":"{token}"}}"#,
            ),
        );
        server.reply(200, r#"{"email":"me@example.org","email_verified":true}"#);
        let pending = auth
            .begin(&provider, TokenPurpose::Mail, Some("me@example.org"))
            .unwrap();
        let params = query_params(pending.url());
        let mut begun = Begun { pending, params };
        assert_eq!(
            complete(&mut begun).unwrap().email.as_deref(),
            expected,
            "{flag}"
        );
        assert_eq!(server.last().path, "/token", "{flag}");
    }

    let (server, auth) = harness();
    let token = jwt(r#"{"sub":"1"}"#);
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"access-1","refresh_token":"refresh-1","id_token":"{token}"}}"#
        ),
    );
    server.reply(200, r#"{"email":"me@example.org"}"#);
    let mut begun = begin(&auth, provider, TokenPurpose::Mail);
    assert_eq!(
        complete(&mut begun).unwrap().email.as_deref(),
        Some("me@example.org")
    );
    assert_eq!(server.last().path, "/identity");
}

#[test]
fn a_device_grant_with_an_unverified_email_stays_unidentified() {
    let (server, _clock, auth) = device_harness();
    let provider = edited(&custom(true, OAuthClientAuth::Post), |custom| {
        custom.userinfo_endpoint = Some("https://id.example.org/userinfo".to_owned());
    });
    server.reply(200, DEVICE_REPLY);
    let mut device = auth.begin_device(&provider, TokenPurpose::Mail).unwrap();
    let token = jwt(
        r#"{"email":"me@example.org","preferred_username":"me@example.org","email_verified":false}"#,
    );
    server.reply(
        200,
        &format!(
            r#"{{"access_token":"access-1","refresh_token":"refresh-1","id_token":"{token}"}}"#
        ),
    );
    server.reply(200, r#"{"email":"me@example.org","email_verified":true}"#);
    assert_eq!(approved(device.poll().unwrap()).email, None);
    assert_eq!(server.last().path, "/token");
}

// --- dynamic client registration (RFC 7591) ---

/// A custom provider that has no client yet and can register one.
fn unregistered(methods: &[&str]) -> CustomOAuth {
    let OAuthProvider::Custom(custom) = edited(&custom(false, OAuthClientAuth::Post), |custom| {
        custom.client_id.clear();
        custom.client_secret = None;
        custom.registration_endpoint = Some("https://id.example.org/register".to_owned());
        custom.auth_methods_supported = methods.iter().map(|method| (*method).to_owned()).collect();
    }) else {
        panic!("not a custom provider");
    };
    *custom
}

fn registered_json(request: &crate::fake::Recorded) -> serde_json::Value {
    serde_json::from_str(&request.body).unwrap()
}

#[test]
fn a_client_is_registered_as_a_public_native_app_when_the_server_allows_it() {
    let (server, auth) = harness();
    server.reply(
        201,
        r#"{"client_id":"dyn-1","client_secret":"ignored","client_secret_expires_at":0,"token_endpoint_auth_method":"none"}"#,
    );
    let provider = unregistered(&["client_secret_basic", "none"]);
    let registration = auth.register_client(&provider).unwrap();
    assert_eq!(registration.client_id, "dyn-1");
    // A public client keeps no secret, whatever the server sent.
    assert_eq!(registration.client_secret, None);
    assert_eq!(registration.secret_expires_at, None);

    let request = server.last();
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/register")
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.header("authorization"), None);
    assert_eq!(
        registered_json(&request),
        serde_json::json!({
            "client_name": "FluxMail",
            "redirect_uris": ["http://127.0.0.1/", "http://[::1]/"],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "application_type": "native",
            "scope": "mail openid email",
        })
    );
}

#[test]
fn a_registration_asks_for_the_secret_method_the_server_lists_and_presents_the_initial_token() {
    let (server, auth) = harness();
    let mut provider = unregistered(&["private_key_jwt", "client_secret_post"]);
    provider.initial_access_token = Some("iat-secret".to_owned());
    server.reply(
        201,
        r#"{"client_id":"dyn-2","client_secret":"s3cret","client_secret_expires_at":1800003600}"#,
    );
    let registration = auth.register_client(&provider).unwrap();
    assert_eq!(registration.client_id, "dyn-2");
    assert_eq!(registration.client_secret.as_deref(), Some("s3cret"));
    assert_eq!(registration.client_auth, OAuthClientAuth::Post);
    assert_eq!(registration.secret_expires_at, Some(1_800_003_600));
    assert!(!format!("{registration:?}").contains("s3cret"));

    let request = server.last();
    assert_eq!(request.header("authorization"), Some("Bearer iat-secret"));
    assert_eq!(
        registered_json(&request)["token_endpoint_auth_method"],
        "client_secret_post"
    );

    // A server that names no method is asked for HTTP Basic, and may answer
    // with another one: its answer decides.
    let provider = unregistered(&[]);
    server.reply(
        201,
        r#"{"client_id":"dyn-3","client_secret":"basic-secret","token_endpoint_auth_method":"client_secret_basic"}"#,
    );
    let registration = auth.register_client(&provider).unwrap();
    assert_eq!(
        registered_json(&server.last())["token_endpoint_auth_method"],
        "client_secret_basic"
    );
    assert_eq!(registration.client_auth, OAuthClientAuth::Basic);
    assert_eq!(registration.client_secret.as_deref(), Some("basic-secret"));
}

#[test]
fn a_refused_or_unusable_registration_fails_without_a_client() {
    let (server, auth) = harness();
    let provider = unregistered(&["none"]);

    server.reply(
        400,
        r#"{"error":"invalid_redirect_uri","error_description":"loopback redirects are not allowed"}"#,
    );
    let error = auth.register_client(&provider).unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
    assert!(error.message.contains("invalid_redirect_uri"), "{error}");

    // A refused initial access token is the person's to correct too.
    server.reply(401, r#"{"error":"invalid_token"}"#);
    assert_eq!(
        auth.register_client(&provider).unwrap_err().kind,
        AuthErrorKind::Invalid
    );

    server.reply(503, "");
    assert_eq!(
        auth.register_client(&provider).unwrap_err().kind,
        AuthErrorKind::Unreachable
    );

    for body in ["not json", "{}", r#"{"client_id":""}"#] {
        server.reply(201, body);
        assert_eq!(
            auth.register_client(&provider).unwrap_err().kind,
            AuthErrorKind::Invalid,
            "{body}"
        );
    }
    // A client registered for a method FluxMail cannot do is no use.
    server.reply(
        201,
        r#"{"client_id":"dyn-4","token_endpoint_auth_method":"tls_client_auth"}"#,
    );
    assert_eq!(
        auth.register_client(&provider).unwrap_err().kind,
        AuthErrorKind::Invalid
    );
    assert_eq!(server.requests().len(), 7);
}

#[test]
fn a_provider_that_cannot_be_registered_at_sends_nothing() {
    let (server, auth) = harness();
    let mut without = unregistered(&["none"]);
    without.registration_endpoint = None;
    let mut plain = unregistered(&["none"]);
    plain.registration_endpoint = Some("http://id.example.org/register".to_owned());
    for provider in [without, plain] {
        let error = auth.register_client(&provider).unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    // Only methods FluxMail cannot do (private_key_jwt needs a key it holds
    // before the registration).
    let error = auth
        .register_client(&unregistered(&["private_key_jwt"]))
        .unwrap_err();
    assert_eq!(error.kind, AuthErrorKind::Unsupported, "{error}");
    assert!(server.requests().is_empty());
}

#[test]
fn the_registration_endpoint_refuses_plain_http_where_it_would_carry_the_token() {
    let plain = crate::http::Http::new(&Network::new(), true);
    let error = plain
        .register("http://127.0.0.1:1/register", b"{}", Some("token"))
        .err()
        .unwrap();
    assert_eq!(error.kind, AuthErrorKind::Invalid, "{error}");
}

// --- private_key_jwt client authentication (RFC 7523) ---

const RSA_KEY: &str = include_str!("../testdata/rsa.pem");
const EC_KEY: &str = include_str!("../testdata/ec.pem");
const EC_384_KEY: &str = include_str!("../testdata/ec384.pem");

fn signing(key: &str, kid: Option<&str>) -> OAuthProvider {
    edited(&custom(true, OAuthClientAuth::PrivateKeyJwt), |custom| {
        custom.client_secret = None;
        custom.private_key = Some(key.to_owned());
        custom.private_key_id = kid.map(str::to_owned);
    })
}

/// The verified claims of the assertion in `request`: the header, the claims,
/// after checking the signature with the public half of `key`.
fn verified(request: &crate::fake::Recorded, key: &str) -> (serde_json::Value, serde_json::Value) {
    use p256::ecdsa::signature::Verifier as _;
    use p256::pkcs8::DecodePrivateKey as _;
    use sha2::{Digest as _, Sha256};

    assert_eq!(
        request.get("client_assertion_type"),
        Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
    );
    assert_eq!(request.get("client_secret"), None);
    assert_eq!(request.header("authorization"), None);
    assert_eq!(request.get("client_id"), Some("custom-id"));
    let assertion = request.get("client_assertion").unwrap();
    let (signing_input, signature) = assertion.rsplit_once('.').unwrap();
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    let (header, claims) = signing_input.split_once('.').unwrap();
    let decode = |part: &str| -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
    };
    let header = decode(header);
    if header["alg"] == "RS256" {
        let public = rsa::RsaPrivateKey::from_pkcs8_pem(key)
            .unwrap()
            .to_public_key();
        public
            .verify(
                rsa::Pkcs1v15Sign::new::<Sha256>(),
                &Sha256::digest(signing_input.as_bytes()),
                &signature,
            )
            .unwrap();
    } else {
        assert_eq!(signature.len(), 64);
        let public = *p256::ecdsa::SigningKey::from_pkcs8_pem(key)
            .unwrap()
            .verifying_key();
        public
            .verify(
                signing_input.as_bytes(),
                &p256::ecdsa::Signature::from_slice(&signature).unwrap(),
            )
            .unwrap();
    }
    (header, decode(claims))
}

#[test]
fn a_private_key_client_signs_an_assertion_for_each_token_request() {
    for (key, alg) in [(RSA_KEY, "RS256"), (EC_KEY, "ES256")] {
        let (server, auth) = harness();
        let provider = signing(key, Some("key-7"));
        server.reply(200, TOKENS);
        let mut begun = begin(&auth, provider.clone(), TokenPurpose::Mail);
        complete(&mut begun).unwrap();
        let exchange = server.last();
        assert_eq!(exchange.get("grant_type"), Some("authorization_code"));
        let (header, claims) = verified(&exchange, key);
        assert_eq!(header["alg"], alg);
        assert_eq!(header["typ"], "JWT");
        assert_eq!(header["kid"], "key-7");
        assert_eq!(claims["iss"], "custom-id");
        assert_eq!(claims["sub"], "custom-id");
        // The server's token endpoint, not the address a test redirects to.
        assert_eq!(claims["aud"], "https://id.example.org/token");
        assert_eq!(claims["iat"], NOW);
        assert_eq!(claims["exp"], NOW + 300);

        server.reply(
            200,
            r#"{"access_token":"access-2","expires_in":60,"refresh_token":"refresh-2"}"#,
        );
        auth.refresh(&provider, TokenPurpose::Mail, "refresh-1")
            .unwrap();
        let refresh = server.last();
        assert_eq!(refresh.get("grant_type"), Some("refresh_token"));
        let (_, again) = verified(&refresh, key);
        // Every assertion is single-use.
        assert_ne!(again["jti"], claims["jti"]);
        assert!(claims["jti"].as_str().unwrap().len() >= 16);
    }
}

#[test]
fn a_private_key_client_signs_device_and_revocation_requests_too() {
    let (server, _clock, auth) = device_harness();
    let provider = signing(EC_KEY, None);
    server.reply(200, DEVICE_REPLY);
    let mut device = auth.begin_device(&provider, TokenPurpose::Mail).unwrap();
    let (header, _) = verified(&server.last(), EC_KEY);
    assert_eq!(header.get("kid"), None);

    server.reply(400, PENDING);
    assert_pending(device.poll().unwrap(), 5);
    let first = verified(&server.last(), EC_KEY).1;
    server.reply(200, TOKENS);
    approved(device.poll().unwrap());
    let poll = server.last();
    assert_eq!(poll.get("device_code"), Some("dc-secret"));
    assert_ne!(verified(&poll, EC_KEY).1["jti"], first["jti"]);

    server.reply(200, "");
    auth.revoke(&provider, "refresh-1").unwrap();
    let revoke = server.last();
    assert_eq!(revoke.path, "/revoke");
    assert_eq!(revoke.get("token"), Some("refresh-1"));
    verified(&revoke, EC_KEY);
}

#[test]
fn a_private_key_client_without_a_usable_key_is_not_configured() {
    let (server, auth) = harness();
    let broken = [
        // No key at all, an empty one, text that is no PEM, a PKCS #1 key's
        // label, and a curve ES256 does not name.
        edited(&signing(RSA_KEY, None), |custom| custom.private_key = None),
        edited(&signing(RSA_KEY, None), |custom| {
            custom.private_key = Some("  ".to_owned());
        }),
        signing("not a key", None),
        signing(
            &RSA_KEY.replace("BEGIN PRIVATE KEY", "BEGIN RSA PRIVATE KEY"),
            None,
        ),
        signing(EC_384_KEY, None),
    ];
    for provider in &broken {
        let error = auth
            .begin(provider, TokenPurpose::Mail, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
        let error = auth.refresh(provider, TokenPurpose::Mail, "r").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::NotConfigured, "{error}");
    }
    assert!(server.requests().is_empty());
}
