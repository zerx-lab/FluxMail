use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;

use fluxmail_engine::Token;

use super::*;
use crate::fake::FakeToken;

const NOW: i64 = 1_764_547_200;
const SHORT: Duration = Duration::from_secs(5);

struct At;

impl Clock for At {
    fn now(&self) -> i64 {
        NOW
    }
}

/// This device's own authorizer: says that it was asked, and records what it
/// was to revoke.
struct Own {
    revoked: Arc<Mutex<Vec<String>>>,
    /// What a sign-in of its own fails with.
    begins: AuthErrorKind,
}

fn asked_itself() -> AuthError {
    AuthError::new(AuthErrorKind::TimedOut, "own")
}

impl Authorizer for Own {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(self.begins, "own"))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        Err(asked_itself())
    }

    fn revoke(&self, _: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        self.revoked.lock().unwrap().push(refresh_token.to_owned());
        Ok(())
    }
}

struct Rig {
    server: FakeToken,
    mailboxes: Arc<CloudMailboxes>,
    revoked: Arc<Mutex<Vec<String>>>,
    authorizer: CloudAuthorizer,
}

/// A device that shares every mailbox, signed in when it has a `session`.
fn rig(session: Option<&str>) -> Rig {
    rig_with(session, AuthErrorKind::TimedOut)
}

fn rig_with(session: Option<&str>, begins: AuthErrorKind) -> Rig {
    let server = FakeToken::start();
    let session = session.map(str::to_owned);
    let mailboxes = Arc::new(CloudMailboxes::new(server.url(), move || {
        Ok(session.clone())
    }));
    mailboxes.share(Some(Vec::new()));
    let revoked = Arc::default();
    let own = Own {
        revoked: Arc::clone(&revoked),
        begins,
    };
    Rig {
        authorizer: CloudAuthorizer::new(
            Box::new(own),
            &Network::new(),
            Arc::clone(&mailboxes),
            Arc::new(At),
        ),
        server,
        mailboxes,
        revoked,
    }
}

fn body(server: &FakeToken) -> Value {
    serde_json::from_str(&server.last().body).unwrap()
}

/// The browser, sent back to the app that `asked` with a ticket.
fn come_back(asked: &Value) -> TcpStream {
    let listening = asked["returnTo"]
        .as_str()
        .and_then(|address| address.strip_prefix("http://"))
        .and_then(|rest| rest.strip_suffix('/'))
        .unwrap();
    let mut browser = TcpStream::connect(listening).unwrap();
    write!(
        browser,
        "GET /?state={}&code=ticket HTTP/1.1\r\nHost: {listening}\r\n\r\n",
        asked["state"].as_str().unwrap()
    )
    .unwrap();
    browser
}

/// The error of a sign-in that did not begin.
fn begin_error(rig: &Rig, provider: &OAuthProvider, address: Option<&str>) -> AuthError {
    match rig.authorizer.begin(provider, TokenPurpose::Mail, address) {
        Ok(_) => panic!("a sign-in began"),
        Err(error) => error,
    }
}

#[test]
fn the_browser_brings_a_ticket_that_this_device_turns_into_the_grant() {
    let rig = rig(Some("session"));
    rig.server
        .reply(200, r#"{"url":"https://accounts.example.org/?x=1"}"#);
    let mut pending = rig
        .authorizer
        .begin(
            &OAuthProvider::Microsoft,
            TokenPurpose::Graph,
            Some(" ada@outlook.com "),
        )
        .unwrap();
    assert_eq!(pending.url(), "https://accounts.example.org/?x=1");
    let request = rig.server.last();
    assert_eq!(request.path, "/api/client/v1/mailboxes/authorize");
    assert_eq!(request.header("authorization"), Some("Bearer session"));
    let asked = body(&rig.server);
    assert_eq!(asked["provider"], "microsoft");
    assert_eq!(asked["purpose"], "graph");
    assert_eq!(asked["address"], "ada@outlook.com");

    rig.server.reply(
        200,
        r#"{"id":"m1","email":"ada@outlook.com","accessToken":"access","expiresIn":1800}"#,
    );
    let mut browser = come_back(&asked);
    let grant = pending.wait(SHORT).unwrap();
    browser.read_to_end(&mut Vec::new()).unwrap();

    assert_eq!(rig.server.last().path, "/api/client/v1/mailboxes/claim");
    assert_eq!(body(&rig.server)["ticket"], "ticket");
    assert_eq!(grant.refresh_token, "fluxmail-cloud:m1");
    assert_eq!(grant.email.as_deref(), Some("ada@outlook.com"));
    assert!(
        grant.token
            == Token {
                access_token: "access".to_owned(),
                expires_at: NOW + 1800,
            }
    );
    assert!(!pending.is_open());
}

#[test]
fn a_grant_at_the_service_gives_access_tokens_and_is_never_revoked_from_a_device() {
    let rig = rig(Some("session"));
    let provider = OAuthProvider::Google;
    let refresh = |token| {
        rig.authorizer
            .refresh(&provider, TokenPurpose::GmailPubSub, token)
    };
    rig.server
        .reply(200, r#"{"accessToken":"next","expiresIn":60}"#);
    let refreshed = refresh("fluxmail-cloud:m1").unwrap();
    assert_eq!(refreshed.token.access_token, "next");
    assert_eq!(refreshed.refresh_token, None);
    assert_eq!(
        body(&rig.server),
        json!({ "id": "m1", "purpose": "gmail_pubsub" })
    );

    for (status, answer, kind) in [
        (401, "", AuthErrorKind::Denied),
        (
            409,
            r#"{"error":{"code":"sign_in_required"}}"#,
            AuthErrorKind::Denied,
        ),
        (
            409,
            r#"{"error":{"code":"wrong_address"}}"#,
            AuthErrorKind::WrongAddress,
        ),
        (429, "", AuthErrorKind::Unreachable),
        (502, "", AuthErrorKind::Unreachable),
        (200, "nonsense", AuthErrorKind::Invalid),
    ] {
        rig.server.reply(status, answer);
        let error = refresh("fluxmail-cloud:m1").unwrap_err();
        assert_eq!(error.kind, kind, "{status} {answer}");
    }

    // What this device got from the provider itself stays its own business.
    let requests = rig.server.requests().len();
    assert_eq!(refresh("1//own").unwrap_err().message, "own");
    rig.authorizer
        .revoke(&provider, "fluxmail-cloud:m1")
        .unwrap();
    rig.authorizer.revoke(&provider, "1//own").unwrap();
    assert_eq!(*rig.revoked.lock().unwrap(), ["1//own"]);
    assert_eq!(rig.server.requests().len(), requests);
}

#[test]
fn a_mailbox_signed_in_on_another_device_is_found_by_provider_purpose_and_address() {
    let rig = rig(Some("session"));
    let find = |provider, purpose, address| {
        rig.server.reply(
            200,
            r#"{"mailboxes":[
                {"id":"a","provider":"microsoft","resource":"mail","address":"ada@outlook.com"},
                {"id":"b","provider":"microsoft","resource":"graph","address":"ada@outlook.com"}
            ]}"#,
        );
        rig.authorizer.held(&provider, purpose, address).unwrap()
    };
    let microsoft = OAuthProvider::Microsoft;
    let ada = "Ada@Outlook.com";
    assert_eq!(
        find(microsoft.clone(), TokenPurpose::GraphContacts, ada).as_deref(),
        Some("fluxmail-cloud:b")
    );
    assert_eq!(
        find(microsoft.clone(), TokenPurpose::Mail, ada).as_deref(),
        Some("fluxmail-cloud:a")
    );
    assert_eq!(find(OAuthProvider::Google, TokenPurpose::Mail, ada), None);
    assert_eq!(find(microsoft, TokenPurpose::Mail, "bob@outlook.com"), None);
    assert_eq!(rig.server.last().method, "GET");
    assert_eq!(rig.server.last().path, "/api/client/v1/mailboxes");
}

#[test]
fn a_mailbox_that_is_not_shared_is_signed_in_without_an_account_and_kept_here() {
    let signed_out = rig(None);
    let left_out = rig(Some("session"));
    left_out
        .mailboxes
        .share(Some(vec!["Ada@gmail.com".to_owned()]));
    let nothing_shared = rig(Some("session"));
    nothing_shared.mailboxes.share(None);
    let google = OAuthProvider::Google;
    for rig in [signed_out, left_out, nothing_shared] {
        rig.server.reply(
            200,
            r#"{"url":"https://accounts.example.org/","key":"secret"}"#,
        );
        let mut pending = rig
            .authorizer
            .begin(&google, TokenPurpose::Mail, Some("ada@gmail.com"))
            .unwrap();
        let request = rig.server.last();
        assert_eq!(request.path, "/api/client/v1/signins/authorize");
        assert_eq!(request.header("authorization"), None);
        assert_eq!(rig.server.requests().len(), 1);

        let asked = body(&rig.server);
        rig.server.reply(
            200,
            r#"{"refreshToken":"1//one","email":"ada@gmail.com","accessToken":"access","expiresIn":1800}"#,
        );
        let mut browser = come_back(&asked);
        let grant = pending.wait(SHORT).unwrap();
        browser.read_to_end(&mut Vec::new()).unwrap();
        assert_eq!(rig.server.last().path, "/api/client/v1/signins/claim");
        assert_eq!(
            body(&rig.server),
            json!({ "ticket": "ticket", "key": "secret" })
        );
        assert_eq!(grant.token.access_token, "access");

        // The same grant again, or another that replaces it.
        let refresh = |token: &str| {
            rig.authorizer
                .refresh(&google, TokenPurpose::GmailPubSub, token)
                .unwrap()
        };
        rig.server
            .reply(200, r#"{"accessToken":"next","expiresIn":60}"#);
        let same = refresh(&grant.refresh_token);
        assert_eq!(same.token.access_token, "next");
        assert_eq!(same.refresh_token, None);
        assert_eq!(rig.server.last().header("authorization"), None);
        rig.server.reply(
            200,
            r#"{"accessToken":"next","expiresIn":60,"refreshToken":"1//two"}"#,
        );
        let replaced = refresh(&grant.refresh_token).refresh_token.unwrap();
        assert_eq!(
            body(&rig.server),
            json!({ "provider": "google", "purpose": "gmail_pubsub", "refreshToken": "1//one" })
        );

        rig.server.reply(200, "{}");
        rig.authorizer.revoke(&google, &replaced).unwrap();
        assert_eq!(rig.server.last().path, "/api/client/v1/signins/revoke");
        assert_eq!(
            body(&rig.server),
            json!({ "provider": "google", "address": "ada@gmail.com", "refreshToken": "1//two" })
        );
        assert!(rig.revoked.lock().unwrap().is_empty());
    }
}

#[test]
fn an_account_the_service_refuses_does_not_keep_mail_from_signing_in() {
    let rig = rig(Some("ended"));
    rig.server.reply(401, "");
    begin_error(&rig, &OAuthProvider::Google, Some("ada@gmail.com"));
    let paths: Vec<_> = rig
        .server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/client/v1/mailboxes/authorize",
            "/api/client/v1/signins/authorize"
        ]
    );
}

#[test]
fn other_providers_and_mailboxes_not_shared_are_not_looked_up_at_the_service() {
    let rig = rig(Some("session"));
    let google = OAuthProvider::Google;
    let held = |address| {
        rig.authorizer
            .held(&google, TokenPurpose::Mail, address)
            .unwrap()
    };

    assert_eq!(
        begin_error(&rig, &OAuthProvider::Yahoo, Some("ada@yahoo.com")).message,
        "own"
    );
    assert_eq!(begin_error(&rig, &google, None).message, "own");
    rig.mailboxes.share(Some(vec!["Ada@gmail.com".to_owned()]));
    assert_eq!(held("ada@gmail.com"), None);
    rig.mailboxes.share(None);
    assert_eq!(held("ada@gmail.com"), None);
    assert!(rig.server.requests().is_empty());
}

#[test]
fn a_sign_in_the_service_cannot_begin_is_this_device_s_own_if_it_has_a_client() {
    let google = OAuthProvider::Google;
    let ada = Some("ada@gmail.com");
    for session in [Some("session"), None] {
        let with_client = rig(session);
        let without = rig_with(session, AuthErrorKind::NotConfigured);
        for (status, answer, kind) in [
            (
                404,
                r#"{"error":{"code":"provider_unavailable"}}"#,
                AuthErrorKind::NotConfigured,
            ),
            (503, "", AuthErrorKind::Unreachable),
            (
                200,
                r#"{"url":"file:///etc/passwd"}"#,
                AuthErrorKind::Invalid,
            ),
        ] {
            with_client.server.reply(status, answer);
            assert_eq!(begin_error(&with_client, &google, ada).message, "own");
            without.server.reply(status, answer);
            let error = begin_error(&without, &google, ada);
            assert_eq!(error.kind, kind);
            assert_ne!(error.message, "own");
        }
    }
}
