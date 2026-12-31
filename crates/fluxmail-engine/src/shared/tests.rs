use async_channel::Receiver;
use fluxmail_proto::MessageId;

use super::*;
use crate::testing::{Fixture, manual_sync};

fn shared() -> Arc<Shared> {
    Arc::new(Shared::new(Fixture::new().services(), manual_sync(10)))
}

fn drain(events: &Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn queued(inbox: &mpsc::Receiver<Control>) -> Vec<&'static str> {
    std::iter::from_fn(|| inbox.try_recv().ok())
        .map(|control| match control {
            Control::Sync => "sync",
            Control::Outbox => "outbox",
            Control::PushFlags => "push",
            Control::SyncMailbox(_) => "mailbox",
            Control::SyncContacts => "contacts",
            Control::Reschedule => "reschedule",
            Control::Reconnect => "reconnect",
            Control::Request(_) => "request",
            Control::Stop => "stop",
        })
        .collect()
}

#[test]
fn every_subscriber_receives_every_event_once_in_order() {
    let shared = shared();
    let first = shared.subscribe();
    let closed = shared.subscribe();
    let last = shared.subscribe();
    drop(closed);
    let events = [
        Event::AccountRemoved {
            id: AccountId::new(1),
        },
        Event::MessagesRemoved {
            ids: vec![MessageId::new(1), MessageId::new(2)],
        },
        Event::sync_state(AccountId::new(2), SyncState::Idle),
    ];

    for event in &events {
        shared.publish(event.clone());
    }

    assert_eq!(drain(&first), events);
    assert_eq!(drain(&last), events);
    assert_eq!(shared.subscriber_count(), 2, "the closed one was dropped");
}

#[test]
fn a_closed_last_subscriber_does_not_cost_the_others_their_event() {
    let shared = shared();
    let kept = shared.subscribe();
    drop(shared.subscribe());
    let event = Event::AccountRemoved {
        id: AccountId::new(7),
    };

    shared.publish(event.clone());

    assert_eq!(drain(&kept), [event]);
    assert_eq!(shared.subscriber_count(), 1);
}

#[test]
fn sync_requests_queue_once_until_a_round_starts() {
    let shared = shared();
    let account = AccountId::new(1);
    let (inbox, signals) = shared.attach_worker(account);

    shared.wake(account);
    shared.wake(account);
    assert_eq!(queued(&inbox), ["sync"]);

    signals.round_started();
    shared.wake(account);
    shared.wake(account);
    assert_eq!(queued(&inbox), ["sync"]);
}

#[test]
fn push_requests_queue_once_until_a_push_starts_and_do_not_replace_syncs() {
    let shared = shared();
    let account = AccountId::new(1);
    let (inbox, signals) = shared.attach_worker(account);

    shared.push_flags(account);
    shared.push_flags(account);
    shared.wake(account);
    assert_eq!(queued(&inbox), ["push", "sync"]);

    // A change made after the push read the flags asks again.
    signals.push_started();
    shared.push_flags(account);
    assert_eq!(queued(&inbox), ["push"]);
}

#[test]
fn mailbox_requests_queue_once_per_mailbox_until_a_round_takes_it_up() {
    let shared = shared();
    let account = AccountId::new(1);
    let (inbox, signals) = shared.attach_worker(account);
    let (one, two) = (MailboxId::new(1), MailboxId::new(2));

    assert!(shared.request_mailbox(account, one));
    assert!(shared.request_mailbox(account, one));
    assert!(shared.request_mailbox(account, two));
    assert_eq!(queued(&inbox), ["mailbox", "mailbox"]);

    signals.mailbox_started(one);
    assert!(shared.request_mailbox(account, one));
    assert!(shared.request_mailbox(account, two));
    assert_eq!(queued(&inbox), ["mailbox"]);
}

#[test]
fn a_full_round_takes_every_waiting_mailbox_up_so_later_requests_queue_again() {
    let shared = shared();
    let account = AccountId::new(1);
    let (inbox, signals) = shared.attach_worker(account);
    let mailbox = MailboxId::new(1);

    assert!(shared.request_mailbox(account, mailbox));
    assert_eq!(queued(&inbox), ["mailbox"]);

    // The round syncs the mailbox as part of its scope, without any
    // `mailbox_started`: the request it absorbed must not block the next.
    signals.round_started();
    assert!(shared.request_mailbox(account, mailbox));
    assert_eq!(queued(&inbox), ["mailbox"]);
}

#[test]
fn a_mailbox_request_for_an_account_without_a_worker_is_refused() {
    let shared = shared();

    assert!(!shared.request_mailbox(AccountId::new(1), MailboxId::new(1)));
}

#[test]
fn stopping_a_worker_stops_its_signals_and_tells_its_thread() {
    let shared = shared();
    let account = AccountId::new(1);
    let (inbox, signals) = shared.attach_worker(account);

    shared.stop_worker(account);

    assert!(signals.is_stopped());
    assert_eq!(queued(&inbox), ["stop"]);
    assert!(!shared.request_mailbox(account, MailboxId::new(1)));
}

#[test]
fn history_stops_waiting_for_a_worker_even_if_it_still_holds_the_job() {
    let shared = shared();
    let account = AccountId::new(1);
    let request = || Request::Older {
        mailbox: MailboxId::new(1),
        count: 50,
    };
    for stop in [true, false] {
        let (inbox, _) = shared.attach_worker(account);
        let (finished, result) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| finished.send(shared.ask(account, request())).unwrap());
            let job = inbox.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(job, Control::Request(_)));
            let held = if stop {
                shared.stop_worker(account);
                // A new worker must not prolong a wait on the previous one.
                Some((job, shared.attach_worker(account)))
            } else {
                // The worker exited without an answer.
                drop(job);
                None
            };
            let answer = result.recv_timeout(Duration::from_secs(2));
            drop(held);
            if stop {
                assert!(matches!(answer, Ok(Err(Error::SyncStopped))));
            } else {
                assert!(matches!(answer, Ok(Err(Error::SyncUnavailable(id))) if id == account));
            }
        });
    }
}

#[test]
fn no_worker_starts_once_the_engine_closed() {
    let shared = shared();
    let account = AccountId::new(1);
    shared.stop_all();

    // What a thread that outlives the engine may still ask for.
    shared.push_flags(account);
    shared.wake(account);
    shared.wake_outbox(account);
    shared.reconnect(account);

    assert!(!shared.request_sync(account), "a worker was started");
}

#[test]
fn stopping_interrupts_only_the_current_session_and_refuses_late_connections() {
    #[derive(Default)]
    struct Connection(AtomicBool);
    impl crate::Interrupt for Connection {
        fn interrupt(&self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let signals = Signals::default();
    let previous = Arc::new(Connection::default());
    signals.set_session_interrupt(Some(previous.clone()));
    signals.set_session_interrupt(None);
    let active = Arc::new(Connection::default());
    signals.set_session_interrupt(Some(active.clone()));
    signals.stop();
    let late = Arc::new(Connection::default());
    signals.set_session_interrupt(Some(late.clone()));

    assert!(!previous.0.load(Ordering::Acquire));
    assert!(active.0.load(Ordering::Acquire));
    assert!(late.0.load(Ordering::Acquire));
}
