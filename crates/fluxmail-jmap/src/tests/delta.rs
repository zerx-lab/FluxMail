//! `changes`: deltas that catch arrivals, removals, keyword and mailbox
//! changes, and what happens when the server cannot calculate them.

use fluxmail_engine::{Delta, RemoteErrorKind, RemoteItem, StoreSession};

use super::fake::{Fake, Mail};
use super::{connect, inbox, seed, subjects};

/// A session with three emails (`m1`..`m3`) listed once: the session, the
/// ids and the state to continue from.
fn started(fake: &Fake) -> (Box<dyn StoreSession>, Vec<String>, String) {
    let ids = seed(fake, 3);
    let mut session = connect(fake);
    let first = session.changes(&inbox(fake), None, 50).unwrap();
    assert_eq!(first.upserted.len(), 3);
    (session, ids, first.state)
}

fn archive(fake: &Fake) -> String {
    fake.with(|model| model.mailbox("Archive"))
}

fn move_to_archive(fake: &Fake, id: &str) {
    let (inbox_id, archive_id) = (inbox(fake), archive(fake));
    fake.with(|model| {
        model.edit(id, |email| {
            email.mailboxes.remove(&inbox_id);
            email.mailboxes.insert(archive_id);
        });
    });
}

/// Follows `more` until the server has nothing left: everything upserted,
/// everything removed, the final state, the number of calls.
fn drain(
    session: &mut dyn StoreSession,
    folder: &str,
    mut state: String,
    limit: u32,
) -> (Vec<RemoteItem>, Vec<String>, String, usize) {
    let (mut upserted, mut removed, mut calls) = (Vec::new(), Vec::new(), 0);
    loop {
        let delta: Delta = session.changes(folder, Some(&state), limit).unwrap();
        calls += 1;
        assert!(!delta.reset);
        upserted.extend(delta.upserted);
        removed.extend(delta.removed);
        state = delta.state;
        if !delta.more {
            return (upserted, removed, state, calls);
        }
        assert!(calls < 20, "the server never runs out of changes");
    }
}

#[test]
fn an_arrival_is_one_request_and_nothing_else_is_listed() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    let new = fake.with(|model| model.add_email(&["Inbox"], Mail::new("m4")));
    fake.with(|model| model.add_email(&["Archive"], Mail::new("elsewhere")));
    fake.clear_log();

    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert_eq!(subjects(&delta.upserted), ["m4"]);
    assert_eq!(delta.upserted[0].id, new);
    assert_eq!(delta.arrived, [new]);
    assert!(delta.removed.is_empty() && !delta.more && !delta.reset);
    assert_ne!(delta.state, state);

    let requests = fake.api_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].methods(),
        [
            "Email/changes",
            "Email/queryChanges",
            "Email/get",
            "Email/get"
        ]
    );
    let calls = requests[0].calls();
    assert_eq!(calls[2].1["#ids"]["path"], "/added/*/id");
    assert_eq!(calls[3].1["#ids"]["path"], "/updated");

    // Nothing happened since: an empty delta that keeps the state.
    let again = session
        .changes(&inbox(&fake), Some(&delta.state), 50)
        .unwrap();
    assert!(again.upserted.is_empty() && again.removed.is_empty() && !again.more);
    assert_eq!(again.state, delta.state);
}

#[test]
fn a_keyword_change_is_a_delta_that_a_folder_query_alone_would_miss() {
    let fake = Fake::start();
    let (mut session, ids, state) = started(&fake);
    fake.with(|model| {
        model.edit(&ids[1], |email| {
            email.keywords.insert("$seen".into());
            email.keywords.insert("$flagged".into());
            email.keywords.insert("label-a".into());
        });
    });
    // A change to a message of another folder is of no interest.
    let other = fake.with(|model| model.add_email(&["Archive"], Mail::new("elsewhere")));
    fake.with(|model| {
        model.edit(&other, |email| {
            email.keywords.insert("$seen".into());
        });
    });

    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert_eq!(delta.upserted.len(), 1);
    let item = &delta.upserted[0];
    assert_eq!(item.id, ids[1]);
    assert!(item.flags.seen && item.flags.flagged);
    assert_eq!(item.keywords, ["label-a"]);
    assert!(delta.removed.is_empty());
    assert!(delta.arrived.is_empty(), "it was in the folder before");
}

#[test]
fn deletion_and_moving_away_are_removals() {
    let fake = Fake::start();
    let (mut session, ids, state) = started(&fake);
    fake.with(|model| model.remove(&ids[0]));
    move_to_archive(&fake, &ids[1]);

    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    let mut removed = delta.removed.clone();
    removed.sort();
    let mut expected = vec![ids[0].clone(), ids[1].clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(delta.upserted.is_empty(), "{:?}", subjects(&delta.upserted));
}

#[test]
fn moving_in_from_another_folder_is_an_arrival() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    let moved = fake.with(|model| model.add_email(&["Archive"], Mail::new("from the archive")));
    let state = session
        .changes(&inbox(&fake), Some(&state), 50)
        .unwrap()
        .state;
    let inbox_id = inbox(&fake);
    fake.with(|model| {
        model.edit(&moved, |email| {
            email.mailboxes.insert(inbox_id);
        });
    });

    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert_eq!(subjects(&delta.upserted), ["from the archive"]);
    assert_eq!(delta.arrived, [moved]);
    assert!(delta.removed.is_empty());
}

#[test]
fn a_message_that_came_and_went_is_not_listed() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    let fleeting = fake.with(|model| model.add_email(&["Inbox"], Mail::new("fleeting")));
    fake.with(|model| model.remove(&fleeting));
    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert!(delta.upserted.is_empty());
}

#[test]
fn without_folder_query_changes_the_email_changes_carry_the_delta() {
    let fake = Fake::start();
    fake.with(|model| model.config.query_changes = false);
    let (mut session, ids, state) = started(&fake);
    assert!(!state.contains("\"q\""), "{state}");

    let new = fake.with(|model| model.add_email(&["Inbox"], Mail::new("m4")));
    fake.with(|model| model.add_email(&["Archive"], Mail::new("elsewhere")));
    fake.with(|model| {
        model.edit(&ids[0], |email| {
            email.keywords.insert("$seen".into());
        });
    });
    move_to_archive(&fake, &ids[1]);
    fake.with(|model| model.remove(&ids[2]));
    fake.clear_log();

    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    let mut upserted: Vec<&str> = delta.upserted.iter().map(|i| i.id.as_str()).collect();
    upserted.sort_unstable();
    let mut expected = vec![ids[0].as_str(), new.as_str()];
    expected.sort_unstable();
    assert_eq!(upserted, expected);
    assert_eq!(delta.arrived, [new.as_str()]);
    assert!(delta.removed.contains(&ids[1]));
    assert!(delta.removed.contains(&ids[2]));
    assert!(!delta.reset);

    let requests = fake.api_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].methods(),
        ["Email/changes", "Email/get", "Email/get"]
    );
}

#[test]
fn history_the_server_forgot_starts_the_folder_over() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    let new = fake.with(|model| model.add_email(&["Inbox"], Mail::new("m4")));
    fake.with(|model| model.forget_history());

    let delta = session.changes(&inbox(&fake), Some(&state), 2).unwrap();
    assert!(delta.reset);
    assert!(!delta.more);
    // The newest `limit` of the folder, nothing removed.
    assert_eq!(subjects(&delta.upserted), ["m4", "m3"]);
    assert_eq!(delta.upserted[0].id, new);
    assert!(delta.removed.is_empty());

    // The state that came with the reset works.
    fake.with(|model| drop(model.add_email(&["Inbox"], Mail::new("m5"))));
    let next = session
        .changes(&inbox(&fake), Some(&delta.state), 2)
        .unwrap();
    assert!(!next.reset);
    assert_eq!(subjects(&next.upserted), ["m5"]);
}

#[test]
fn a_server_that_stopped_calculating_query_changes_keeps_the_email_checkpoint() {
    let fake = Fake::start();
    let (mut session, ids, state) = started(&fake);
    assert!(state.contains("\"q\""), "{state}");
    move_to_archive(&fake, &ids[0]);
    fake.with(|model| {
        model.config.query_changes = false;
        model.remove(&ids[1]);
        model.add_email(&["Inbox"], Mail::new("m4"));
    });
    let (upserted, removed, state, calls) = drain(session.as_mut(), &inbox(&fake), state, 2);
    assert_eq!(subjects(&upserted), ["m4"]);
    assert_eq!(removed.len(), 2);
    assert!(removed.contains(&ids[0]));
    assert!(removed.contains(&ids[1]));
    assert_eq!(calls, 2);
    assert!(!state.contains("\"q\""), "{state}");
}

/// Moves email `id` into the inbox as well, the way another client would.
fn move_in(fake: &Fake, id: &str) {
    let inbox_id = inbox(fake);
    fake.with(|model| {
        model.edit(id, |email| {
            email.mailboxes.insert(inbox_id);
        });
    });
}

fn star(fake: &Fake, id: &str) {
    fake.with(|model| {
        model.edit(id, |email| {
            email.keywords.insert("$flagged".into());
        });
    });
}

fn methods(fake: &Fake) -> Vec<String> {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.methods())
        .collect()
}

#[test]
fn too_many_query_changes_cost_the_query_state_only_until_the_next_delta() {
    let fake = Fake::start();
    let old = fake.with(|model| model.add_email(&["Archive"], Mail::new("old").at(1_000)));
    let (mut session, _, state) = started(&fake);
    fake.with(|model| {
        for n in 4..=8 {
            model.add_email(&["Inbox"], Mail::new(&format!("m{n}")));
        }
    });
    let (upserted, _, state, _) = drain(session.as_mut(), &inbox(&fake), state, 2);
    assert_eq!(upserted.len(), 5);

    // The folder is queried anew, and nothing that happens meanwhile is lost.
    let new = fake.with(|model| model.add_email(&["Inbox"], Mail::new("m9")));
    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert!(!delta.reset);
    assert_eq!(delta.arrived, [new]);

    move_in(&fake, &old);
    fake.clear_log();
    let delta = session
        .changes(&inbox(&fake), Some(&delta.state), 50)
        .unwrap();
    assert_eq!(delta.arrived, [old]);
    let methods = methods(&fake);
    assert!(methods.iter().any(|name| name == "Email/queryChanges"));
    assert!(!methods.iter().any(|name| name == "Email/query"));
}

#[test]
fn without_query_changes_mail_moved_in_is_told_from_mail_that_changed() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.query_changes = false;
        model.config.max_query_limit = Some(2);
    });
    let moved = fake.with(|model| model.add_email(&["Archive"], Mail::new("old").at(1_000)));
    let ids = seed(&fake, 5);
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    // Three of the five were never listed.
    let first = session.changes(&folder, None, 2).unwrap();
    let state = session.changes(&folder, Some(&first.state), 50).unwrap();

    star(&fake, &ids[0]);
    move_in(&fake, &moved);
    fake.clear_log();
    let delta = session.changes(&folder, Some(&state.state), 50).unwrap();
    assert_eq!(delta.upserted.len(), 2);
    assert_eq!(delta.arrived, [moved.as_str()]);
    assert!(!methods(&fake).iter().any(|name| name == "Email/query"));

    // Now it is old mail as well, until it leaves and comes back.
    star(&fake, &moved);
    let delta = session.changes(&folder, Some(&delta.state), 50).unwrap();
    assert_eq!(delta.upserted.len(), 1);
    assert!(delta.arrived.is_empty(), "{:?}", delta.arrived);
    move_to_archive(&fake, &moved);
    let delta = session.changes(&folder, Some(&delta.state), 50).unwrap();
    assert_eq!(delta.removed, [moved.as_str()]);
    move_in(&fake, &moved);
    let delta = session.changes(&folder, Some(&delta.state), 50).unwrap();
    assert_eq!(delta.arrived, [moved]);
}

#[test]
fn a_checkpoint_that_lost_its_query_state_long_ago_still_tells_arrivals() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let moved = fake.with(|model| model.add_email(&["Archive"], Mail::new("moved")));
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    let first = session.changes(&folder, None, 2).unwrap();
    // As written before the folder's members were kept.
    let mut text: serde_json::Value = serde_json::from_str(&first.state).unwrap();
    text.as_object_mut().unwrap().remove("q");
    move_in(&fake, &moved);
    star(&fake, &ids[0]);

    let delta = session
        .changes(&folder, Some(&text.to_string()), 50)
        .unwrap();
    assert!(!delta.reset);
    assert_eq!(delta.upserted.len(), 2);
    assert_eq!(delta.arrived, [moved]);
}

#[test]
fn a_server_that_only_claims_to_calculate_query_changes_is_not_asked_forever() {
    let fake = Fake::start();
    let old = fake.with(|model| model.add_email(&["Archive"], Mail::new("old").at(1_000)));
    let ids = seed(&fake, 3);
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    let mut state = session.changes(&folder, None, 2).unwrap().state;
    fake.with(|model| model.config.refuse_query_changes = Some("cannotCalculateChanges"));
    for _ in 0..3 {
        state = session.changes(&folder, Some(&state), 50).unwrap().state;
    }

    star(&fake, &ids[0]);
    move_in(&fake, &old);
    fake.clear_log();
    let delta = session.changes(&folder, Some(&state), 50).unwrap();
    assert_eq!(delta.arrived, [old]);
    let methods = methods(&fake);
    assert!(
        !methods.iter().any(|name| name.starts_with("Email/query")),
        "{methods:?}"
    );
}

#[test]
fn a_transient_query_changes_failure_does_not_discard_either_checkpoint() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    fake.with(|model| {
        model.config.refuse_query_changes = Some("serverFail");
        model.add_email(&["Inbox"], Mail::new("m4"));
    });
    let error = session
        .changes(&inbox(&fake), Some(&state), 50)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Deferred);
    fake.with(|model| model.config.refuse_query_changes = None);
    let delta = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert!(!delta.reset);
    assert_eq!(subjects(&delta.upserted), ["m4"]);
}

#[test]
fn an_older_checkpoint_keeps_legacy_backfill_behavior_without_resetting() {
    let fake = Fake::start();
    let (mut session, _, state) = started(&fake);
    let mut legacy = crate::state::DeltaState::decode(&state).unwrap();
    legacy.backfill = None;
    let legacy = legacy.encode();
    assert_eq!(session.checkpoint_has_older(Some(&legacy)), None);
    fake.with(|model| {
        model.add_email(&["Inbox"], Mail::new("m4"));
    });
    let delta = session.changes(&inbox(&fake), Some(&legacy), 2).unwrap();
    assert!(!delta.reset);
    assert_eq!(subjects(&delta.upserted), ["m4"]);
    assert_eq!(session.checkpoint_has_older(Some(&delta.state)), None);
}

#[test]
fn a_state_nobody_wrote_is_a_state_nobody_knows() {
    let fake = Fake::start();
    let (mut session, _, _) = started(&fake);
    for bogus in ["12345", "", "{\"e\": 5}", "{\"e\":\"e999999\"}"] {
        let delta = session.changes(&inbox(&fake), Some(bogus), 2).unwrap();
        assert!(delta.reset, "state {bogus:?}");
        assert_eq!(subjects(&delta.upserted), ["m3", "m2"]);
    }
}

#[test]
fn more_changes_are_fetched_page_by_page() {
    for query_changes in [true, false] {
        let fake = Fake::start();
        fake.with(|model| model.config.query_changes = query_changes);
        let (mut session, _, state) = started(&fake);
        let new: Vec<String> = fake.with(|model| {
            (4..=8)
                .map(|n| model.add_email(&["Inbox"], Mail::new(&format!("m{n}"))))
                .collect()
        });
        let (upserted, removed, _, calls) = drain(session.as_mut(), &inbox(&fake), state, 2);
        let mut got: Vec<&str> = upserted.iter().map(|i| i.id.as_str()).collect();
        got.sort_unstable();
        got.dedup();
        let mut expected: Vec<&str> = new.iter().map(String::as_str).collect();
        expected.sort_unstable();
        assert_eq!(got, expected, "query_changes {query_changes}");
        assert!(removed.is_empty());
        assert!(calls >= 3, "five arrivals, two per page: {calls} calls");
    }
}

#[test]
fn a_query_delta_larger_than_the_get_limit_falls_back_to_bounded_email_pages() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_get = 2);
    let (mut session, _, state) = started(&fake);
    fake.with(|model| {
        for n in 4..=8 {
            model.add_email(&["Inbox"], Mail::new(&format!("m{n}")));
        }
    });
    fake.clear_log();
    let first = session.changes(&inbox(&fake), Some(&state), 50).unwrap();
    assert!(!first.reset && first.more);
    assert_eq!(subjects(&first.upserted), ["m4", "m5"]);
    assert!(!first.state.contains("\"q\""), "{}", first.state);
    let (rest, removed, _, calls) = drain(session.as_mut(), &inbox(&fake), first.state, 50);
    assert!(removed.is_empty());
    assert_eq!(subjects(&rest), ["m6", "m7", "m8"]);
    assert_eq!(calls, 2);

    let requests = fake.api_requests();
    let calls = requests[0].calls();
    assert_eq!(calls[1].1["maxChanges"], 2);
    assert_eq!(requests.len(), 4);
    for (_, args) in requests.iter().flat_map(|request| request.calls()) {
        assert!(args["ids"].as_array().is_none_or(|ids| ids.len() <= 2));
    }
    assert!(requests[1..].iter().all(|request| {
        !request
            .methods()
            .iter()
            .any(|method| method == "Email/queryChanges")
    }));
}
