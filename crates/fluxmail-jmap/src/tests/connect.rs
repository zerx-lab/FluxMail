//! Signing in, the session resource, errors and interruption.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Credential, Login, RemoteErrorKind, StoreConnector};
use fluxmail_net::Network;
use fluxmail_proto::{MessageFlags, QuotaResource, SearchCriteria};

use super::fake::{Fake, USER};
use super::{connect, inbox, login, refused, seed};
use crate::JmapConnector;

fn basic() -> String {
    format!("Basic {}", STANDARD.encode(format!("{USER}:hunter2")))
}

#[test]
fn urls_without_a_host_are_taken_from_where_the_session_was_found() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    fake.with(|model| {
        model.config.relative_urls = true;
        model.config.auth = Some(basic());
    });
    // Through the well-known redirect.
    let mut session = JmapConnector::plain_http()
        .connect(fake.base(), &login())
        .unwrap();
    session.folders().unwrap();
    assert!(session.fetch_raw(&ids[0]).unwrap().is_some());
    session
        .append(
            &inbox(&fake),
            b"Subject: x\r\n\r\nx",
            MessageFlags::default(),
            None,
        )
        .unwrap();
    session.wait(Duration::from_millis(60)).unwrap();
    let paths: Vec<String> = fake.requests().into_iter().map(|r| r.path).collect();
    for path in [
        "/jmap/api",
        "/jmap/upload/",
        "/jmap/download/",
        "/jmap/events",
    ] {
        assert!(
            paths.iter().any(|p| p.starts_with(path)),
            "{path}: {paths:?}"
        );
    }
}

#[test]
fn a_password_signs_in_with_http_basic() {
    let fake = Fake::start();
    fake.with(|model| model.config.auth = Some(basic()));
    let mut session = connect(&fake);
    session.folders().unwrap();
    let requests = fake.requests();
    assert_eq!(
        requests.first().map(|r| r.path.as_str()),
        Some("/jmap/session")
    );
    assert!(
        requests
            .iter()
            .all(|r| r.auth.as_deref() == Some(basic().as_str()))
    );
}

#[test]
fn a_token_signs_in_as_bearer() {
    let fake = Fake::start();
    fake.with(|model| model.config.auth = Some("Bearer ya29.token".to_owned()));
    let login = Login {
        username: USER,
        credential: Credential::Bearer("ya29.token"),
    };
    let mut session = JmapConnector::plain_http()
        .connect(&fake.session_url(), &login)
        .unwrap();
    session.folders().unwrap();
    assert!(
        fake.requests()
            .iter()
            .all(|r| r.auth.as_deref() == Some("Bearer ya29.token"))
    );
}

#[test]
fn a_provider_token_is_a_bearer_whichever_sasl_mechanism_it_names() {
    for sasl in [
        fluxmail_proto::OAuthSasl::Auto,
        fluxmail_proto::OAuthSasl::XOAuth2,
        fluxmail_proto::OAuthSasl::OAuthBearer,
    ] {
        let fake = Fake::start();
        fake.with(|model| model.config.auth = Some("Bearer ya29.token".to_owned()));
        let login = Login {
            username: USER,
            credential: Credential::OAuth {
                token: "ya29.token",
                sasl,
            },
        };
        let mut session = JmapConnector::plain_http()
            .connect(&fake.session_url(), &login)
            .unwrap();
        session.folders().unwrap();
        assert!(
            fake.requests()
                .iter()
                .all(|r| r.auth.as_deref() == Some("Bearer ya29.token")),
            "{sasl:?}"
        );
    }
}

#[test]
fn wrong_credentials_and_forbidden_are_rejected() {
    let fake = Fake::start();
    fake.with(|model| model.config.auth = Some("Bearer right".to_owned()));
    assert_eq!(
        refused(&fake.session_url(), &login()).kind,
        RemoteErrorKind::Rejected
    );
    fake.with(|model| {
        model.config.auth = None;
        model.script.push_back(403);
    });
    assert_eq!(
        refused(&fake.session_url(), &login()).kind,
        RemoteErrorKind::Rejected
    );
}

#[test]
fn server_trouble_is_unreachable() {
    let fake = Fake::start();
    for status in [500, 503] {
        fake.with(|model| model.script.push_back(status));
        let error = refused(&fake.session_url(), &login());
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "status {status}");
    }
}

/// The error of a connection attempt the server answers with `status` and
/// these headers.
fn throttled(fake: &Fake, status: u16, headers: &[(&str, &str)]) -> fluxmail_engine::RemoteError {
    fake.with(|model| {
        model.script.push_back(status);
        model.script_headers = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
    });
    refused(&fake.session_url(), &login())
}

#[test]
fn a_throttled_answer_carries_the_wait_it_asked_for() {
    let fake = Fake::start();
    for (status, kind) in [
        (429, RemoteErrorKind::RateLimited),
        (503, RemoteErrorKind::Unreachable),
    ] {
        let error = throttled(&fake, status, &[("Retry-After", "42")]);
        assert_eq!(error.kind, kind, "status {status}");
        assert_eq!(error.retry_after, Some(Duration::from_secs(42)), "{status}");
    }
    assert_eq!(throttled(&fake, 429, &[]).retry_after, None);
}

#[test]
fn a_retry_date_counts_from_the_date_of_the_answer() {
    let fake = Fake::start();
    let error = throttled(
        &fake,
        503,
        &[
            ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT"),
        ],
    );
    assert_eq!(error.retry_after, Some(Duration::from_secs(90)));

    // Without the server's own clock there is nothing to count from.
    let undated = throttled(
        &fake,
        503,
        &[("Retry-After", "Sun, 06 Nov 1994 08:51:07 GMT")],
    );
    assert_eq!(undated.retry_after, None);
}

#[test]
fn a_refusal_carries_no_wait() {
    let fake = Fake::start();
    let error = throttled(&fake, 403, &[("Retry-After", "42")]);
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert_eq!(error.retry_after, None);
}

#[test]
fn a_closed_port_is_unreachable() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let error = refused(&format!("http://127.0.0.1:{port}/jmap/session"), &login());
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
}

#[test]
fn a_missing_session_resource_is_a_protocol_error() {
    let fake = Fake::start();
    let error = refused(&format!("{}/jmap/missing", fake.base()), &login());
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("404"), "{}", error.message);
}

#[test]
fn the_production_connector_refuses_plain_http() {
    let error = JmapConnector::new(Network::new())
        .connect("http://127.0.0.1:1/jmap/session", &login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("HTTPS"), "{}", error.message);
}

#[test]
fn a_bare_host_is_found_through_well_known_and_keeps_its_credentials() {
    let fake = Fake::start();
    fake.with(|model| model.config.auth = Some(basic()));
    let mut session = JmapConnector::plain_http()
        .connect(fake.base(), &login())
        .unwrap();
    session.folders().unwrap();
    let paths: Vec<String> = fake.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths[..2],
        ["/.well-known/jmap".to_owned(), "/jmap/session".to_owned()]
    );
}

#[test]
fn features_follow_the_session() {
    let fake = Fake::start();
    let features = connect(&fake).features();
    assert!(features.push && features.subscriptions && features.quota);
    assert_eq!(features.max_upload, Some(1 << 20));

    fake.with(|model| {
        model.config.push = false;
        model.config.quota = false;
        model.config.submission = false;
    });
    let features = connect(&fake).features();
    assert!(!features.push && !features.quota);
}

#[test]
fn a_changed_session_state_makes_the_next_call_read_the_session_again() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.with(|model| model.config.session_state = "s2".to_owned());
    fake.clear_log();
    session.folders().unwrap();
    // The answer announced the change; the session is read before the next call.
    assert_eq!(fake.requests().len(), 1);
    session.folders().unwrap();
    let paths: Vec<String> = fake.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/jmap/api", "/jmap/session", "/jmap/api"]);
    session.folders().unwrap();
    assert_eq!(fake.requests().len(), 4);
}

#[test]
fn a_failing_api_status_maps_like_a_failing_sign_in() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.with(|model| model.script.push_back(401));
    assert_eq!(
        session.folders().unwrap_err().kind,
        RemoteErrorKind::Rejected
    );
    fake.with(|model| model.script.push_back(500));
    assert_eq!(
        session.folders().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    assert!(session.folders().is_ok());
}

#[test]
fn a_method_error_is_a_protocol_error_that_names_the_method() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let error = session.set_subscribed("nope", false).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("nope") && error.message.contains("notFound"),
        "{}",
        error.message
    );
}

#[test]
fn an_interrupted_session_fails_at_once() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.interrupter().unwrap().interrupt();
    fake.clear_log();
    let error = session.folders().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(fake.requests().is_empty());
}

#[test]
fn closing_ends_the_session() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.close();
    assert_eq!(
        session.folders().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
}

#[test]
fn quotas_map_to_the_engines_values() {
    let fake = Fake::start();
    fake.with(|model| {
        model.quotas = vec![
            serde_json::json!({"id": "bytes", "resourceType": "octets", "used": 2048, "hardLimit": 10_000, "types": ["Mail"]}),
            serde_json::json!({"id": "count", "resourceType": "count", "used": 7, "hardLimit": 500, "types": []}),
            serde_json::json!({"id": "files", "resourceType": "octets", "used": 1, "hardLimit": 9, "types": ["FileNode"]}),
            serde_json::json!({"id": "soft", "resourceType": "octets", "used": 1, "types": ["Mail"]}),
        ];
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let quotas = session.quota().unwrap();
    assert_eq!(fake.api_requests().len(), 1);
    let summary: Vec<(&str, QuotaResource, u64, Option<u64>)> = quotas
        .iter()
        .map(|q| (q.root.as_str(), q.resource, q.used, q.limit))
        .collect();
    assert_eq!(
        summary,
        [
            ("bytes", QuotaResource::Storage, 2048, Some(10_000)),
            ("count", QuotaResource::Messages, 7, Some(500)),
            // No hardLimit: only what is used is known.
            ("soft", QuotaResource::Storage, 1, None),
        ]
    );
    let using = fake.api_requests()[0].body["using"].to_string();
    assert!(using.contains("jmap:quota"), "{using}");
}

#[test]
fn quota_is_refused_when_the_server_has_none() {
    let fake = Fake::start();
    fake.with(|model| model.config.quota = false);
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session.quota().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}

#[test]
fn searching_needs_no_state() {
    let fake = Fake::start();
    seed(&fake, 2);
    let mut session = connect(&fake);
    let hits = session
        .search(Some(&inbox(&fake)), &SearchCriteria::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 2);
}
