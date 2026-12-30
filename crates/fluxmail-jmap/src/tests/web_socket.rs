//! Push over a WebSocket (RFC 8887), and the fall back to EventSource.

use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{IdleOutcome, RemoteErrorKind};
use serde_json::Value;

use super::connect;
use super::fake::{ACCOUNT, Fake, USER};

const SHORT: Duration = Duration::from_millis(60);
const LONG: Duration = Duration::from_secs(30);

/// A fake server whose session offers a WebSocket and no EventSource.
fn socket_only() -> Fake {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.web_socket = true;
        model.config.push = false;
    });
    fake
}

fn paths(fake: &Fake) -> Vec<String> {
    fake.requests().into_iter().map(|r| r.path).collect()
}

#[test]
fn a_wait_opens_the_socket_signed_in_and_enables_push() {
    let fake = socket_only();
    let basic = format!("Basic {}", STANDARD.encode(format!("{USER}:hunter2")));
    fake.with(|model| model.config.auth = Some(basic.clone()));
    let mut session = connect(&fake);
    assert!(session.features().push);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    fake.await_sockets(1);
    // One socket serves every wait.
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);

    let handshakes: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|r| r.path == "/jmap/ws")
        .collect();
    assert_eq!(handshakes.len(), 1);
    assert_eq!(handshakes[0].auth.as_deref(), Some(basic.as_str()));
    fake.with(|model| {
        assert_eq!(model.sockets.len(), 1);
        assert_eq!(model.sockets[0].protocol.as_deref(), Some("jmap"));
        assert_eq!(model.sockets[0].messages.len(), 1);
        let enable: Value = serde_json::from_str(&model.sockets[0].messages[0]).unwrap();
        assert_eq!(enable["@type"], "WebSocketPushEnable");
        assert_eq!(
            enable["dataTypes"],
            serde_json::json!(["Email", "Mailbox", "EmailSubmission", "Identity"])
        );
    });
    // The EventSource was never needed.
    assert!(!paths(&fake).contains(&"/jmap/events".to_owned()));
}

#[test]
fn a_socket_url_without_a_host_gets_the_sessions() {
    let fake = socket_only();
    fake.with(|model| model.config.relative_urls = true);
    let mut session = connect(&fake);
    session.wait(SHORT).unwrap();
    fake.await_sockets(1);
}

#[test]
fn news_over_the_socket_wakes_a_wait() {
    let fake = socket_only();
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(1);
            fake.push_state(ACCOUNT);
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    // The wake-up is used up: the next wait waits again.
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
}

#[test]
fn news_that_arrives_between_waits_is_not_lost() {
    let fake = socket_only();
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    fake.await_sockets(1);
    fake.push_state(ACCOUNT);
    assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
}

#[test]
fn pings_and_other_accounts_do_not_wake_a_wait() {
    let fake = socket_only();
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    fake.await_sockets(1);
    fake.push_ping();
    fake.push_state("B2");
    assert_eq!(
        session.wait(Duration::from_millis(300)).unwrap(),
        IdleOutcome::TimedOut
    );
    fake.push_state(ACCOUNT);
    assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
}

#[test]
fn a_socket_that_closed_after_working_means_look_again_and_reconnects() {
    let fake = socket_only();
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(1);
            fake.push_ping();
            fake.close_streams();
        });
        // Whatever was missed while the socket was down may be news.
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(2);
            fake.push_state(ACCOUNT);
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    assert_eq!(fake.with(|model| model.sockets.len()), 2);
}

#[test]
fn a_socket_that_never_worked_is_a_failure() {
    let fake = socket_only();
    let mut session = connect(&fake);
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(1);
            fake.close_streams();
        });
        session.wait(LONG).unwrap_err()
    });
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(
        error.message.contains("push stream ended"),
        "{}",
        error.message
    );
}

#[test]
fn another_thread_can_interrupt_a_wait_on_the_socket() {
    let fake = socket_only();
    let mut session = connect(&fake);
    let interrupter = session.interrupter().unwrap();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(1);
            interrupter.interrupt();
        });
        session.wait(LONG).unwrap_err()
    });
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("interrupted"), "{}", error.message);
    assert!(session.wait(LONG).is_err());
}

#[test]
fn a_refused_socket_falls_back_to_the_event_stream() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.web_socket = true;
        model.config.web_socket_accepts = false;
    });
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(1);
            fake.push_state(ACCOUNT);
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    let paths = paths(&fake);
    let socket = paths.iter().position(|p| p == "/jmap/ws").unwrap();
    let stream = paths.iter().position(|p| p == "/jmap/events").unwrap();
    assert!(socket < stream, "{paths:?}");
    assert_eq!(fake.with(|model| model.sockets.len()), 0);
}

#[test]
fn a_refused_socket_without_an_event_stream_is_an_error() {
    let fake = socket_only();
    fake.with(|model| model.config.web_socket_accepts = false);
    let mut session = connect(&fake);
    let error = session.wait(SHORT).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("404"), "{}", error.message);
    assert!(!paths(&fake).contains(&"/jmap/events".to_owned()));
}

#[test]
fn a_rejected_handshake_is_reported_like_a_rejected_request() {
    let fake = socket_only();
    let mut session = connect(&fake);
    fake.with(|model| model.script.push_back(401));
    assert_eq!(
        session.wait(SHORT).unwrap_err().kind,
        RemoteErrorKind::Rejected
    );
}

#[test]
fn a_socket_capability_without_push_is_not_used() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.web_socket = true;
        model.config.web_socket_push = false;
    });
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    fake.await_streams(1);
    assert!(!paths(&fake).contains(&"/jmap/ws".to_owned()));

    // With no EventSource either, there is nothing to wait on.
    fake.with(|model| model.config.push = false);
    let mut session = connect(&fake);
    assert!(!session.features().push);
    let error = session.wait(SHORT).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}

#[test]
fn a_new_socket_resumes_from_the_last_push_state_and_reports_only_real_changes() {
    let fake = socket_only();
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(1);
            fake.push_change(ACCOUNT, &[("Email", "s1")], "p1");
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    // The socket ends: look again, and open the next one.
    thread::scope(|scope| {
        scope.spawn(|| fake.close_streams());
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    // The server repeats the state it told before: nothing is news.
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_sockets(2);
            fake.push_change(ACCOUNT, &[("Email", "s1")], "p2");
        });
        assert_eq!(
            session.wait(Duration::from_millis(300)).unwrap(),
            IdleOutcome::TimedOut
        );
    });
    fake.push_change(ACCOUNT, &[("Email", "s2")], "p3");
    assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);

    fake.with(|model| {
        assert_eq!(model.sockets.len(), 2);
        let enable = |index: usize| -> Value {
            serde_json::from_str(&model.sockets[index].messages[0]).unwrap()
        };
        assert_eq!(enable(0).get("pushState"), None);
        assert_eq!(enable(1)["pushState"], "p1");
    });
}
