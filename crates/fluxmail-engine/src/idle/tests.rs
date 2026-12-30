use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use fluxmail_proto::{MailboxId, MailboxRole};

use super::*;
use crate::EngineOptions;
use crate::driver::imap::listen::listen;
use crate::shared::Control;
use crate::testing::{Call, Fixture, manual_sync};

#[derive(Default)]
struct Interrupts(AtomicUsize);

impl Interrupt for Interrupts {
    fn interrupt(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Interrupts {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn stopping_interrupts_the_attached_connection_once() {
    let stop = IdleStop::new();
    let connection = Arc::new(Interrupts::default());
    assert!(stop.attach(Some(connection.clone())));

    stop.stop();
    stop.stop();

    assert!(stop.is_stopped());
    assert_eq!(connection.count(), 1);
}

#[test]
fn a_detached_connection_is_left_alone() {
    let stop = IdleStop::new();
    let connection = Arc::new(Interrupts::default());
    assert!(stop.attach(Some(connection.clone())));
    stop.detach();

    stop.stop();

    assert_eq!(connection.count(), 0);
}

#[test]
fn nothing_attaches_to_a_stopped_listener() {
    let stop = IdleStop::new();
    stop.stop();

    assert!(!stop.attach(Some(Arc::new(Interrupts::default()))));
}

#[test]
fn a_pause_ends_when_the_listener_is_stopped() {
    let stop = IdleStop::new();

    // An hour: the pause returns because of the stop, or the test hangs.
    let stopped = thread::scope(|scope| {
        let pause = scope.spawn(|| stop.sleep(Duration::from_secs(3600)));
        stop.stop();
        pause.join().unwrap()
    });

    assert!(stopped);
}

#[test]
fn a_pause_that_runs_out_is_not_a_stop() {
    let stop = IdleStop::new();

    assert!(!stop.sleep(Duration::from_millis(1)));
}

#[test]
fn stopping_the_signals_ends_the_registered_listener() {
    let signals = Signals::default();
    let stop = Arc::new(IdleStop::new());
    let connection = Arc::new(Interrupts::default());
    stop.attach(Some(connection.clone()));
    signals.set_idler(Arc::clone(&stop));

    signals.stop();

    assert!(stop.is_stopped());
    assert_eq!(connection.count(), 1);
}

#[test]
fn a_new_listener_replaces_and_ends_the_old_one() {
    let signals = Signals::default();
    let old = Arc::new(IdleStop::new());
    let new = Arc::new(IdleStop::new());
    signals.set_idler(Arc::clone(&old));

    signals.set_idler(Arc::clone(&new));

    assert!(old.is_stopped());
    assert!(!new.is_stopped());
}

#[test]
fn a_linked_listener_that_ended_is_let_go_and_a_running_one_is_still_stopped() {
    let stop = IdleStop::new();
    let ended = Arc::new(IdleStop::new());
    let running = Arc::new(IdleStop::new());
    stop.link(&ended);
    drop(ended);
    stop.link(&running);

    assert_eq!(stop.state().linked.len(), 1);
    stop.stop();
    assert!(running.is_stopped());
}

#[test]
fn a_listener_registered_after_the_account_stopped_ends_at_once() {
    let signals = Signals::default();
    signals.stop();
    let late = Arc::new(IdleStop::new());

    signals.set_idler(Arc::clone(&late));

    assert!(late.is_stopped());
}

/// An account with a stored inbox on a server that offers IDLE, and a worker
/// whose inbox the test reads.
struct Rig {
    fx: Fixture,
    shared: Shared,
    account: AccountId,
    inbox: MailboxId,
    requests: mpsc::Receiver<Control>,
    signals: Arc<Signals>,
}

impl Rig {
    fn new() -> Self {
        Self::with(manual_sync(10))
    }

    fn with(options: EngineOptions) -> Self {
        let fx = Fixture::new();
        fx.server.set_idle(true);
        let account = fx.configured_account("ada@example.com").id;
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let shared = Shared::new(fx.services(), options);
        let (requests, signals) = shared.attach_worker(account);
        Self {
            fx,
            shared,
            account,
            inbox,
            requests,
            signals,
        }
    }

    /// The mailbox the next request of the worker asks to sync.
    fn next_request(&self) -> MailboxId {
        match self.requests.recv_timeout(Duration::from_secs(30)) {
            Ok(Control::SyncMailbox(mailbox)) => mailbox,
            Ok(_) => panic!("the listener asks for mailbox syncs only"),
            Err(error) => panic!("no request: {error}"),
        }
    }
}

#[test]
fn a_listener_has_the_inbox_synced_when_it_starts_and_whenever_the_server_reports_news() {
    let rig = Rig::new();
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        // Mail that came before it listened is nobody else's to announce.
        assert_eq!(rig.next_request(), rig.inbox);
        rig.fx
            .server
            .wait_for_calls("the listener to idle", |calls| calls.contains(&Call::Idle));
        rig.signals.mailbox_started(rig.inbox);

        rig.fx
            .server
            .deliver("INBOX", "news", crate::testing::unseen());
        assert_eq!(rig.next_request(), rig.inbox);

        stop.stop();
        listener.join().unwrap();
    });

    assert_eq!(rig.fx.server.interrupts(), 1);
    assert_eq!(
        rig.fx.server.connects(),
        1,
        "one connection for the whole time"
    );
    assert!(rig.fx.server.calls().contains(&Call::Logout));
}

#[test]
fn a_listener_whose_login_is_refused_ends_instead_of_retrying() {
    let rig = Rig::new();
    rig.fx.server.set_password("rotated");
    let stop = IdleStop::new();

    // Retrying would wait a poll interval (an hour here) before the second
    // login: this returns only if the listener gives up.
    run(&rig.shared, rig.account, &rig.signals, &stop, listen);

    assert_eq!(rig.fx.server.connects(), 1);
    assert!(rig.requests.try_recv().is_err());
}

#[test]
fn a_listener_of_a_stopped_account_ends_without_logging_in() {
    let rig = Rig::new();
    rig.signals.stop();
    let stop = IdleStop::new();

    run(&rig.shared, rig.account, &rig.signals, &stop, listen);

    assert_eq!(rig.fx.server.connects(), 0);
}

#[test]
fn a_listener_whose_connection_fails_tries_again_after_the_retry_wait_not_the_poll_interval() {
    let rig = Rig::with(EngineOptions {
        retry_base: Duration::from_millis(2),
        retry_cap: Duration::from_millis(8),
        ..manual_sync(10)
    });
    rig.fx.server.set_unreachable(true);
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        // The poll interval is an hour: a third attempt shows that the
        // retry wait decides.
        rig.fx.server.wait_for_connects(3);
        stop.stop();
        listener.join().unwrap();
    });
}

/// Runs one connection of `rig`'s listener until the server drops it, after
/// `during` ran while it waited. Whether that wait held.
fn held_until_dropped(rig: &Rig, during: impl FnOnce()) -> bool {
    let stop = IdleStop::new();
    let ctx = Ctx {
        shared: &rig.shared,
        account: rig.account,
        signals: &rig.signals,
    };
    thread::scope(|scope| {
        let listener = scope.spawn(|| listen(&ctx, &stop));
        rig.fx
            .server
            .wait_for_calls("the listener to wait", |calls| {
                calls.contains(&Call::Idle) || calls.contains(&Call::WaitChanges)
            });
        during();
        rig.fx.server.sever();
        assert!(listener.join().unwrap().is_err());
    });
    stop.take_held()
}

#[test]
fn a_connection_dropped_as_soon_as_it_waits_does_not_end_the_failures_before_it() {
    for notify in [false, true] {
        let rig = Rig::with(EngineOptions {
            retry_base: Duration::from_secs(30),
            ..manual_sync(10)
        });
        rig.fx.server.offer(|features| features.notify = notify);

        assert!(!held_until_dropped(&rig, || {}), "notify: {notify}");
    }
}

#[test]
fn a_connection_dropped_after_a_wait_of_the_retry_base_ends_the_failures_before_it() {
    for notify in [false, true] {
        let rig = Rig::with(EngineOptions {
            retry_base: Duration::from_secs(30),
            ..manual_sync(10)
        });
        rig.fx.server.offer(|features| features.notify = notify);
        let began = rig.shared.clock.now();

        let held = held_until_dropped(&rig, || rig.fx.clock.set(began + 30));

        assert!(held, "notify: {notify}");
    }
}

#[test]
fn a_connection_lost_after_it_listened_does_not_make_the_next_wait_longer() {
    // Were the waits to double each time, the twentieth would take minutes.
    let rig = Rig::with(EngineOptions {
        retry_base: Duration::from_millis(1),
        retry_cap: Duration::from_secs(3600),
        ..manual_sync(10)
    });
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        for times in 1..=20 {
            rig.fx
                .server
                .wait_for_calls("the listener to idle again", |calls| {
                    calls.iter().filter(|call| **call == Call::Idle).count() >= times
                });
            rig.fx.clock.set(rig.shared.clock.now() + 1);
            rig.fx.server.sever();
        }
        stop.stop();
        listener.join().unwrap();
    });
}

#[test]
fn a_notify_listener_has_the_worker_sync_a_changed_folder_tree_and_then_watches_the_new_folder() {
    let rig = Rig::new();
    rig.fx.server.offer(|features| features.notify = true);
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        assert_eq!(rig.next_request(), rig.inbox);
        rig.fx
            .server
            .wait_for_calls("the listener to wait for news", |calls| {
                calls.contains(&Call::WaitChanges)
            });
        rig.signals.mailbox_started(rig.inbox);

        // A mailbox made elsewhere: the whole account is synced, folder list
        // included, not one mailbox.
        rig.fx.server.add_mailbox("Projects", None);
        match rig.requests.recv_timeout(Duration::from_secs(30)) {
            Ok(Control::Sync) => {}
            Ok(_) => panic!("a changed folder tree asks for a full sync"),
            Err(error) => panic!("no request: {error}"),
        }

        // The worker stores the folder. The listener then asks the server
        // for news of it too, and has the worker look at it once: mail that
        // came before the request reached the server is announced by nobody.
        let projects = rig
            .fx
            .storage
            .seed_mailbox(rig.account, "Projects", MailboxRole::Other, 1);
        assert_eq!(rig.next_request(), projects);
        assert!(rig.fx.server.calls().iter().any(|call| {
            matches!(call, Call::Notify { others, .. }
                if others.iter().any(|name| name == "Projects"))
        }));

        // Mail that lands there later is heard of.
        rig.signals.mailbox_started(projects);
        rig.fx
            .server
            .deliver("Projects", "for the new folder", crate::testing::unseen());
        assert_eq!(rig.next_request(), projects);

        stop.stop();
        listener.join().unwrap();
    });
}

#[test]
fn a_notify_listener_whose_stored_folders_do_not_change_still_hears_of_inbox_mail() {
    let rig = Rig::new();
    rig.fx.server.offer(|features| features.notify = true);
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        assert_eq!(rig.next_request(), rig.inbox);
        rig.fx
            .server
            .wait_for_calls("the listener to wait for news", |calls| {
                calls.contains(&Call::WaitChanges)
            });

        // The worker (this test) stores no new folder: the looks for one end
        // without a change, and the inbox is still watched.
        rig.fx.server.add_mailbox("Projects", None);
        match rig.requests.recv_timeout(Duration::from_secs(30)) {
            Ok(Control::Sync) => {}
            Ok(_) => panic!("a changed folder tree asks for a full sync"),
            Err(error) => panic!("no request: {error}"),
        }
        // Mail of the inbox is still heard of after the looks for a new
        // folder have run their course.
        rig.signals.mailbox_started(rig.inbox);
        rig.fx
            .server
            .deliver("INBOX", "news", crate::testing::unseen());
        assert_eq!(rig.next_request(), rig.inbox);

        stop.stop();
        listener.join().unwrap();
    });
}

#[test]
fn without_notify_the_listener_also_waits_on_sent_over_a_connection_of_its_own() {
    let rig = Rig::new();
    rig.fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    let sent = rig
        .fx
        .storage
        .seed_mailbox(rig.account, "Sent", MailboxRole::Sent, 2);
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        let mut asked = [rig.next_request(), rig.next_request()];
        asked.sort();
        let mut expected = [rig.inbox, sent];
        expected.sort();
        assert_eq!(asked, expected);
        rig.fx
            .server
            .wait_for_calls("both mailboxes to idle", |calls| {
                calls.contains(&Call::IdleIn("INBOX".to_owned()))
                    && calls.contains(&Call::IdleIn("Sent".to_owned()))
            });
        rig.signals.mailbox_started(rig.inbox);
        rig.signals.mailbox_started(sent);

        rig.fx
            .server
            .deliver("Sent", "from another client", crate::testing::unseen());
        assert_eq!(rig.next_request(), sent);

        stop.stop();
        listener.join().unwrap();
    });

    assert_eq!(rig.fx.server.connects(), 2);
    assert_eq!(
        rig.fx.server.interrupts(),
        2,
        "stopping ends the extra connection too"
    );
}

#[test]
fn a_server_that_limits_connections_keeps_the_inbox_listener_and_drops_the_extra_one() {
    let rig = Rig::new();
    rig.fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    rig.fx
        .storage
        .seed_mailbox(rig.account, "Sent", MailboxRole::Sent, 2);
    rig.fx.server.set_connect_limit(1);
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        assert_eq!(rig.next_request(), rig.inbox);
        rig.fx.server.wait_for_connects(2);
        rig.fx.server.wait_for_calls("the inbox to idle", |calls| {
            calls.contains(&Call::IdleIn("INBOX".to_owned()))
        });
        rig.signals.mailbox_started(rig.inbox);
        rig.fx
            .server
            .deliver("INBOX", "news", crate::testing::unseen());
        assert_eq!(rig.next_request(), rig.inbox);

        stop.stop();
        listener.join().unwrap();
    });

    assert!(
        !rig.fx
            .server
            .calls()
            .contains(&Call::IdleIn("Sent".to_owned()))
    );
}

#[test]
fn without_notify_junk_all_mail_and_trash_follow_sent_within_the_connection_limit() {
    let rig = Rig::with(EngineOptions {
        idle_connections: 4,
        ..manual_sync(10)
    });
    for (name, role) in [
        ("Trash", MailboxRole::Trash),
        ("All Mail", MailboxRole::All),
        ("Junk", MailboxRole::Junk),
        ("Sent", MailboxRole::Sent),
    ] {
        rig.fx.server.add_mailbox(name, Some(role));
        rig.fx.storage.seed_mailbox(rig.account, name, role, 2);
    }
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        // The inbox and three extra connections; Trash, the last of the
        // roles by rank, does not fit under the limit of four.
        rig.fx
            .server
            .wait_for_calls("the four mailboxes to idle", |calls| {
                ["INBOX", "Sent", "Junk", "All Mail"]
                    .iter()
                    .all(|name| calls.contains(&Call::IdleIn((*name).to_owned())))
            });
        stop.stop();
        listener.join().unwrap();
    });

    // Each connection goes through the account's proxy, the extra ones on
    // their own threads too.
    assert_eq!(rig.fx.server.connect_scopes(), [Some(rig.account); 4]);
    assert!(
        !rig.fx
            .server
            .calls()
            .contains(&Call::IdleIn("Trash".to_owned()))
    );
}

#[test]
fn notify_watches_other_users_and_shared_folders_too() {
    use crate::{MailboxAccess, Storage};

    let rig = Rig::new();
    rig.fx.server.offer(|features| features.notify = true);
    rig.fx.server.add_mailbox("Other Users/bob", None);
    rig.fx
        .storage
        .seed_mailbox(rig.account, "Other Users/bob", MailboxRole::Other, 3);
    rig.fx
        .storage
        .clone()
        .set_mailbox_access(
            rig.account,
            &[MailboxAccess {
                remote: "Other Users/bob".to_owned(),
                shared: true,
                rights: None,
            }],
        )
        .unwrap();
    let stop = IdleStop::new();

    thread::scope(|scope| {
        let listener = scope.spawn(|| run(&rig.shared, rig.account, &rig.signals, &stop, listen));

        assert_eq!(rig.next_request(), rig.inbox);
        rig.fx
            .server
            .wait_for_calls("the listener to ask for news", |calls| {
                calls.contains(&Call::Notify {
                    selected: Some("INBOX".to_owned()),
                    others: vec!["Other Users/bob".to_owned()],
                })
            });
        stop.stop();
        listener.join().unwrap();
    });
}
