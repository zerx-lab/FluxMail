use std::{
    io::Read,
    net::TcpListener,
    sync::atomic::{AtomicI64, Ordering},
    thread,
};

use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::*;
use crate::tests::{Wire, json_wire, serve_wire, wire};
use fluxmail_engine::RemoteErrorKind;
use fluxmail_net::Network;

const T0: i64 = 1_800_000_000;
const DAY: i64 = 24 * 60 * 60;
const TOPIC: &str = "projects/p/topics/t";
const PULL: &str = "/pubsub/v1/projects/p/subscriptions/s:pull";
const ACK: &str = "/pubsub/v1/projects/p/subscriptions/s:acknowledge";

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl TestClock {
    fn at(seconds: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(seconds)))
    }

    fn set(&self, seconds: i64) {
        self.0.store(seconds, Ordering::SeqCst);
    }
}

fn push(http: &Http, clock: &Arc<TestClock>) -> Push {
    Push::new(
        TOPIC,
        "projects/p/subscriptions/s",
        &format!("{}/pubsub/v1", http.api()),
        "me@example.org",
        Arc::clone(clock) as Arc<dyn Clock>,
    )
}

fn body_is(expected: Value) -> impl FnOnce(&str, &[u8]) + Send + 'static {
    move |_, body| {
        assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), expected);
    }
}

fn answer(method: &str, path: &str, request: Value, reply: Value) -> Wire {
    wire(
        method,
        path,
        200,
        "Content-Type: application/json\r\n",
        reply.to_string(),
        body_is(request),
    )
}

fn watch(ends: i64) -> Wire {
    answer(
        "POST",
        "/watch",
        json!({ "topicName": TOPIC }),
        json!({ "historyId": "10", "expiration": (ends * 1000).to_string() }),
    )
}

fn pull(messages: Vec<Value>) -> Wire {
    answer(
        "POST",
        PULL,
        json!({ "maxMessages": 100 }),
        if messages.is_empty() {
            json!({})
        } else {
            json!({ "receivedMessages": messages })
        },
    )
}

fn notice(ack: &str, address: &str) -> Value {
    json!({
        "ackId": ack,
        "message": {
            "data": STANDARD.encode(json!({ "emailAddress": address, "historyId": 7 }).to_string()),
            "messageId": "1",
        },
    })
}

fn acknowledge(ids: &[&str]) -> Wire {
    answer("POST", ACK, json!({ "ackIds": ids }), json!({}))
}

const MINUTE: Duration = Duration::from_secs(60);

#[test]
fn a_notification_is_watched_pulled_acknowledged_and_reported() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(vec![
            notice("a1", "me@example.org"),
            notice("a2", "Me@Example.org"),
        ]),
        acknowledge(&["a1", "a2"]),
    ]);
    let mut push = push(&http, &clock);
    assert_eq!(push.wait(&http, MINUTE).unwrap(), IdleOutcome::Changed);
    server.join().unwrap();
}

#[test]
fn a_quiet_pull_times_out_without_acknowledging() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![watch(T0 + 7 * DAY), pull(Vec::new())]);
    let mut push = push(&http, &clock);
    assert_eq!(push.wait(&http, MINUTE).unwrap(), IdleOutcome::TimedOut);
    server.join().unwrap();
}

#[test]
fn a_pull_nobody_answers_ends_at_the_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let http = Http::new(
        &Network::new(),
        &format!("http://{}", listener.local_addr().unwrap()),
        "test-token",
        false,
    );
    // Holds the request, as Pub/Sub does, until the client gives up.
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut sink = [0_u8; 4096];
        while socket.read(&mut sink).unwrap_or(0) > 0 {}
    });
    let clock = TestClock::at(T0);
    let mut push = push(&http, &clock);
    push.renew_at = Some(i64::MAX);
    assert_eq!(
        push.wait(&http, Duration::from_millis(150)).unwrap(),
        IdleOutcome::TimedOut
    );
    server.join().unwrap();
}

#[test]
fn notifications_of_other_mailboxes_are_acknowledged_and_do_not_wake_the_session() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(vec![notice("a1", "other@example.org")]),
        acknowledge(&["a1"]),
    ]);
    let mut push = push(&http, &clock);
    assert_eq!(push.wait(&http, MINUTE).unwrap(), IdleOutcome::TimedOut);
    server.join().unwrap();
}

#[test]
fn a_notification_that_cannot_be_read_still_wakes_the_session() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(vec![json!({ "ackId": "a1", "message": { "data": "!!" } })]),
        acknowledge(&["a1"]),
    ]);
    let mut push = push(&http, &clock);
    assert_eq!(push.wait(&http, MINUTE).unwrap(), IdleOutcome::Changed);
    server.join().unwrap();
}

#[test]
fn the_watch_is_renewed_a_day_after_it_began_and_not_before() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(Vec::new()),
        // One second short of a day: no `users.watch`.
        pull(Vec::new()),
        // A day: renewed, and the new watch is the one that counts.
        watch(T0 + DAY + 7 * DAY),
        pull(Vec::new()),
        pull(Vec::new()),
    ]);
    let mut push = push(&http, &clock);
    push.wait(&http, MINUTE).unwrap();
    clock.set(T0 + DAY - 1);
    push.wait(&http, MINUTE).unwrap();
    clock.set(T0 + DAY);
    push.wait(&http, MINUTE).unwrap();
    clock.set(T0 + 2 * DAY - 1);
    push.wait(&http, MINUTE).unwrap();
    server.join().unwrap();
}

#[test]
fn a_watch_that_ends_within_the_day_is_renewed_an_hour_before_its_end() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 2 * 60 * 60),
        pull(Vec::new()),
        pull(Vec::new()),
        watch(T0 + 3600 + 7 * DAY),
        pull(Vec::new()),
    ]);
    let mut push = push(&http, &clock);
    push.wait(&http, MINUTE).unwrap();
    clock.set(T0 + 3599);
    push.wait(&http, MINUTE).unwrap();
    clock.set(T0 + 3600);
    push.wait(&http, MINUTE).unwrap();
    server.join().unwrap();
}

#[test]
fn a_refused_watch_is_the_error_and_nothing_is_pulled() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![json_wire(
        "POST",
        "/watch",
        400,
        json!({"error":{"code":400,"message":"Invalid topicName","errors":[{"reason":"invalidArgument"}]}}),
    )]);
    let mut push = push(&http, &clock);
    let error = push.wait(&http, MINUTE).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("Invalid topicName"), "{error}");
    // The failed watch is tried again at the next wait.
    assert_eq!(push.renew_at, None);
    server.join().unwrap();
}

#[test]
fn a_failed_acknowledgement_is_an_error_so_the_notice_comes_again() {
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(vec![notice("a1", "me@example.org")]),
        json_wire("POST", ACK, 503, json!({"error":{"message":"try later"}})),
    ]);
    let mut push = push(&http, &clock);
    let error = push.wait(&http, MINUTE).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    server.join().unwrap();
}

#[test]
fn the_subscription_name_is_percent_encoded_part_by_part() {
    assert_eq!(
        resource("projects/p x/subscriptions/s"),
        "projects/p%20x/subscriptions/s"
    );
}

#[test]
fn a_session_pushes_only_with_a_subscription() {
    use fluxmail_engine::StoreSession as _;
    let clock = TestClock::at(T0);
    let (http, server) = serve_wire(vec![
        watch(T0 + 7 * DAY),
        pull(vec![notice("a1", "me@example.org")]),
        acknowledge(&["a1"]),
    ]);
    let pushing = push(&http, &clock);
    let mut session = crate::Session::new(http).pushing(pushing);
    assert!(session.features().push);
    assert_eq!(session.wait(MINUTE).unwrap(), IdleOutcome::Changed);
    server.join().unwrap();

    let (http, server) = serve_wire(Vec::new());
    let mut polling = crate::Session::new(http);
    assert!(!polling.features().push);
    let error = polling.wait(MINUTE).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    server.join().unwrap();
}
