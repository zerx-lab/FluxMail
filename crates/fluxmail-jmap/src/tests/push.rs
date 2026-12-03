//! Push: the EventSource stream behind `wait`.

use std::thread;
use std::time::Duration;

use fluxmail_engine::{IdleOutcome, RemoteErrorKind};

use super::connect;
use super::fake::{ACCOUNT, Fake};

const SHORT: Duration = Duration::from_millis(60);
const LONG: Duration = Duration::from_secs(30);

fn streams(fake: &Fake) -> Vec<super::fake::Logged> {
    fake.requests()
        .into_iter()
        .filter(|r| r.path == "/jmap/events")
        .collect()
}

#[test]
fn a_quiet_wait_times_out_on_an_open_stream() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    // One stream serves every wait.
    let opened = streams(&fake);
    assert_eq!(opened.len(), 1);
    assert_eq!(
        opened[0].auth.as_deref().map(|a| a.starts_with("Basic ")),
        Some(true)
    );
    let query = &opened[0].query;
    assert!(query.contains("closeafter=no"), "{query}");
    assert!(query.contains("ping=60"), "{query}");
    assert!(query.contains("types=Email%2CMailbox"), "{query}");
}

#[test]
fn news_from_the_server_wakes_a_wait() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(1);
            fake.push_state(ACCOUNT);
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    // The wake-up is used up: the next wait waits again.
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
}

#[test]
fn news_that_arrives_between_waits_is_not_lost() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
    fake.push_state(ACCOUNT);
    assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
}

#[test]
fn pings_and_other_accounts_do_not_wake_a_wait() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert_eq!(session.wait(SHORT).unwrap(), IdleOutcome::TimedOut);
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
fn another_thread_can_interrupt_a_wait() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let interrupter = session.interrupter().unwrap();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(1);
            interrupter.interrupt();
        });
        session.wait(LONG).unwrap_err()
    });
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(error.message.contains("interrupted"), "{}", error.message);
    // Every later call fails at once.
    assert!(session.wait(LONG).is_err());
    assert!(session.folders().is_err());
}

#[test]
fn an_interrupt_before_the_wait_ends_it_before_it_starts() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.interrupter().unwrap().interrupt();
    assert!(session.wait(LONG).is_err());
    assert!(streams(&fake).is_empty());
}

#[test]
fn a_stream_that_ended_after_working_means_look_again_and_reconnects() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(1);
            fake.push_ping();
            fake.close_streams();
        });
        // Whatever was missed while the stream was down may be news.
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(2);
            fake.push_state(ACCOUNT);
        });
        assert_eq!(session.wait(LONG).unwrap(), IdleOutcome::Changed);
    });
    assert_eq!(streams(&fake).len(), 2);
}

#[test]
fn a_stream_that_never_worked_is_a_failure() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            fake.await_streams(1);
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
fn a_server_without_push_refuses_to_wait() {
    let fake = Fake::start();
    fake.with(|model| model.config.push = false);
    let mut session = connect(&fake);
    assert!(!session.features().push);
    fake.clear_log();
    let error = session.wait(SHORT).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}

#[test]
fn a_refused_stream_is_reported_like_any_refused_request() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.with(|model| model.script.push_back(401));
    assert_eq!(
        session.wait(SHORT).unwrap_err().kind,
        RemoteErrorKind::Rejected
    );
}
