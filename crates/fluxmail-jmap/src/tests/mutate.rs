//! Flags, moves, copies, deletions and folder management.

use std::collections::BTreeSet;

use fluxmail_engine::{FlagEdits, RemoteEdit, RemoteErrorKind, StoreSession};
use fluxmail_proto::MessageFlags;
use serde_json::json;

use super::fake::{Fake, Mail};
use super::{connect, inbox, seed};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn keywords(fake: &Fake, id: &str) -> BTreeSet<String> {
    fake.with(|model| model.email(id).keywords.clone())
}

fn mailboxes(fake: &Fake, id: &str) -> BTreeSet<String> {
    fake.with(|model| model.email(id).mailboxes.clone())
}

/// An edit of the flags set in `edited`, and of the keywords named.
fn edit(
    id: &str,
    flags: MessageFlags,
    edited: MessageFlags,
    added: &[&str],
    removed: &[&str],
) -> RemoteEdit {
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    RemoteEdit {
        id: id.to_owned(),
        flags,
        edits: FlagEdits {
            flags: edited,
            added: names(added),
            removed: names(removed),
            unsure: false,
        },
    }
}

#[test]
fn flags_become_keywords_in_one_request() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    fake.with(|model| {
        model.edit(&ids[1], |email| {
            email.keywords = ["$seen", "$draft", "theirs", "old/~"]
                .map(str::to_owned)
                .into();
        });
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let flagged = MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    };
    session
        .set_flags(&[
            edit(&ids[0], flagged, flagged, &["label-a"], &[]),
            edit(&ids[1], MessageFlags::default(), flagged, &[], &["old/~"]),
        ])
        .unwrap();

    assert_eq!(
        keywords(&fake, &ids[0]),
        set(&["$seen", "$flagged", "label-a"])
    );
    // What another client set and the edit does not name stays.
    assert_eq!(keywords(&fake, &ids[1]), set(&["$draft", "theirs"]));
    assert_eq!(keywords(&fake, &ids[2]), set(&[]));
    let requests = fake.api_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].methods(), ["Email/set"]);
    assert_eq!(
        requests[0].calls()[0].1["update"][&ids[0]],
        json!({"keywords/$seen": true, "keywords/$flagged": true, "keywords/label-a": true})
    );
}

#[test]
fn every_system_flag_has_its_keyword() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    let all = MessageFlags {
        seen: true,
        flagged: true,
        answered: true,
        draft: true,
        forwarded: true,
    };
    session
        .set_flags(&[edit(&ids[0], all, all, &[], &[])])
        .unwrap();
    assert_eq!(
        keywords(&fake, &ids[0]),
        set(&["$seen", "$flagged", "$answered", "$draft", "$forwarded"])
    );
    let delta = session.changes(&inbox(&fake), None, 10).unwrap();
    assert_eq!(delta.upserted[0].flags, all);
    assert!(delta.upserted[0].keywords.is_empty());
}

#[test]
fn updates_are_chunked_by_the_servers_limits() {
    for (max_calls, requests) in [(16, 1), (2, 2)] {
        let fake = Fake::start();
        fake.with(|model| {
            model.config.max_set = 2;
            model.config.max_calls = max_calls;
        });
        let ids = seed(&fake, 5);
        let mut session = connect(&fake);
        fake.clear_log();
        let flags = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        let changes: Vec<_> = ids
            .iter()
            .map(|id| edit(id, flags, flags, &[], &[]))
            .collect();
        session.set_flags(&changes).unwrap();
        assert!(ids.iter().all(|id| keywords(&fake, id) == set(&["$seen"])));
        assert_eq!(fake.api_requests().len(), requests, "max_calls {max_calls}");
        let calls: usize = fake.api_requests().iter().map(|r| r.methods().len()).sum();
        assert_eq!(calls, 3);
    }
}

#[test]
fn a_message_that_is_gone_does_not_stop_the_others() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    let flags = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    session
        .set_flags(&[
            edit("gone", flags, flags, &[], &[]),
            edit(&ids[0], flags, flags, &[], &[]),
        ])
        .unwrap();
    assert_eq!(keywords(&fake, &ids[0]), set(&["$flagged"]));
}

#[test]
fn moving_swaps_mailboxes_and_keeps_ids() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let mut session = connect(&fake);
    let (inbox_id, archive) = (inbox(&fake), fake.with(|m| m.mailbox("Archive")));
    fake.clear_log();
    let moved = session
        .move_items(&[ids[0].clone(), ids[1].clone()], &inbox_id, &archive)
        .unwrap();
    assert_eq!(
        moved,
        [
            (ids[0].clone(), ids[0].clone()),
            (ids[1].clone(), ids[1].clone())
        ]
    );
    assert_eq!(mailboxes(&fake, &ids[0]), set(&[&archive]));
    assert_eq!(mailboxes(&fake, &ids[2]), set(&[&inbox_id]));
    assert_eq!(fake.api_requests().len(), 1);
    assert_eq!(
        fake.api_requests()[0].calls()[0].1["update"][&ids[0]],
        json!({
            format!("mailboxIds/{inbox_id}"): null,
            format!("mailboxIds/{archive}"): true,
        })
    );

    // A message that is gone is left out of the answer.
    let moved = session
        .move_items(&[ids[2].clone(), "gone".to_owned()], &inbox_id, &archive)
        .unwrap();
    assert_eq!(moved, [(ids[2].clone(), ids[2].clone())]);

    // Moving to where it is needs no request.
    fake.clear_log();
    let same = session
        .move_items(&[ids[2].clone()], &archive, &archive)
        .unwrap();
    assert_eq!(same, [(ids[2].clone(), ids[2].clone())]);
    assert!(fake.requests().is_empty());
}

#[test]
fn copying_adds_a_mailbox() {
    let fake = Fake::start();
    let ids = seed(&fake, 2);
    let mut session = connect(&fake);
    let (inbox_id, archive) = (inbox(&fake), fake.with(|m| m.mailbox("Archive")));
    let copied = session.copy_items(&[ids[0].clone()], &archive).unwrap();
    assert_eq!(copied, [(ids[0].clone(), ids[0].clone())]);
    assert_eq!(mailboxes(&fake, &ids[0]), set(&[&inbox_id, &archive]));
    assert_eq!(mailboxes(&fake, &ids[1]), set(&[&inbox_id]));
}

#[test]
fn destroying_forgives_what_is_gone_and_chunks() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_set = 2);
    let ids = seed(&fake, 5);
    let mut session = connect(&fake);
    fake.clear_log();
    let mut doomed = ids[..4].to_vec();
    doomed.push("gone".to_owned());
    assert!(session.destroy(&doomed, &inbox(&fake)).unwrap().is_empty());
    assert_eq!(
        fake.with(|model| model.emails.keys().cloned().collect::<Vec<_>>()),
        [ids[4].clone()]
    );
    // Where they are now is asked first.
    assert_eq!(fake.api_requests().len(), 2);
    assert_eq!(fake.api_requests()[1].methods(), ["Email/set"; 2]);
}

#[test]
fn deleting_an_email_from_one_mailbox_leaves_it_in_the_others() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let mut session = connect(&fake);
    let (inbox_id, archive) = (inbox(&fake), fake.with(|m| m.mailbox("Archive")));
    session.copy_items(&ids[..1], &archive).unwrap();
    // Another client took this one out of the inbox.
    session.move_items(&ids[1..2], &inbox_id, &archive).unwrap();

    let stayed = session.destroy(&ids, &inbox_id).unwrap();
    assert_eq!(stayed, ids[..2]);
    assert_eq!(mailboxes(&fake, &ids[0]), set(&[&archive]));
    assert_eq!(mailboxes(&fake, &ids[1]), set(&[&archive]));
    assert!(!fake.with(|model| model.emails.contains_key(&ids[2])));

    // The last mailbox that holds them: now they go.
    assert!(session.destroy(&ids[..2], &archive).unwrap().is_empty());
    assert!(fake.with(|model| model.emails.is_empty()));
}

#[test]
fn a_failed_method_tells_a_passing_failure_from_a_refusal() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let archive = fake.with(|model| model.mailbox("Archive"));
    let mut session = connect(&fake);
    for (error_type, kind, refusal) in [
        ("serverUnavailable", RemoteErrorKind::Deferred, false),
        ("serverFail", RemoteErrorKind::Deferred, false),
        ("serverPartialFail", RemoteErrorKind::Unreachable, false),
        ("forbidden", RemoteErrorKind::Denied, true),
        ("accountReadOnly", RemoteErrorKind::Denied, true),
        ("invalidArguments", RemoteErrorKind::Protocol, true),
    ] {
        fake.with(|model| model.config.fail_method = Some(("Email/set", error_type)));
        let error = session
            .move_items(&ids, &inbox(&fake), &archive)
            .unwrap_err();
        assert_eq!(error.kind, kind, "{error_type}");
        assert_eq!(error.is_refusal(), refusal, "{error_type}");
        assert!(error.message.contains(error_type), "{}", error.message);
    }
}

#[test]
fn a_refused_email_tells_a_passing_failure_from_a_refusal() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    for (error_type, kind, refusal) in [
        ("rateLimit", RemoteErrorKind::RateLimited, false),
        ("serverFail", RemoteErrorKind::Deferred, false),
        ("overQuota", RemoteErrorKind::OverQuota, true),
        ("forbidden", RemoteErrorKind::Denied, true),
        ("tooLarge", RemoteErrorKind::InvalidInput, true),
        ("invalidProperties", RemoteErrorKind::Protocol, true),
    ] {
        fake.with(|model| {
            model
                .config
                .refuse_emails
                .insert(ids[0].clone(), error_type)
        });
        for error in [
            session.mark_read(&ids).unwrap_err(),
            session.destroy(&ids, &inbox(&fake)).unwrap_err(),
        ] {
            assert_eq!(error.kind, kind, "{error_type}");
            assert_eq!(error.is_refusal(), refusal, "{error_type}");
        }
    }
}

#[test]
fn a_failure_that_may_pass_is_reported_over_a_refusal() {
    let fake = Fake::start();
    // One request per email, so that the order of the answers is known.
    let ids = seed(&fake, 3);
    fake.with(|model| {
        model.config.max_set = 1;
        model.config.refuse_emails = [
            (ids[0].clone(), "forbidden"),
            (ids[1].clone(), "rateLimit"),
            (ids[2].clone(), "forbidden"),
        ]
        .into();
    });
    let mut session = connect(&fake);
    let error = session.mark_read(&ids).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    let error = session.destroy(&ids, &inbox(&fake)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
}

#[test]
fn folders_are_created_renamed_moved_and_subscribed() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let projects = session.create_folder(None, "Projects", None).unwrap();
    let child = session
        .create_folder(Some(&projects), "2026", None)
        .unwrap();
    let find = |session: &mut Box<dyn StoreSession>, id: &str| {
        session
            .folders()
            .unwrap()
            .into_iter()
            .find(|f| f.id == id)
            .unwrap()
    };
    let created = find(&mut session, &child);
    assert_eq!(
        (created.name.as_str(), created.parent.as_deref()),
        ("2026", Some(projects.as_str()))
    );
    assert!(find(&mut session, &projects).subscribed);

    session.rename_folder(&child, None, "Old").unwrap();
    let renamed = find(&mut session, &child);
    assert_eq!(
        (renamed.name.as_str(), renamed.parent.clone()),
        ("Old", None)
    );

    session.set_subscribed(&child, false).unwrap();
    assert!(!find(&mut session, &child).subscribed);
    session.set_subscribed(&child, true).unwrap();
    assert!(find(&mut session, &child).subscribed);

    let error = session.create_folder(None, "", None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    let error = session
        .create_folder(Some("no-parent"), "Orphan", None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("Orphan"), "{}", error.message);
}

#[test]
fn deleting_a_folder_takes_the_messages_only_it_holds() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let work = session.create_folder(None, "Work", None).unwrap();
    let (only_work, shared) = fake.with(|model| {
        let work_id = model.mailbox("Work");
        let only = model.add_email(&["Archive"], Mail::new("only in work"));
        model.edit(&only, |e| e.mailboxes = [work_id.clone()].into());
        let shared = model.add_email(&["Inbox"], Mail::new("shared"));
        model.edit(&shared, |e| {
            e.mailboxes.insert(work_id);
        });
        (only, shared)
    });
    fake.clear_log();
    session.delete_folder(&work).unwrap();

    assert!(fake.with(|model| !model.mailboxes.contains_key(&work)));
    assert!(fake.with(|model| !model.emails.contains_key(&only_work)));
    assert_eq!(mailboxes(&fake, &shared), set(&[&inbox(&fake)]));
    let args = &fake.api_requests()[0].calls()[0].1;
    assert_eq!(args["onDestroyRemoveEmails"], true);
    assert_eq!(args["destroy"], json!([work]));
}

#[test]
fn a_folder_with_subfolders_cannot_be_deleted() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let parent = session.create_folder(None, "Parent", None).unwrap();
    session.create_folder(Some(&parent), "Child", None).unwrap();
    let error = session.delete_folder(&parent).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("mailboxHasChild"),
        "{}",
        error.message
    );
}

#[test]
fn unread_ids_come_from_a_query_alone_and_are_paged_to_the_servers_cap() {
    let fake = Fake::start();
    let ids = seed(&fake, 6);
    fake.with(|model| {
        model.config.max_query_limit = Some(2);
        model.edit(&ids[0], |email| email.keywords = set(&["$seen"]));
        // Arrived after the cut: the command did not cover it.
        model.edit(&ids[5], |email| email.received = 4_100_000_000);
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let listed = session.unread_ids(&inbox(&fake), 4_000_000_000).unwrap();

    let expected: BTreeSet<String> = ids[1..5].iter().cloned().collect();
    assert_eq!(listed.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert_eq!(listed.len(), 4);
    let requests = fake.api_requests();
    assert!(requests.iter().all(|r| r.methods() == ["Email/query"]));
    assert_eq!(requests.len(), 3);
    let last = &requests[2].calls()[0].1;
    assert_eq!(last["position"], 4);
    assert_eq!(
        last["filter"]["conditions"][1],
        json!({"notKeyword": "$seen"})
    );
}

#[test]
fn marking_read_adds_only_the_seen_keyword_in_the_servers_chunks() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_set = 2);
    let ids = seed(&fake, 5);
    fake.with(|model| {
        model.edit(&ids[0], |email| email.keywords = set(&["label-a"]));
    });
    let mut session = connect(&fake);
    fake.clear_log();
    session.mark_read(&ids).unwrap();

    assert_eq!(keywords(&fake, &ids[0]), set(&["$seen", "label-a"]));
    assert!(
        ids[1..]
            .iter()
            .all(|id| keywords(&fake, id) == set(&["$seen"]))
    );
    let requests = fake.api_requests();
    let calls: Vec<_> = requests.iter().flat_map(|r| r.calls()).collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[0].1["update"][&ids[1]],
        json!({"keywords/$seen": true})
    );
}

#[test]
fn marking_read_skips_a_message_that_is_gone() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    session
        .mark_read(&["gone".to_owned(), ids[0].clone()])
        .unwrap();
    assert_eq!(keywords(&fake, &ids[0]), set(&["$seen"]));
}

#[test]
fn junk_keywords_of_imap_spelling_are_stored_as_jmap_spells_them() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    let flags = MessageFlags::default();
    session
        .set_flags(&[edit(&ids[0], flags, flags, &["$Junk", "Work"], &[])])
        .unwrap();
    assert_eq!(keywords(&fake, &ids[0]), set(&["$junk", "work"]));

    // Marking it as not junk replaces the one with the other.
    session
        .set_flags(&[edit(&ids[0], flags, flags, &["$NotJunk"], &["$Junk"])])
        .unwrap();
    assert_eq!(keywords(&fake, &ids[0]), set(&["$notjunk", "work"]));
    // Listed again, the server's spelling is what the engine matches
    // without regard to case.
    let delta = session.changes(&inbox(&fake), None, 10).unwrap();
    assert_eq!(delta.upserted[0].keywords, ["$notjunk", "work"]);
}
