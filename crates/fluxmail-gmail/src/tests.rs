use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{
    Http, Session,
    quota::{Accounts, Priority},
};
use fluxmail_engine::{
    DsnNotify, DsnRequest, Envelope, RemoteError, RemoteErrorKind, StoreSession as _,
};
use fluxmail_net::Network;
use fluxmail_proto::{AccountId, EmailAddress, Identity, IdentityId};
use serde_json::{Value, json};

fn open(http: Http, username: &str) -> Result<Session, fluxmail_engine::RemoteError> {
    Session::open(
        http,
        username,
        std::sync::Arc::new(fluxmail_engine::SystemClock),
        std::sync::Arc::default(),
    )
}

pub(crate) fn serve(steps: Vec<(&str, &str, u16, Value)>) -> (Http, JoinHandle<()>) {
    serve_checked(
        steps
            .into_iter()
            .map(|(method, path, status, reply)| (method, path, None, status, reply))
            .collect(),
    )
}

type Step<'a> = (&'a str, &'a str, Option<Value>, u16, Value);

/// Scripted loopback endpoint. `expected` checks the JSON request body when supplied.
pub(crate) fn serve_checked(steps: Vec<Step<'_>>) -> (Http, JoinHandle<()>) {
    serve_wire(
        steps
            .into_iter()
            .map(|(method, path, expected, status, reply)| {
                let payload = if status == 204 {
                    String::new()
                } else {
                    reply.to_string()
                };
                wire(
                    method,
                    path,
                    status,
                    "Content-Type: application/json\r\n",
                    payload,
                    move |_, body| {
                        if let Some(expected) = expected {
                            assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), expected);
                        }
                    },
                )
            })
            .collect(),
    )
}

type Inspect = Box<dyn FnOnce(&str, &[u8]) + Send>;
pub(crate) struct Wire {
    request: String,
    inspect: Inspect,
    status: u16,
    headers: String,
    payload: String,
}

pub(crate) fn wire(
    method: &str,
    path: &str,
    status: u16,
    headers: &str,
    payload: String,
    inspect: impl FnOnce(&str, &[u8]) + Send + 'static,
) -> Wire {
    Wire {
        request: format!("{method} {path} HTTP/1.1"),
        inspect: Box::new(inspect),
        status,
        headers: headers.to_owned(),
        payload,
    }
}

pub(crate) fn json_wire(method: &str, path: &str, status: u16, reply: Value) -> Wire {
    wire(
        method,
        path,
        status,
        "Content-Type: application/json\r\n",
        if status == 204 {
            String::new()
        } else {
            reply.to_string()
        },
        |_, _| {},
    )
}

pub(crate) fn batch_wire(method: &str, parts: &[(&str, u16, Value)]) -> Wire {
    use std::fmt::Write as _;
    let mut response = String::new();
    for (index, (_, status, reply)) in parts.iter().enumerate().rev() {
        write!(response, "--reply\r\nContent-Type: application/http\r\nContent-ID: <response-{index}>\r\n\r\nHTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\n\r\n{reply}\r\n").unwrap();
    }
    response.push_str("--reply--\r\n");
    let requests: Vec<_> = parts
        .iter()
        .map(|(path, _, _)| format!("{method} /gmail/v1/users/me{path} HTTP/1.1"))
        .collect();
    wire(
        "POST",
        "/batch/gmail/v1",
        200,
        "Content-Type: multipart/mixed; boundary=reply\r\n",
        response,
        move |headers, body| {
            assert!(headers.contains("multipart/mixed; boundary="));
            let body = std::str::from_utf8(body).unwrap();
            let actual: Vec<_> = body
                .lines()
                .filter(|line| line.ends_with(" HTTP/1.1"))
                .collect();
            assert_eq!(actual, requests);
        },
    )
}

pub(crate) fn serve_wire(steps: Vec<Wire>) -> (Http, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http::new(
        &Network::new(),
        &format!("http://{}", listener.local_addr().unwrap()),
        "test-token",
        false,
    );
    let server = thread::spawn(move || {
        for Wire {
            request,
            inspect,
            status,
            headers,
            payload,
        } in steps
        {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), request);
            let mut authorized = false;
            let mut length = 0;
            let mut actual_headers = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                actual_headers.push_str(&line);
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        authorized = value.trim() == "Bearer test-token";
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            assert!(authorized);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            inspect(&actual_headers, &body);
            write!(socket, "HTTP/1.1 {status} Reply\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
        }
    });
    (http, server)
}

#[test]
fn imports_send_as_aliases_with_default_reply_to_and_signature() {
    use fluxmail_engine::StoreSession as _;
    let (http, server) = serve(vec![(
        "GET",
        "/settings/sendAs",
        200,
        json!({"sendAs":[
            {"sendAsEmail":"me@example.org", "replyToAddress":"replies@example.org",
             "displayName":"Ada", "signature":"<b>Thanks, Ada</b>", "isDefault":true},
            {"sendAsEmail":"alias@example.org", "replyToAddress":""}
        ]}),
    )]);
    let identities = Session::new(http).server_identities().unwrap();
    assert_eq!(identities[0].remote_id, "me@example.org");
    assert_eq!(identities[0].address.as_str(), "me@example.org");
    assert_eq!(identities[0].name, "Ada");
    assert_eq!(identities[0].signature.trim(), "Thanks, Ada");
    assert_eq!(
        identities[0].signature_html.as_deref(),
        Some("<b>Thanks, Ada</b>")
    );
    assert_eq!(
        identities[0].reply_to.as_ref().unwrap().as_str(),
        "replies@example.org"
    );
    assert!(identities[0].is_default);
    assert_eq!(identities[1].remote_id, "alias@example.org");
    assert!(identities[1].reply_to.is_none());
    assert_eq!(identities[1].signature_html, None);
    assert!(!identities[1].is_default);
    server.join().unwrap();
}

#[test]
fn consent_for_another_mailbox_cannot_attach_its_mail_to_this_account() {
    let (http, server) = serve(vec![(
        "GET",
        "/profile?fields=emailAddress",
        200,
        json!({"emailAddress":"bob@example.org"}),
    )]);
    assert_eq!(
        open(http, "ada@example.org").err().unwrap().kind,
        RemoteErrorKind::Rejected
    );
    server.join().unwrap();
}

#[test]
fn legacy_googlemail_domain_matches_google_profile() {
    let (http, server) = serve(vec![(
        "GET",
        "/profile?fields=emailAddress",
        200,
        json!({"emailAddress":"Ada@gmail.com"}),
    )]);
    open(http, "ada@googlemail.com").unwrap();
    server.join().unwrap();
}

#[test]
fn refused_token_and_google_per_user_rate_limit_have_different_recovery_paths() {
    for (status, reason, expected) in [
        (401, "authError", RemoteErrorKind::Rejected),
        (403, "userRateLimitExceeded", RemoteErrorKind::RateLimited),
        (403, "insufficientPermissions", RemoteErrorKind::Protocol),
    ] {
        let (http, server) = serve(vec![(
            "GET",
            "/profile?fields=emailAddress",
            status,
            json!({"error":{"errors":[{"reason":reason}]}}),
        )]);
        assert_eq!(open(http, "ada@example.org").err().unwrap().kind, expected);
        server.join().unwrap();
    }
}

/// The error of a session opened against an endpoint that answers its one
/// request with `status`, a Google error for `reason` and these headers.
fn open_throttled(status: u16, reason: &str, headers: &[(&str, &str)]) -> RemoteError {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http::new(
        &Network::new(),
        &format!("http://{}", listener.local_addr().unwrap()),
        "test-token",
        false,
    )
    .with_budget(Accounts::default().budget("ada@example.org"));
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let body = json!({"error":{"errors":[{"reason":reason}]}}).to_string();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        }
        write!(
            socket,
            "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let error = open(http, "ada@example.org").err().unwrap();
    server.join().unwrap();
    error
}

#[test]
fn a_throttled_answer_carries_the_wait_it_asked_for() {
    for (status, reason, kind) in [
        (429, "rateLimitExceeded", RemoteErrorKind::RateLimited),
        (403, "userRateLimitExceeded", RemoteErrorKind::RateLimited),
        (503, "backendError", RemoteErrorKind::Unreachable),
    ] {
        let error = open_throttled(status, reason, &[("Retry-After", "17")]);
        assert_eq!(error.kind, kind, "{status}");
        assert_eq!(error.retry_after, Some(Duration::from_secs(17)), "{status}");
    }
}

#[test]
fn a_retry_date_counts_from_the_date_of_the_answer() {
    let error = open_throttled(
        429,
        "rateLimitExceeded",
        &[
            ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT"),
        ],
    );
    assert_eq!(error.retry_after, Some(Duration::from_secs(90)));

    let undated = open_throttled(
        429,
        "rateLimitExceeded",
        &[("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT")],
    );
    let wait = undated.retry_after.unwrap();
    assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&wait));
}

#[test]
fn a_throttle_without_a_header_uses_jitter_and_a_refusal_carries_no_wait() {
    let wait = open_throttled(429, "rateLimitExceeded", &[])
        .retry_after
        .unwrap();
    assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&wait));
    let refused = open_throttled(403, "insufficientPermissions", &[("Retry-After", "17")]);
    assert_eq!(refused.kind, RemoteErrorKind::Protocol);
    assert_eq!(refused.retry_after, None);
}

#[test]
fn another_gmail_connection_shares_the_quota_cooldown_without_resending_writes() {
    let accounts = Accounts::default();
    let (http, server) = serve_wire(vec![wire(
        "POST",
        "/labels",
        429,
        "Content-Type: application/json\r\nRetry-After: 60\r\n",
        json!({"error":{"status":"RESOURCE_EXHAUSTED"}}).to_string(),
        |_, _| {},
    )]);
    let http = http.with_budget(accounts.budget("Ada@Googlemail.com"));
    let other = Http::new(&Network::new(), http.api(), "fresh-token", false)
        .with_budget(accounts.budget("ada@gmail.com"));
    let error = http
        .post::<Value>("/labels", &json!({"name":"test"}))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert_eq!(error.retry_after, Some(Duration::from_secs(60)));
    server.join().unwrap();

    let error = other.get::<Value>("/profile").unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert!(error.retry_after.is_some_and(|wait| !wait.is_zero()));

    let (other, server) = serve(vec![("GET", "/profile", 200, json!({"ok":true}))]);
    let other = other.with_budget(accounts.budget("other@gmail.com"));
    assert_eq!(other.get::<Value>("/profile").unwrap(), json!({"ok":true}));
    server.join().unwrap();
}

#[test]
fn each_metadata_part_spends_quota_and_leaves_the_foreground_reserve() {
    let paths: Vec<_> = (0..crate::batch::READ_LIMIT)
        .map(|id| format!("/messages/{id}?format=metadata"))
        .collect();
    let parts: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), 200, json!({})))
        .collect();
    let (http, server) = serve_wire(vec![
        batch_wire("GET", &parts),
        json_wire("GET", "/profile", 200, json!({"ok":true})),
    ]);
    let budget = Accounts::default().budget("ada@example.org");
    budget
        .admit(
            4_800 - u32::try_from(crate::batch::READ_LIMIT).unwrap() * 20,
            Priority::Foreground,
        )
        .unwrap();
    let http = http.with_budget(budget);

    http.background(|| super::batch::request(&http, ureq::http::Method::GET, &paths))
        .unwrap();
    let blocked = http
        .background(|| http.get::<Value>("/profile"))
        .unwrap_err();
    assert_eq!(blocked.kind, RemoteErrorKind::Paced);
    assert_eq!(http.get::<Value>("/profile").unwrap(), json!({"ok":true}));
    server.join().unwrap();
}

#[test]
fn a_delivery_status_request_is_refused_because_gmail_cannot_carry_it() {
    let (http, server) = serve(Vec::new());
    let envelope =
        Envelope::new("ada@example.org", vec!["bob@example.org".into()]).with_dsn(DsnRequest {
            notify: DsnNotify::Never,
            ret: None,
            envelope_id: None,
        });
    let error = crate::write::submit(&http, b"Subject: x\r\n\r\n", &envelope, None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    server.join().unwrap();
}

fn identity(remote_id: Option<&str>) -> Identity {
    Identity {
        id: IdentityId::new(3),
        account: AccountId::new(1),
        name: "Ada L.".to_owned(),
        address: EmailAddress::parse("alias@example.org").unwrap(),
        reply_to: Some(EmailAddress::parse("replies@example.org").unwrap()),
        signature: "Ada".to_owned(),
        signature_html: Some("<b>Ada</b>".to_owned()),
        is_default: false,
        remote_id: remote_id.map(str::to_owned),
        signature_position: fluxmail_proto::SignaturePosition::Below,
    }
}

#[test]
fn identity_edits_patch_the_send_as_address() {
    let (http, server) = serve_checked(vec![
        (
            "PATCH",
            "/settings/sendAs/alias%40example.org",
            Some(json!({
                "displayName": "Ada L.",
                "replyToAddress": "replies@example.org",
                "signature": "<b>Ada</b>",
            })),
            200,
            json!({"sendAsEmail": "alias@example.org"}),
        ),
        (
            "PATCH",
            "/settings/sendAs/alias%40example.org",
            Some(json!({
                "displayName": "Ada L.",
                "replyToAddress": "",
                "signature": "Ada &lt;3<br>Bye &amp; &quot;thanks&quot;",
                "isDefault": true,
            })),
            200,
            json!({"sendAsEmail": "alias@example.org"}),
        ),
    ]);
    let mut session = Session::new(http);
    session
        .update_identity(&identity(Some("alias@example.org")))
        .unwrap();
    let mut plain = identity(Some("alias@example.org"));
    plain.reply_to = None;
    plain.signature_html = None;
    plain.signature = "Ada <3\nBye & \"thanks\"".to_owned();
    plain.is_default = true;
    session.update_identity(&plain).unwrap();
    server.join().unwrap();
}

#[test]
fn an_identity_without_a_send_as_address_is_not_written() {
    let (http, server) = serve(Vec::new());
    let error = Session::new(http)
        .update_identity(&identity(None))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    server.join().unwrap();
}

#[test]
fn a_refused_identity_edit_is_the_error() {
    let (http, server) = serve(vec![(
        "PATCH",
        "/settings/sendAs/alias%40example.org",
        400,
        json!({"error": {"message": "Invalid signature", "errors": [{"reason": "invalidArgument"}]}}),
    )]);
    let error = Session::new(http)
        .update_identity(&identity(Some("alias@example.org")))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("Invalid signature"), "{error}");
    server.join().unwrap();
}

#[test]
fn the_send_limit_is_the_upload_limit_of_the_api() {
    let (http, server) = serve(Vec::new());
    let features = Session::new(http).features();
    assert_eq!(features.max_upload, Some(35 * 1024 * 1024));
    assert!(!features.push);
    server.join().unwrap();
}
