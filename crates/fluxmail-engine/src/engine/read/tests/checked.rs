//! The server shown before a search remains its only destination, including
//! on the next page, in a sync interlude and after a lost connection.

use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use fluxmail_proto::{
    Auth, Command, EmailAddress, Failure, FailureKind, MailboxRole, OAuthProvider, Query,
    RemoteSearch, Response, Search, SearchResult, SearchScope, ServerSettings, SyncState,
};

use super::{from_bob, message, subjects};
use crate::{
    Abandon, Engine, EngineOptions, Error, Storage,
    driver::{Job, Request, SearchApproval, SearchTarget},
    engine::rig::{Rig, is_idle, server},
    shared::{Control, Signals},
    testing::{Call, imap_settings, manual_sync, settings, unseen},
};

fn seeded() -> Rig {
    let fx = server();
    for minute in 0..3 {
        fx.server.deliver_raw(
            "INBOX",
            &message(
                &format!("stored {minute}"),
                &format!("Tue, 05 Mar 2024 09:0{minute}:00 +0000"),
            ),
            unseen(),
        );
    }
    let rig = Rig::new(fx);
    rig.fx.server.clear_calls();
    rig
}

fn request(rig: &Rig) -> Search {
    Search {
        scope: SearchScope::Account(rig.account),
        ..from_bob(10)
    }
}

fn address() -> EmailAddress {
    EmailAddress::parse("ada@example.com").unwrap()
}

fn changed() -> ServerSettings {
    let mut imap = imap_settings();
    imap.incoming.host = "new.example.org".to_owned();
    ServerSettings::Imap(imap)
}

fn checked(
    rig: &Rig,
    search: Search,
    address: EmailAddress,
    settings: ServerSettings,
) -> SearchResult {
    let Response::SearchChecked(result) = rig
        .engine
        .query(Query::SearchChecked {
            search,
            address,
            settings,
        })
        .unwrap()
    else {
        panic!("expected a checked search result")
    };
    result
}

fn searched(call: &Call) -> bool {
    matches!(
        call,
        Call::Search(_) | Call::SearchMailboxes(_) | Call::SearchFetch { .. }
    )
}

fn assert_local(result: &SearchResult) {
    assert_eq!(subjects(result), ["stored 2", "stored 1", "stored 0"]);
    assert_eq!(result.remote, RemoteSearch::NotRequested);
}

fn timed_search() -> Rig {
    let fx = server();
    fx.server.deliver_raw(
        "INBOX",
        &message("stored", "Tue, 05 Mar 2024 09:00:00 +0000"),
        unseen(),
    );
    let account = fx.configured_account("ada@example.com").id;
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(
        fx.services(),
        EngineOptions {
            fetch_timeout: Duration::from_millis(150),
            ..manual_sync(50)
        },
    );
    let events = engine.subscribe();
    release.send(()).unwrap();
    let rig = Rig {
        fx,
        engine,
        events,
        account,
    };
    rig.until(is_idle);
    rig.fx.server.clear_calls();
    rig
}

#[test]
fn a_discarded_search_never_starts_local_or_server_work() {
    let rig = seeded();
    let abandon = Abandon::default();
    abandon.abandon();
    for query in [
        Query::Search(Search {
            remote: false,
            ..request(&rig)
        }),
        Query::Search(request(&rig)),
        Query::SearchChecked {
            search: request(&rig),
            address: address(),
            settings: settings(),
        },
    ] {
        assert!(matches!(
            rig.engine.query_unless(query, &abandon),
            Err(Error::SearchStopped)
        ));
    }
    assert!(!rig.fx.server.calls().iter().any(searched));
    let result = checked(&rig, request(&rig), address(), settings());
    assert_eq!(subjects(&result), ["stored 2", "stored 1", "stored 0"]);
    assert!(rig.fx.server.calls().iter().any(searched));
}

#[test]
fn a_search_abandoned_during_select_never_sends_its_terms() {
    for checked in [false, true] {
        let rig = seeded();
        let abandon = Abandon::default();
        let stop = abandon.clone();
        rig.fx.server.drop_on(move |call| {
            if matches!(call, Call::Select(_) | Call::SelectQresync { .. }) {
                stop.abandon();
            }
            false
        });
        let query = if checked {
            Query::SearchChecked {
                search: request(&rig),
                address: address(),
                settings: settings(),
            }
        } else {
            Query::Search(request(&rig))
        };
        assert!(matches!(
            rig.engine.query_unless(query, &abandon),
            Err(Error::SearchStopped)
        ));
        assert!(!rig.fx.server.calls().iter().any(searched));
    }
}

#[test]
fn an_abandoned_search_stops_before_the_next_folder_and_account() {
    let fx = server();
    fx.configured_account("other@example.org");
    let rig = Rig::new(fx);
    loop {
        let Response::SyncStates(states) = rig.engine.query(Query::SyncStates).unwrap() else {
            panic!("expected account states")
        };
        assert_eq!(states.len(), 2);
        if states.iter().all(|sync| sync.state == SyncState::Idle) {
            break;
        }
        rig.events.recv_blocking().unwrap();
    }
    rig.fx.server.clear_calls();
    let abandon = Abandon::default();
    let stop = abandon.clone();
    rig.fx.server.drop_on(move |call| {
        if searched(call) {
            stop.abandon();
        }
        false
    });
    assert!(matches!(
        rig.engine
            .query_unless(Query::Search(from_bob(10)), &abandon),
        Err(Error::SearchStopped)
    ));
    assert_eq!(
        rig.fx
            .server
            .calls()
            .iter()
            .filter(|call| searched(call))
            .count(),
        1
    );
}

#[test]
fn a_timeout_does_not_turn_an_abandoned_search_into_a_local_answer() {
    let rig = timed_search();
    let abandon = Abandon::default();
    let stop = abandon.clone();
    let (release, wait) = mpsc::channel();
    let mut first = Some(wait);
    rig.fx.server.drop_on(move |call| {
        if searched(call)
            && let Some(wait) = first.take()
        {
            stop.abandon();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        false
    });
    let result = rig.engine.query_unless(
        Query::SearchChecked {
            search: request(&rig),
            address: address(),
            settings: settings(),
        },
        &abandon,
    );
    release.send(()).unwrap();
    rig.sync();
    assert!(matches!(result, Err(Error::SearchStopped)));
}

#[test]
fn a_checked_search_that_times_out_behind_sync_never_sends_its_terms() {
    let rig = timed_search();
    let release = rig.fx.server.hold_next_list();
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    rig.fx
        .server
        .wait_for_calls("a delayed mailbox list", |calls| {
            calls.contains(&Call::List)
        });
    let result = checked(&rig, request(&rig), address(), settings());
    release.send(()).unwrap();
    rig.until(is_idle);
    // A second sync is a barrier for jobs still queued behind the first.
    rig.sync();
    assert_eq!(subjects(&result), ["stored"]);
    assert!(matches!(
        result.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Unavailable,
            ..
        })
    ));
    assert!(!rig.fx.server.calls().iter().any(searched));
    // A new explicit request may use this connection.
    assert_eq!(
        checked(&rig, request(&rig), address(), settings()).remote,
        RemoteSearch::Complete
    );
    assert!(rig.fx.server.calls().iter().any(searched));
}

#[test]
fn a_checked_search_that_times_out_in_one_folder_does_not_query_the_next() {
    let rig = timed_search();
    let (release, wait) = mpsc::channel();
    let mut first = Some(wait);
    rig.fx.server.drop_on(move |call| {
        if searched(call)
            && let Some(wait) = first.take()
        {
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        false
    });
    let result = checked(&rig, request(&rig), address(), settings());
    release.send(()).unwrap();
    rig.sync();
    assert_eq!(subjects(&result), ["stored"]);
    assert!(matches!(
        result.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Unavailable,
            ..
        })
    ));
    assert_eq!(
        rig.fx
            .server
            .calls()
            .iter()
            .filter(|call| searched(call))
            .count(),
        1
    );
}

#[test]
fn a_checked_search_rechecks_the_account_after_selecting_a_folder() {
    let rig = seeded();
    let mut storage = rig.fx.storage.clone();
    let owner = rig.account;
    rig.fx.server.drop_on(move |call| {
        if matches!(call, Call::Select(_) | Call::SelectQresync { .. }) {
            storage.set_account_settings(owner, &changed()).unwrap();
        }
        false
    });
    let result = checked(&rig, request(&rig), address(), settings());
    assert_eq!(subjects(&result), ["stored 2", "stored 1", "stored 0"]);
    assert!(matches!(
        result.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Conflict,
            ..
        })
    ));
    assert!(!rig.fx.server.calls().iter().any(searched));
}

#[test]
fn checked_imap_search_cannot_store_an_answer_after_changing_servers() {
    for chained in [false, true] {
        let rig = seeded();
        rig.fx.server.offer(|features| features.searchres = chained);
        rig.fx.server.deliver_raw(
            "INBOX",
            &message("private", "Tue, 05 Mar 2024 10:10:00 +0000"),
            unseen(),
        );
        let mut storage = rig.fx.storage.clone();
        let owner = rig.account;
        rig.fx.server.drop_on(move |call| {
            if matches!(call, Call::SearchFetch { .. } | Call::FetchUids(_)) {
                storage.set_account_settings(owner, &changed()).unwrap();
            }
            false
        });
        let result = checked(&rig, request(&rig), address(), settings());
        assert!(matches!(
            result.remote,
            RemoteSearch::Failed(Failure {
                kind: FailureKind::Conflict,
                ..
            })
        ));
        assert_eq!(subjects(&result), ["stored 2", "stored 1", "stored 0"]);
        let inbox = rig.mailbox("INBOX").id;
        assert_eq!(rig.messages(inbox).len(), 3, "chained={chained}");
    }
}

#[test]
fn a_checked_search_that_times_out_reconnecting_does_not_replay_its_terms() {
    let rig = timed_search();
    let release = rig.fx.server.hold_next_connect();
    let mut lost = false;
    rig.fx.server.drop_on(move |call| {
        if lost || !searched(call) {
            return false;
        }
        lost = true;
        true
    });
    let result = checked(&rig, request(&rig), address(), settings());
    release.send(()).unwrap();
    rig.sync();
    assert_eq!(subjects(&result), ["stored"]);
    assert!(matches!(
        result.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Unavailable,
            ..
        })
    ));
    assert_eq!(
        rig.fx
            .server
            .calls()
            .iter()
            .filter(|call| searched(call))
            .count(),
        1
    );
}

#[test]
fn checked_search_requires_one_account_and_no_credentials() {
    let rig = seeded();
    for scope in [
        SearchScope::All,
        SearchScope::Role(MailboxRole::Inbox),
        SearchScope::Mailbox(rig.mailbox("INBOX").id),
    ] {
        let result = rig.engine.query(Query::SearchChecked {
            search: Search {
                scope,
                ..request(&rig)
            },
            address: address(),
            settings: settings(),
        });
        assert!(matches!(result, Err(Error::InvalidSearch(_))));
    }
    let mut imap = imap_settings();
    let client = serde_json::from_value(serde_json::json!({
        "authorization_endpoint": "https://example.com/auth",
        "token_endpoint": "https://example.com/token",
        "client_id": "test",
        "client_secret": "must-not-be-sent"
    }))
    .unwrap();
    imap.auth = Auth::OAuth2(OAuthProvider::Custom(client));
    let result = rig.engine.query(Query::SearchChecked {
        search: request(&rig),
        address: address(),
        settings: ServerSettings::Imap(imap),
    });
    assert!(matches!(result, Err(Error::InvalidSearch(_))));
    assert!(!rig.fx.server.calls().iter().any(searched));
}

#[test]
fn checked_search_stays_local_for_a_stale_address_settings_or_paused_login() {
    let rig = seeded();
    let search = request(&rig);
    let wrong = EmailAddress::parse("someone@example.com").unwrap();
    assert_local(&checked(&rig, search.clone(), wrong, settings()));
    assert_local(&checked(&rig, search.clone(), address(), changed()));
    let mut local = search.clone();
    local.remote = false;
    assert_local(&checked(&rig, local, address(), settings()));
    let signals = Signals::default();
    for kind in [FailureKind::RateLimited, FailureKind::Unauthenticated] {
        rig.engine.shared.set_state(
            rig.account,
            SyncState::Failed(Failure::new(kind, "paused")),
            &signals,
        );
        assert_local(&checked(&rig, search.clone(), address(), settings()));
    }
    assert!(!rig.fx.server.calls().iter().any(searched));
    // Unlike a paused login, a previous network outage permits an explicit retry.
    rig.engine.shared.set_state(
        rig.account,
        SyncState::Failed(Failure::new(FailureKind::Unavailable, "offline")),
        &signals,
    );
    assert_eq!(
        checked(&rig, search, address(), settings()).remote,
        RemoteSearch::Complete
    );
    assert!(rig.fx.server.calls().iter().any(searched));
}

#[test]
fn checked_search_pages_on_the_approved_connection_and_never_crosses_a_reconfiguration() {
    let rig = seeded();
    rig.fx.server.deliver_raw(
        "INBOX",
        &message("only on server", "Tue, 05 Mar 2024 10:00:00 +0000"),
        unseen(),
    );
    let mut page = Search {
        limit: 1,
        ..request(&rig)
    };
    let first = checked(&rig, page.clone(), address(), settings());
    assert_eq!(first.remote, RemoteSearch::Complete);
    assert_eq!(subjects(&first), ["only on server"]);
    page.cursor = Some(first.next.unwrap());
    let second = checked(&rig, page.clone(), address(), settings());
    assert_eq!(second.remote, RemoteSearch::Complete);
    assert_eq!(subjects(&second), ["stored 2"]);
    page.cursor = Some(second.next.unwrap());

    // Settings have been committed, but the worker is still serving over
    // the previous connection. Neither approval can use it at this point.
    rig.fx
        .storage
        .clone()
        .set_account_settings(rig.account, &changed())
        .unwrap();
    rig.fx.server.clear_calls();
    let old = checked(&rig, page.clone(), address(), settings());
    assert_eq!(old.remote, RemoteSearch::NotRequested);
    assert_eq!(subjects(&old), ["stored 1"]);
    let fresh = checked(&rig, page.clone(), address(), changed());
    assert!(matches!(
        fresh.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Conflict,
            ..
        })
    ));
    assert_eq!(subjects(&fresh), ["stored 1"]);
    assert!(!rig.fx.server.calls().iter().any(searched));

    let rig = rig.restart();
    rig.fx.server.clear_calls();
    let old = checked(&rig, page.clone(), address(), settings());
    assert_eq!(old.remote, RemoteSearch::NotRequested);
    assert!(!rig.fx.server.calls().iter().any(searched));
    let fresh = checked(&rig, page, address(), changed());
    assert_eq!(fresh.remote, RemoteSearch::Complete);
    assert!(rig.fx.server.calls().iter().any(searched));
}

#[test]
fn a_checked_search_queued_during_sync_rechecks_the_account_before_using_the_live_session() {
    let rig = seeded();
    let release = rig.fx.server.hold_next_list();
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    rig.fx
        .server
        .wait_for_calls("a round blocked in LIST", |calls| {
            calls.contains(&Call::List)
        });
    let (reply, answer) = mpsc::channel();
    let job = Job {
        request: Request::Search {
            mailboxes: vec![rig.mailbox("INBOX").id],
            criteria: request(&rig).criteria,
            limit: 10,
            approval: Some(SearchApproval {
                target: Some(Arc::new(SearchTarget {
                    account: rig.account,
                    address: address(),
                    settings: settings(),
                })),
                ..SearchApproval::default()
            }),
        },
        reply,
        abandon: Abandon::default(),
    };
    assert!(
        rig.engine
            .shared
            .send(rig.account, Control::Request(Box::new(job)))
    );
    rig.fx
        .storage
        .clone()
        .set_account_settings(rig.account, &changed())
        .unwrap();
    release.send(()).unwrap();
    let result = answer.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(result, Err(Error::SearchTargetChanged)));
    assert!(!rig.fx.server.calls().iter().any(searched));
}

#[test]
fn a_checked_search_never_replays_the_original_terms_on_a_new_server_after_connection_loss() {
    let rig = seeded();
    let mut storage = rig.fx.storage.clone();
    let owner = rig.account;
    rig.fx.server.drop_on(move |call| {
        if !searched(call) {
            return false;
        }
        storage.set_account_settings(owner, &changed()).unwrap();
        true
    });
    let connections = rig.fx.server.connects();
    let result = checked(&rig, request(&rig), address(), settings());
    assert_eq!(subjects(&result), ["stored 2", "stored 1", "stored 0"]);
    assert!(matches!(
        result.remote,
        RemoteSearch::Failed(Failure {
            kind: FailureKind::Conflict,
            ..
        })
    ));
    assert_eq!(rig.fx.server.connects(), connections);
    assert_eq!(
        rig.fx
            .server
            .calls()
            .iter()
            .filter(|call| searched(call))
            .count(),
        1
    );
}
