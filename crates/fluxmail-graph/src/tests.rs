//! The Graph session against a fake server on loopback HTTP.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use fluxmail_engine::{
    ClientCertificate, Credential, DsnNotify, DsnRequest, Envelope, Login, RemoteError,
    RemoteErrorKind, RemoteItem, StoreConnector, StoreFeatures, StoreSession,
};
use fluxmail_proto::{Correspondent, MailboxRole, MessageFlags, SearchCriteria};
use mail_parser::MessageParser;
use serde_json::json;

use crate::GraphConnector;
use crate::fake::{
    BatchFault, DRAFTS, FakeGraph, Gate, INBOX, JUNK, PutFault, ROOT, SENT, TOKEN, TRASH,
};

const T0: i64 = 1_700_000_000;

fn login(credential: Credential<'_>) -> Login<'_> {
    Login {
        username: "",
        credential,
    }
}

fn open(fake: &FakeGraph) -> Box<dyn StoreSession> {
    GraphConnector::at(&fake.api())
        .connect("ignored", &login(Credential::Bearer(TOKEN)))
        .unwrap()
}

fn open_error(fake: &FakeGraph, credential: Credential<'_>) -> RemoteError {
    GraphConnector::at(&fake.api())
        .connect("", &login(credential))
        .err()
        .expect("the connect should fail")
}

fn add(fake: &FakeGraph, folder: &str, subject: &str, at: i64) -> String {
    fake.state().message(folder, subject, at)
}

fn ids(items: &[RemoteItem]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

/// How many requests the server has seen: a mark for [`calls_since`].
fn mark(fake: &FakeGraph) -> usize {
    fake.state().requests.len()
}

/// `METHOD /path` of every request since `mark`, queries cut off.
fn calls_since(fake: &FakeGraph, mark: usize) -> Vec<String> {
    fake.state()
        .requests
        .iter()
        .skip(mark)
        .map(|request| {
            let path = request.target.split('?').next().unwrap_or("");
            format!("{} {path}", request.method)
        })
        .collect()
}

/// The sub-requests of batches since `sub_mark`.
fn sub_calls_since(fake: &FakeGraph, sub_mark: usize) -> Vec<String> {
    fake.state()
        .sub_requests
        .iter()
        .skip(sub_mark)
        .map(|request| {
            let path = request.target.split('?').next().unwrap_or("");
            format!("{} {path}", request.method)
        })
        .collect()
}

fn sub_mark(fake: &FakeGraph) -> usize {
    fake.state().sub_requests.len()
}

/// What the server found wrong with the client over the whole test.
fn assert_clean(fake: &FakeGraph) {
    assert_eq!(fake.state().violations, Vec::<String>::new());
}

fn flags(seen: bool, flagged: bool) -> MessageFlags {
    MessageFlags {
        seen,
        flagged,
        ..MessageFlags::default()
    }
}

// ---- signing in -------------------------------------------------------

#[test]
fn a_password_is_refused_without_a_connection() {
    // Nothing listens here: a connection attempt would be Unreachable.
    let error = GraphConnector::at("http://127.0.0.1:1/v1.0")
        .connect("", &login(Credential::Password("hunter2")))
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(
        error.message.contains("not a password"),
        "{}",
        error.message
    );
}

#[test]
fn a_client_certificate_is_refused_without_a_connection() {
    let error = GraphConnector::at("http://127.0.0.1:1/v1.0")
        .connect(
            "",
            &login(Credential::ClientCertificate(ClientCertificate {
                certificates: b"",
                private_key: "",
            })),
        )
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(
        error.message.contains("not a TLS client certificate"),
        "{}",
        error.message
    );
}

#[test]
fn an_empty_token_is_refused_without_a_connection() {
    let error = GraphConnector::at("http://127.0.0.1:1/v1.0")
        .connect("", &login(Credential::Bearer("")))
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
}

#[test]
fn a_refused_token_is_rejected_when_connecting() {
    let fake = FakeGraph::start();
    let error = open_error(&fake, Credential::Bearer("stale-token"));
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
    assert!(error.message.contains("401"), "{}", error.message);
}

#[test]
fn connecting_resolves_the_well_known_folders_in_one_batch() {
    let fake = FakeGraph::start();
    let _session = open(&fake);
    let state = fake.state();
    assert_eq!(state.requests.len(), 1);
    assert_eq!(state.requests[0].method, "POST");
    assert_eq!(state.requests[0].target, "/v1.0/$batch");
    assert_eq!(state.sub_requests.len(), 7);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn graph_offers_rules_automatic_replies_and_deferred_sends_but_no_push_or_quota() {
    let fake = FakeGraph::start();
    let session = open(&fake);
    assert_eq!(
        session.features(),
        StoreFeatures {
            // Exchange Online's documented limit: 150 MB.
            max_upload: Some(150 * 1024 * 1024),
            rules: true,
            vacation: true,
            deferred_send: true,
            ..StoreFeatures::default()
        }
    );
}

// ---- folders ----------------------------------------------------------

#[test]
fn folders_come_with_roles_counts_and_parents() {
    let fake = FakeGraph::start();
    {
        let mut state = fake.state();
        state.folder("work", "Work", ROOT);
        state.folder("proj", "Projects", "work");
        state.folder("deep", "Deep", "proj");
        state.folder("secret", "Secret", ROOT).hidden = true;
        state.folder("secret-kid", "Under the hidden one", "secret");
        state.folder("arch", "Archive", ROOT);
        state.name_folder("archive", "arch");
    }
    let a = add(&fake, INBOX, "a", T0);
    add(&fake, INBOX, "b", T0 + 1);
    add(&fake, "deep", "c", T0 + 2);
    fake.state().update(&a, |m| m.read = true);

    let mut session = open(&fake);
    let mark = mark(&fake);
    let sub = sub_mark(&fake);
    let mut folders = session.folders().unwrap();
    folders.sort_by(|a, b| a.id.cmp(&b.id));

    let by_id = |id: &str| folders.iter().find(|f| f.id == id).unwrap();
    assert_eq!(folders.len(), 9, "{folders:?}");
    assert!(
        folders
            .iter()
            .all(|f| f.id != "secret" && f.id != "secret-kid"),
        "hidden folders are left out, and what they hold with them"
    );
    assert!(folders.iter().all(|f| f.id != ROOT));

    let inbox = by_id(INBOX);
    assert_eq!(
        (
            inbox.name.as_str(),
            inbox.role,
            inbox.total,
            inbox.unread,
            inbox.parent.as_deref()
        ),
        ("Inbox", Some(MailboxRole::Inbox), 2, 1, None)
    );
    assert_eq!(by_id(DRAFTS).role, Some(MailboxRole::Drafts));
    assert_eq!(by_id(SENT).role, Some(MailboxRole::Sent));
    assert_eq!(by_id(TRASH).role, Some(MailboxRole::Trash));
    assert_eq!(by_id(JUNK).role, Some(MailboxRole::Junk));
    assert_eq!(by_id("arch").role, Some(MailboxRole::Archive));
    assert_eq!(by_id("work").role, None);
    assert_eq!(by_id("work").parent, None);
    assert_eq!(by_id("proj").parent.as_deref(), Some("work"));
    assert_eq!(by_id("deep").parent.as_deref(), Some("proj"));
    assert_eq!((by_id("deep").total, by_id("deep").unread), (1, 1));
    assert!(folders.iter().all(|f| f.subscribed));

    // The whole tree, nested folders included, is one delta request.
    assert_eq!(calls_since(&fake, mark), ["GET /v1.0/me/mailFolders/delta"]);
    assert_eq!(sub_calls_since(&fake, sub), Vec::<String>::new());
    assert_clean(&fake);
}

#[test]
fn folders_follow_every_page() {
    let fake = FakeGraph::start();
    {
        let mut state = fake.state();
        state.page_cap = 2;
        for n in 0..4 {
            state.folder(&format!("top{n}"), &format!("Top {n}"), ROOT);
        }
        state.folder("kid", "Kid", "top0");
    }
    let mut session = open(&fake);
    let folders = session.folders().unwrap();
    // 5 well-known + 4 top-level + 1 nested.
    assert_eq!(folders.len(), 10, "{folders:?}");
    assert!(fake.state().count("mailFolders/delta?$skiptoken") >= 4);
    assert_clean(&fake);
}

#[test]
fn folders_are_created_renamed_moved_and_deleted() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);

    let work = session.create_folder(None, "Work", None).unwrap();
    let sub = session.create_folder(Some(&work), "Sub", None).unwrap();
    {
        let state = fake.state();
        let created = state.folders.iter().find(|f| f.id == sub).unwrap();
        assert_eq!(
            (created.name.as_str(), created.parent.as_str()),
            ("Sub", work.as_str())
        );
        let top = state.folders.iter().find(|f| f.id == work).unwrap();
        assert_eq!(top.parent, ROOT);
    }

    // Name only: a read and a PATCH, no move.
    let mark_a = mark(&fake);
    session.rename_folder(&sub, Some(&work), "Renamed").unwrap();
    assert_eq!(
        calls_since(&fake, mark_a),
        [
            format!("GET /v1.0/me/mailFolders/{sub}"),
            format!("PATCH /v1.0/me/mailFolders/{sub}")
        ]
    );

    // Parent only: a read and a move.
    let mark_b = mark(&fake);
    session.rename_folder(&sub, None, "Renamed").unwrap();
    assert_eq!(
        calls_since(&fake, mark_b),
        [
            format!("GET /v1.0/me/mailFolders/{sub}"),
            format!("POST /v1.0/me/mailFolders/{sub}/move")
        ]
    );
    assert_eq!(
        fake.state()
            .folders
            .iter()
            .find(|f| f.id == sub)
            .unwrap()
            .parent,
        ROOT
    );

    // Both.
    let mark_c = mark(&fake);
    session.rename_folder(&sub, Some(&work), "Both").unwrap();
    assert_eq!(calls_since(&fake, mark_c).len(), 3);
    {
        let state = fake.state();
        let moved = state.folders.iter().find(|f| f.id == sub).unwrap();
        assert_eq!(
            (moved.name.as_str(), moved.parent.as_str()),
            ("Both", work.as_str())
        );
    }

    // Nothing to change: only the read.
    let mark_d = mark(&fake);
    session.rename_folder(&sub, Some(&work), "Both").unwrap();
    assert_eq!(calls_since(&fake, mark_d).len(), 1);

    // Deleting takes the folder, its subfolders and their messages for good.
    add(&fake, &sub, "inside", T0);
    let mark_e = mark(&fake);
    session.delete_folder(&work).unwrap();
    assert_eq!(
        calls_since(&fake, mark_e),
        [format!("POST /v1.0/me/mailFolders/{work}/permanentDelete")]
    );
    {
        let state = fake.state();
        assert!(state.folders.iter().all(|f| f.id != work && f.id != sub));
        assert!(state.messages.is_empty());
    }
    assert_clean(&fake);
}

#[test]
fn folder_subscriptions_are_not_offered() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let error = session.set_subscribed(INBOX, false).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(
        error.message.contains("not offered by Graph"),
        "{}",
        error.message
    );
    assert_eq!(fake.state().requests.len(), 1, "nothing was sent");
}

// ---- changes ----------------------------------------------------------

#[test]
fn a_message_is_mapped_to_the_engines_terms() {
    let fake = FakeGraph::start();
    let id = add(&fake, INBOX, "Quarterly plan", T0);
    fake.state().update(&id, |m| {
        m.read = true;
        m.flagged = true;
        m.categories = vec!["Blue".into(), "Work".into()];
        m.verb = Some(103);
        m.size = 4321;
        m.message_id = "<id1@example.com>".into();
        m.in_reply_to = Some("<parent@example.com>".into());
        m.references = Some("<root@example.com> <parent@example.com>".into());
        m.attachments.push(("att1".into(), vec![1, 2, 3]));
        m.cc = vec!["cc@example.com".into()];
        m.sent = T0 - 30;
    });

    let mut session = open(&fake);
    let mark = mark(&fake);
    let delta = session.changes(INBOX, None, 50).unwrap();
    assert!(!delta.reset && !delta.more && delta.removed.is_empty());
    assert_eq!(delta.upserted.len(), 1);
    let item = &delta.upserted[0];

    assert_eq!(item.id, id);
    assert_eq!(item.folders, [INBOX]);
    assert_eq!(item.thread.as_deref(), Some(format!("conv-{id}").as_str()));
    assert_eq!(item.message_id.as_deref(), Some("id1@example.com"));
    assert_eq!(item.in_reply_to, ["parent@example.com"]);
    assert_eq!(item.references, ["root@example.com", "parent@example.com"]);
    assert_eq!(item.subject, "Quarterly plan");
    assert_eq!(
        item.from,
        Some(Correspondent {
            name: Some("Ada".into()),
            address: "ada@example.com".into()
        })
    );
    assert_eq!(
        item.to,
        [Correspondent {
            name: None,
            address: "me@example.com".into()
        }]
    );
    assert_eq!(item.cc.len(), 1);
    assert_eq!(item.date, T0 - 30, "the sent time, not the received time");
    assert_eq!(item.size, 4321);
    assert_eq!(
        item.flags,
        MessageFlags {
            seen: true,
            flagged: true,
            answered: true,
            draft: false,
            forwarded: false
        }
    );
    assert_eq!(item.keywords, ["Blue", "Work"]);
    assert_eq!(item.has_attachments, Some(true));
    assert_eq!(item.preview.as_deref(), Some("preview of Quarterly plan"));

    // A folder smaller than the limit is read whole: a probe for the cutoff,
    // then the delta without a filter.
    let calls = calls_since(&fake, mark);
    assert_eq!(
        calls,
        [
            "GET /v1.0/me/mailFolders/inbox-id/messages",
            "GET /v1.0/me/mailFolders/inbox-id/messages/delta"
        ]
    );
    assert!(!fake.state().requests[mark + 1].target.contains("&$filter="));
    assert_clean(&fake);
}

#[test]
fn a_forwarded_message_is_marked_forwarded_and_not_answered() {
    let fake = FakeGraph::start();
    let id = add(&fake, INBOX, "fwd", T0);
    fake.state().update(&id, |m| m.verb = Some(104));
    let mut session = open(&fake);
    let item = session.changes(INBOX, None, 10).unwrap().upserted.remove(0);
    assert!(item.flags.forwarded && !item.flags.answered);
}

#[test]
fn the_first_sync_lists_the_newest_messages_and_limits_the_delta_to_them() {
    let fake = FakeGraph::start();
    let all: Vec<String> = (0..5)
        .map(|n| add(&fake, INBOX, &format!("s{n}"), T0 + n * 60))
        .collect();
    add(&fake, SENT, "elsewhere", T0 + 999);

    let mut session = open(&fake);
    let mark = mark(&fake);
    let delta = session.changes(INBOX, None, 3).unwrap();
    // Newest first, and only the newest three.
    assert_eq!(
        ids(&delta.upserted),
        [all[4].as_str(), all[3].as_str(), all[2].as_str()]
    );
    assert!(!delta.more && !delta.reset);

    let state = fake.state();
    let delta_request = &state.requests[mark + 1].target;
    assert!(
        delta_request.contains("/messages/delta?"),
        "{delta_request}"
    );
    assert!(
        delta_request.contains("$filter=receivedDateTime%20ge%20"),
        "{delta_request}"
    );
    assert_eq!(state.requests.len() - mark, 2);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn later_rounds_report_changes_removals_and_arrivals_once() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 60);
    let c = add(&fake, INBOX, "c", T0 + 120);
    let mut session = open(&fake);

    let first = session.changes(INBOX, None, 10).unwrap();
    assert_eq!(first.upserted.len(), 3);

    // Nothing happened.
    let quiet = session.changes(INBOX, Some(&first.state), 10).unwrap();
    assert!(quiet.upserted.is_empty() && quiet.removed.is_empty());
    assert!(!quiet.more && !quiet.reset);

    {
        let mut state = fake.state();
        state.update(&a, |m| m.read = true);
        state.remove(&b);
        state.message(INBOX, "d", T0 + 180);
        state.message(SENT, "not ours", T0 + 181);
    }
    let round = session.changes(INBOX, Some(&quiet.state), 10).unwrap();
    assert_eq!(round.removed, std::slice::from_ref(&b));
    assert_eq!(round.upserted.len(), 2, "{:?}", ids(&round.upserted));
    assert_eq!(round.upserted[0].id, a);
    assert!(round.upserted[0].flags.seen);
    assert_eq!(round.upserted[1].subject, "d");

    // The state of a finished round starts the next one: nothing repeats.
    let after = session.changes(INBOX, Some(&round.state), 10).unwrap();
    assert!(
        after.upserted.is_empty() && after.removed.is_empty(),
        "{after:?}"
    );
    let _ = c;
    assert_clean(&fake);
}

#[test]
fn a_delta_page_keeps_only_the_last_entry_for_each_id() {
    let fake = FakeGraph::start();
    let removed = add(&fake, INBOX, "gone", T0);
    let restored = add(&fake, INBOX, "restored", T0 + 60);
    let changed = add(&fake, INBOX, "new", T0 + 120);
    let mut session = open(&fake);
    let first = session.changes(INBOX, None, 10).unwrap();

    fake.state().delta_value = Some(vec![
        json!({"id": removed, "subject": "gone"}),
        json!({"id": restored, "@removed": {"reason": "deleted"}}),
        json!({"id": changed, "subject": "old"}),
        json!({"id": removed, "@removed": {"reason": "deleted"}}),
        json!({"id": restored, "subject": "restored"}),
        json!({"id": changed, "subject": "new"}),
        json!({"id": removed, "@removed": {"reason": "deleted"}}),
    ]);
    let round = session.changes(INBOX, Some(&first.state), 10).unwrap();
    assert_eq!(round.removed, [removed]);
    assert_eq!(ids(&round.upserted), [restored.as_str(), changed.as_str()]);
    assert_eq!(round.upserted[0].subject, "restored");
    assert_eq!(round.upserted[1].subject, "new");
    assert!(!round.more);
    assert_clean(&fake);
}

#[test]
fn a_round_of_many_changes_arrives_in_pages() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 2;
    let all: Vec<String> = (0..5)
        .map(|n| add(&fake, INBOX, &format!("p{n}"), T0 + n * 60))
        .collect();
    let mut session = open(&fake);

    let mut state: Option<String> = None;
    let mut got = Vec::new();
    let mut rounds = 0;
    loop {
        let delta = session.changes(INBOX, state.as_deref(), 5).unwrap();
        got.extend(delta.upserted.iter().map(|item| item.id.clone()));
        state = Some(delta.state);
        rounds += 1;
        assert!(!delta.reset);
        if !delta.more {
            break;
        }
        assert!(rounds < 10, "the pages never end");
    }
    assert_eq!(rounds, 3);
    let mut expected = all;
    expected.reverse();
    assert_eq!(got, expected);

    // The finished round's state is a delta link: one request, no more.
    fake.state().update(&expected[0], |m| m.read = true);
    let mark = mark(&fake);
    let next = session.changes(INBOX, state.as_deref(), 5).unwrap();
    assert_eq!(ids(&next.upserted), [expected[0].as_str()]);
    assert_eq!(mark_diff(&fake, mark), 1);
    assert_clean(&fake);
}

fn mark_diff(fake: &FakeGraph, mark: usize) -> usize {
    fake.state().requests.len() - mark
}

#[test]
fn an_expired_delta_resets_to_the_newest_messages() {
    let fake = FakeGraph::start();
    let all: Vec<String> = (0..4)
        .map(|n| add(&fake, INBOX, &format!("e{n}"), T0 + n * 60))
        .collect();
    let mut session = open(&fake);

    let first = session.changes(INBOX, None, 2).unwrap();
    assert!(!first.reset, "a first sync is not a reset");
    fake.state().expire_deltas();

    let again = session.changes(INBOX, Some(&first.state), 2).unwrap();
    assert!(again.reset);
    assert_eq!(ids(&again.upserted), [all[3].as_str(), all[2].as_str()]);

    // The state it came with works.
    let next = session.changes(INBOX, Some(&again.state), 2).unwrap();
    assert!(!next.reset && next.upserted.is_empty() && next.removed.is_empty());
    assert_clean(&fake);
}

#[test]
fn an_expired_next_link_restarts_a_partial_delta() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 1;
    let old = add(&fake, INBOX, "old", T0);
    let middle = add(&fake, INBOX, "middle", T0 + 60);
    let newest = add(&fake, INBOX, "newest", T0 + 120);
    let mut session = open(&fake);
    let first = session.changes(INBOX, None, 2).unwrap();
    assert!(first.more && !first.reset);
    assert_eq!(ids(&first.upserted), [newest.as_str()]);

    fake.state().expire_deltas();
    fake.state().remove(&newest);
    let restart = session.changes(INBOX, Some(&first.state), 2).unwrap();
    assert!(restart.more && restart.reset);
    assert_eq!(ids(&restart.upserted), [middle.as_str()]);
    let last = session.changes(INBOX, Some(&restart.state), 2).unwrap();
    assert!(!last.more && !last.reset);
    assert_eq!(ids(&last.upserted), [old.as_str()]);
    assert_eq!(session.checkpoint_has_older(Some(&last.state)), Some(false));
    assert_clean(&fake);
}

#[test]
fn a_state_that_is_not_a_graph_path_is_refused_before_any_request() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    for state in [
        "https://evil.example/steal",
        "//evil.example/steal",
        "",
        "delta",
    ] {
        let error = session.changes(INBOX, Some(state), 10).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{state:?}");
    }
    assert_eq!(fake.state().requests.len(), 1);
    assert_eq!(
        session.checkpoint_has_older(Some(
            "/v1.0/me/mailFolders/x/messages/delta?$deltatoken=old"
        )),
        None
    );
}

#[test]
fn older_messages_come_newest_first_and_skip_the_one_given() {
    let fake = FakeGraph::start();
    let all: Vec<String> = (0..6)
        .map(|n| add(&fake, INBOX, &format!("o{n}"), T0 + n * 60))
        .collect();
    add(&fake, SENT, "other folder", T0 - 100);
    let mut session = open(&fake);

    let older = session.older(INBOX, &all[3], 10).unwrap();
    assert_eq!(
        ids(&older.items),
        [all[2].as_str(), all[1].as_str(), all[0].as_str()]
    );

    let two = session.older(INBOX, &all[3], 2).unwrap();
    assert_eq!(ids(&two.items), [all[2].as_str(), all[1].as_str()]);

    assert!(session.older(INBOX, &all[0], 10).unwrap().items.is_empty());
    assert!(session.older(INBOX, &all[3], 0).unwrap().items.is_empty());

    // A message that is gone cannot anchor a page.
    let error = session.older(INBOX, "nope", 10).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert_clean(&fake);
}

#[test]
fn older_messages_follow_the_pages() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 1;
    let all: Vec<String> = (0..5)
        .map(|n| add(&fake, INBOX, &format!("o{n}"), T0 + n * 60))
        .collect();
    let mut session = open(&fake);
    let older = session.older(INBOX, &all[4], 3).unwrap();
    assert_eq!(
        ids(&older.items),
        [all[3].as_str(), all[2].as_str(), all[1].as_str()]
    );
    assert_clean(&fake);
}

#[test]
fn history_checkpoint_keeps_equal_receive_times_across_rounds_and_reopen() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 2;
    let oldest = add(&fake, INBOX, "oldest", T0);
    let ties: Vec<String> = (0..5)
        .map(|n| add(&fake, INBOX, &format!("tie {n}"), T0 + 60))
        .collect();
    let newest = add(&fake, INBOX, "newest", T0 + 120);
    // Sent time differs from received time: choosing a local oldest ID
    // would also make this boundary wrong.
    fake.state().update(&newest, |m| m.sent = T0 - 1000);

    let mut session = open(&fake);
    let first = session.changes(INBOX, None, 1).unwrap();
    assert_eq!(ids(&first.upserted), [newest.as_str()]);
    assert_eq!(session.checkpoint_has_older(Some(&first.state)), Some(true));

    let first_older = session.older(INBOX, &first.state, 2).unwrap();
    assert_eq!(first_older.items.len(), 2);
    let mut got: Vec<String> = first_older.items.into_iter().map(|item| item.id).collect();
    let checkpoint = first_older.state.unwrap();
    drop(session);

    let mut session = open(&fake);
    {
        let mut state = fake.state();
        state.update(&newest, |m| m.read = true);
        // The old boundary message can disappear while history is paused.
        state.remove(&got[0]);
    }
    let changed = session.changes(INBOX, Some(&checkpoint), 1).unwrap();
    assert_eq!(ids(&changed.upserted), [newest.as_str()]);
    assert_eq!(changed.removed, [got[0].clone()]);
    assert!(changed.upserted[0].flags.seen);
    assert_eq!(
        session.checkpoint_has_older(Some(&changed.state)),
        Some(true)
    );

    let second = session.older(INBOX, &changed.state, 2).unwrap();
    assert_eq!(second.items.len(), 2);
    got.extend(second.items.into_iter().map(|item| item.id));
    let third = session.older(INBOX, &second.state.unwrap(), 2).unwrap();
    got.extend(third.items.into_iter().map(|item| item.id));
    let mut expected = ties;
    expected.push(oldest);
    got.sort();
    expected.sort();
    assert_eq!(got, expected);
    assert_eq!(
        session.checkpoint_has_older(third.state.as_deref()),
        Some(false)
    );
    assert_clean(&fake);
}

#[test]
fn the_initial_delta_keeps_all_messages_tied_at_the_cutoff() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 2;
    add(&fake, INBOX, "old", T0);
    let ties: Vec<String> = (0..4)
        .map(|n| add(&fake, INBOX, &format!("tie {n}"), T0 + 60))
        .collect();
    let latest = add(&fake, INBOX, "latest", T0 + 120);
    let mut session = open(&fake);

    let mut page = session.changes(INBOX, None, 2).unwrap();
    let mut got = Vec::new();
    loop {
        got.extend(page.upserted.iter().map(|item| item.id.clone()));
        if !page.more {
            break;
        }
        page = session.changes(INBOX, Some(&page.state), 2).unwrap();
    }
    assert_eq!(got, [vec![latest], ties].concat());
    let older = session.older(INBOX, &page.state, 2).unwrap();
    assert_eq!(older.items.len(), 1);
    assert_eq!(older.items[0].subject, "old");
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(false)
    );
    assert_clean(&fake);
}

#[test]
fn a_cutoff_tie_above_the_filtered_delta_cap_uses_an_unfiltered_delta() {
    let fake = FakeGraph::start();
    {
        let mut state = fake.state();
        state.message(INBOX, "old", T0);
        for _ in 0..5_001 {
            state.message(INBOX, "same receive time", T0 + 60);
        }
    }

    let mut session = open(&fake);
    let mark = mark(&fake);
    let first = session.changes(INBOX, None, 5_000).unwrap();
    assert!(first.more);
    assert_eq!(first.upserted.len(), 100);
    assert_eq!(
        session.checkpoint_has_older(Some(&first.state)),
        Some(false)
    );
    let state = fake.state();
    let request = state.requests[mark..].last().unwrap();
    assert!(request.target.contains("/messages/delta?"));
    // The nested $filter inside $expand selects extended properties, not mail.
    let (_, query) = request.target.split_once('?').unwrap();
    assert!(!query.split('&').any(|pair| pair.starts_with("$filter=")));
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_conversation_lists_its_messages_of_every_folder_across_pages() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 1;
    let first = add(&fake, INBOX, "Question", T0);
    let reply = add(&fake, SENT, "Re: Question", T0 + 60);
    let other = add(&fake, INBOX, "Unrelated", T0 + 120);
    let conversation = "conv/with 'quote'".to_owned();
    {
        let mut state = fake.state();
        for id in [&first, &reply] {
            state.update(id, |m| m.conversation.clone_from(&conversation));
        }
    }
    let mut session = open(&fake);

    let items = session.thread(&conversation).unwrap();
    assert_eq!(ids(&items), [reply.as_str(), first.as_str()]);
    assert_eq!(items[0].folders, [SENT]);
    assert_eq!(items[1].folders, [INBOX]);
    assert!(
        items
            .iter()
            .all(|item| item.thread.as_deref() == Some(conversation.as_str()))
    );
    assert!(!ids(&items).contains(&other.as_str()));
    assert!(session.thread("nowhere").unwrap().is_empty());
    assert_clean(&fake);
}

// ---- downloads --------------------------------------------------------

#[test]
fn raw_messages_and_attachments_download_and_missing_ones_are_none() {
    let fake = FakeGraph::start();
    let id = add(&fake, INBOX, "with file", T0);
    let expected = {
        let mut state = fake.state();
        state.update(&id, |m| {
            m.attachments
                .push(("att-1".into(), b"\x00\x01binary".to_vec()))
        });
        state.message_ref(&id).raw.clone()
    };
    let mut session = open(&fake);

    assert_eq!(session.fetch_raw(&id).unwrap(), Some(expected));
    assert_eq!(session.fetch_raw("gone").unwrap(), None);

    assert_eq!(
        session.fetch_part(&id, "att-1").unwrap(),
        Some(b"\x00\x01binary".to_vec())
    );
    assert_eq!(session.fetch_part(&id, "att-9").unwrap(), None);
    assert_eq!(session.fetch_part(&id, "malformed").unwrap(), None);
    assert_eq!(session.fetch_part("gone", "att-1").unwrap(), None);
    assert_clean(&fake);
}

// ---- writes -----------------------------------------------------------

#[test]
fn flags_are_set_in_batches_of_at_most_twenty() {
    let fake = FakeGraph::start();
    let all: Vec<String> = (0..25)
        .map(|n| add(&fake, INBOX, &format!("f{n}"), T0 + n))
        .collect();
    let mut session = open(&fake);

    let changes: Vec<(String, MessageFlags, Vec<String>)> = all
        .iter()
        .map(|id| (id.clone(), flags(true, true), vec!["Red".to_owned()]))
        .collect();
    let mark = mark(&fake);
    let sub = sub_mark(&fake);
    session.set_flags(&changes).unwrap();

    assert_eq!(
        calls_since(&fake, mark),
        ["POST /v1.0/$batch", "POST /v1.0/$batch"]
    );
    assert_eq!(sub_calls_since(&fake, sub).len(), 25);
    {
        let state = fake.state();
        assert!(
            state
                .messages
                .iter()
                .all(|m| m.read && m.flagged && m.categories == ["Red"])
        );
    }

    // And back: flags and categories are cleared, not merged.
    let undo: Vec<(String, MessageFlags, Vec<String>)> = all
        .iter()
        .map(|id| (id.clone(), flags(false, false), Vec::new()))
        .collect();
    session.set_flags(&undo).unwrap();
    assert!(
        fake.state()
            .messages
            .iter()
            .all(|m| !m.read && !m.flagged && m.categories.is_empty())
    );
    assert_clean(&fake);
}

#[test]
fn answered_and_forwarded_are_written_as_the_last_verb() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let c = add(&fake, INBOX, "c", T0 + 2);
    let mut session = open(&fake);

    let answered = MessageFlags {
        answered: true,
        ..flags(true, false)
    };
    let forwarded = MessageFlags {
        forwarded: true,
        ..flags(true, false)
    };
    let both = MessageFlags {
        answered: true,
        forwarded: true,
        ..flags(true, false)
    };
    let sub = sub_mark(&fake);
    session
        .set_flags(&[
            (a.clone(), answered, vec![]),
            (b.clone(), forwarded, vec![]),
            (c.clone(), both, vec![]),
        ])
        .unwrap();

    {
        let state = fake.state();
        assert_eq!(state.message_ref(&a).verb, Some(102));
        assert_eq!(state.message_ref(&b).verb, Some(104));
        // A message that is both has no single verb to record.
        assert_eq!(state.message_ref(&c).verb, None);
    }
    // Flags first, verb in a request of its own: 2 + 2 + 1.
    assert_eq!(sub_calls_since(&fake, sub).len(), 5);
    assert_clean(&fake);
}

#[test]
fn flags_of_a_message_that_is_gone_are_not_an_error() {
    let fake = FakeGraph::start();
    let here = add(&fake, INBOX, "here", T0);
    let mut session = open(&fake);
    session
        .set_flags(&[
            ("gone".into(), flags(true, false), vec![]),
            (here.clone(), flags(true, false), vec![]),
        ])
        .unwrap();
    assert!(fake.state().message_ref(&here).read);
}

#[test]
fn messages_are_moved_in_one_batch_and_report_their_new_ids() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let c = add(&fake, INBOX, "c", T0 + 2);
    let mut session = open(&fake);

    let mark = mark(&fake);
    let moved = session
        .move_items(&[a.clone(), b.clone()], INBOX, TRASH)
        .unwrap();
    // Graph keeps the ids that the stable-id preference asks for.
    assert_eq!(moved, [(a.clone(), a.clone()), (b.clone(), b.clone())]);
    assert_eq!(calls_since(&fake, mark), ["POST /v1.0/$batch"]);
    {
        let state = fake.state();
        assert_eq!(state.message_ref(&a).folder, TRASH);
        assert_eq!(state.message_ref(&c).folder, INBOX);
    }

    // A server that renumbers: the pairs carry the new ids.
    fake.state().renumber_on_move = true;
    let renumbered = session
        .move_items(std::slice::from_ref(&c), INBOX, SENT)
        .unwrap();
    assert_eq!(renumbered.len(), 1);
    assert_eq!(renumbered[0].0, c);
    assert_ne!(renumbered[0].1, c);
    assert_eq!(fake.state().message_ref(&renumbered[0].1).folder, SENT);

    // The old folder reports the move as a removal, the new one as an arrival.
    let first = session.changes(INBOX, None, 10).unwrap();
    assert!(first.upserted.is_empty());
    let sent = session.changes(SENT, None, 10).unwrap();
    assert_eq!(ids(&sent.upserted), [renumbered[0].1.as_str()]);
    assert_clean(&fake);
}

#[test]
fn a_move_into_a_folder_shows_in_that_folders_next_delta() {
    let fake = FakeGraph::start();
    let a = add(&fake, SENT, "a", T0);
    let mut session = open(&fake);
    let before = session.changes(INBOX, None, 10).unwrap();
    let sent_before = session.changes(SENT, None, 10).unwrap();

    session
        .move_items(std::slice::from_ref(&a), SENT, INBOX)
        .unwrap();
    let arrived = session.changes(INBOX, Some(&before.state), 10).unwrap();
    assert_eq!(ids(&arrived.upserted), [a.as_str()]);
    let left = session.changes(SENT, Some(&sent_before.state), 10).unwrap();
    assert_eq!(left.removed, [a]);
}

#[test]
fn moving_to_a_folder_that_does_not_exist_is_a_protocol_error() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let mut session = open(&fake);
    let error = session.move_items(&[a], INBOX, "nowhere").unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
}

#[test]
fn copies_get_new_ids_and_the_originals_stay() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let mut session = open(&fake);

    let mark = mark(&fake);
    let copies = session.copy_items(&[a.clone(), b.clone()], TRASH).unwrap();
    assert_eq!(calls_since(&fake, mark), ["POST /v1.0/$batch"]);
    assert_eq!(copies.len(), 2);
    assert_eq!((&copies[0].0, &copies[1].0), (&a, &b));
    let state = fake.state();
    for (original, copy) in &copies {
        assert_ne!(original, copy);
        assert_eq!(state.message_ref(copy).folder, TRASH);
        assert_eq!(state.message_ref(original).folder, INBOX);
    }
    drop(state);
    assert_clean(&fake);
}

#[test]
fn an_omitted_copy_answer_can_hide_a_committed_copy() {
    let fake = FakeGraph::start();
    let original = add(&fake, INBOX, "copy me", T0);
    let mut session = open(&fake);
    fake.state().omit_copy_answer = true;

    let error = session.copy_items(&[original], TRASH).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    let folder = session.changes(TRASH, None, 10).unwrap();
    assert_eq!(folder.upserted.first().unwrap().subject, "copy me");
    assert_eq!(folder.upserted.len(), 1);
    assert_clean(&fake);
}

#[test]
fn destroying_removes_for_good_and_tolerates_what_is_gone() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let keep = add(&fake, INBOX, "keep", T0 + 2);
    let mut session = open(&fake);

    let mark = mark(&fake);
    let sub = sub_mark(&fake);
    session
        .destroy(&[a.clone(), "gone".into(), b.clone()])
        .unwrap();
    assert_eq!(calls_since(&fake, mark), ["POST /v1.0/$batch"]);
    assert_eq!(
        sub_calls_since(&fake, sub),
        [
            format!("POST /me/messages/{a}/permanentDelete"),
            "POST /me/messages/gone/permanentDelete".to_owned(),
            format!("POST /me/messages/{b}/permanentDelete"),
        ]
    );
    let state = fake.state();
    assert_eq!(state.messages.len(), 1);
    assert_eq!(state.messages[0].id, keep);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn an_appended_message_is_uploaded_as_mime_and_gets_its_flags() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: Saved\r\n\r\nhello\r\n";

    let mark = mark(&fake);
    let sub = sub_mark(&fake);
    let wanted = MessageFlags {
        answered: true,
        ..flags(false, true)
    };
    let id = session.append(INBOX, raw, wanted, None).unwrap();

    assert_eq!(
        calls_since(&fake, mark),
        [
            "POST /v1.0/me/mailFolders/inbox-id/messages",
            "POST /v1.0/$batch"
        ]
    );
    assert_eq!(sub_calls_since(&fake, sub).len(), 2, "flags, then the verb");
    let state = fake.state();
    let stored = state.message_ref(&id);
    assert_eq!(stored.folder, INBOX);
    assert_eq!(stored.raw, raw);
    // Graph files an upload as a read draft; the flags asked for replace that.
    assert!(!stored.read && stored.flagged);
    assert_eq!(stored.verb, Some(102));
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_submitted_message_goes_through_sendmail_with_its_blind_copies() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = b"From: me@example.com\r\nTo: to@example.com\r\nSubject: Hi\r\n\r\nhello\r\n";
    let envelope = Envelope::new(
        "me@example.com",
        vec!["to@example.com".into(), "bcc@example.com".into()],
    );

    let mark = mark(&fake);
    session.submit(raw, &envelope, Some(SENT)).unwrap();

    // One request: Graph keeps the sent copy, the client stores none.
    assert_eq!(calls_since(&fake, mark), ["POST /v1.0/me/sendMail"]);
    let state = fake.state();
    assert_eq!(state.sent_mail.len(), 1);
    let sent = &state.sent_mail[0];
    assert!(
        sent.starts_with(b"Bcc: bcc@example.com\r\n"),
        "{}",
        String::from_utf8_lossy(sent)
    );
    assert!(sent.ends_with(raw));
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_held_message_is_a_draft_with_a_deferred_send_time_and_is_then_sent() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    assert!(session.features().deferred_send);
    let raw = b"From: me@example.com\r\nTo: to@example.com\r\nSubject: Later\r\n\r\nhello\r\n";
    // 2030-01-01T00:30:00Z
    let envelope = Envelope::new("me@example.com", vec!["to@example.com".into()])
        .with_hold_until(1_893_457_800);

    let mark = mark(&fake);
    session.submit(raw, &envelope, None).unwrap();

    let calls = calls_since(&fake, mark);
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0], "POST /v1.0/me/messages");
    assert!(
        calls[1].starts_with("PATCH /v1.0/me/messages/"),
        "{calls:?}"
    );
    assert!(calls[2].ends_with("/send"), "{calls:?}");
    let state = fake.state();
    assert_eq!(state.count("/sendMail"), 0);
    let held = state
        .messages
        .iter()
        .find(|message| message.deferred.is_some())
        .unwrap();
    assert_eq!(held.deferred.as_deref(), Some("2030-01-01T00:30:00Z"));
    assert_eq!(state.sent_mail.len(), 1);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn unread_messages_are_listed_by_id_and_marked_read_in_batches_of_twenty() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let mut unread: Vec<String> = (0..25_i64)
        .map(|n| add(&fake, INBOX, &format!("unread {n}"), T0 + n))
        .collect();
    let read = add(&fake, INBOX, "read", T0);
    let late = add(&fake, INBOX, "late", T0 + 1000);
    let other = add(&fake, TRASH, "elsewhere", T0);
    {
        let mut state = fake.state();
        for message in &mut state.messages {
            message.read = message.id == read;
        }
    }

    let mut listed = session.unread_ids(INBOX, T0 + 500).unwrap();
    listed.sort();
    unread.sort();

    let sub_mark = sub_mark(&fake);
    assert_eq!(listed, unread);
    let mark = mark(&fake);
    session.mark_read(&listed).unwrap();
    assert_eq!(
        calls_since(&fake, mark),
        ["POST /v1.0/$batch", "POST /v1.0/$batch"]
    );
    assert_eq!(sub_calls_since(&fake, sub_mark).len(), 25);
    let state = fake.state();
    assert!(unread.iter().all(|id| state.message_ref(id).read));
    assert!(!state.message_ref(&late).read);
    assert!(!state.message_ref(&other).read);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_submission_names_no_recipient_it_could_smuggle() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let envelope = Envelope::new(
        "me@example.com",
        vec!["a@example.com\r\nBcc: x@example.com".into()],
    );
    let error = session
        .submit(b"Subject: x\r\n\r\n", &envelope, None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(fake.state().sent_mail.is_empty());
}

#[test]
fn a_delivery_status_request_is_refused_because_sendmail_cannot_carry_it() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let envelope =
        Envelope::new("me@example.com", vec!["to@example.com".into()]).with_dsn(DsnRequest {
            notify: DsnNotify::Never,
            ret: None,
            envelope_id: None,
        });
    let error = session
        .submit(b"Subject: x\r\n\r\n", &envelope, None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.state().sent_mail.is_empty());
}

// ---- search -----------------------------------------------------------

/// Three messages: two in the inbox (one flagged, one with a category), one
/// sent.
fn searchable(fake: &FakeGraph) -> (String, String, String) {
    let a = add(fake, INBOX, "Quarterly plan", T0);
    let b = add(fake, INBOX, "Lunch", T0 + 60);
    let c = add(fake, SENT, "Plan B", T0 + 120);
    let mut state = fake.state();
    state.update(&b, |m| {
        m.raw = b"Subject: Lunch\r\n\r\nplan for lunch\r\n".to_vec();
        m.flagged = true;
        m.read = true;
    });
    state.update(&a, |m| m.categories = vec!["Blue".into()]);
    (a, b, c)
}

#[test]
fn a_text_search_goes_through_search_and_stays_in_its_folder() {
    let fake = FakeGraph::start();
    let (a, b, c) = searchable(&fake);
    let mut session = open(&fake);
    let criteria = SearchCriteria {
        text: Some("plan".into()),
        ..SearchCriteria::default()
    };

    let mark = mark(&fake);
    let in_inbox = session.search(Some(INBOX), &criteria, 10).unwrap();
    // The subject of one, the body of the other; newest first.
    assert_eq!(ids(&in_inbox), [b.as_str(), a.as_str()]);
    assert_eq!(in_inbox[0].folders, [INBOX]);
    {
        let state = fake.state();
        let request = &state.requests[mark].target;
        assert!(
            request.contains("/me/mailFolders/inbox-id/messages?$search="),
            "{request}"
        );
        assert!(
            !request.contains("&$filter=") && !request.contains("&$orderby="),
            "{request}"
        );
    }

    let everywhere = session.search(None, &criteria, 10).unwrap();
    assert_eq!(ids(&everywhere), [c.as_str(), b.as_str(), a.as_str()]);
    assert!(
        fake.state()
            .requests
            .last()
            .unwrap()
            .target
            .starts_with("/v1.0/me/messages?$search=")
    );

    let one = session.search(None, &criteria, 1).unwrap();
    assert_eq!(ids(&one), [c.as_str()]);
    assert_clean(&fake);
}

#[test]
fn several_words_must_all_occur() {
    let fake = FakeGraph::start();
    let (a, ..) = searchable(&fake);
    let mut session = open(&fake);
    let criteria = SearchCriteria {
        subject: Some("quarterly plan".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(None, &criteria, 10).unwrap()),
        [a.as_str()]
    );
    let none = SearchCriteria {
        subject: Some("quarterly lunch".into()),
        ..SearchCriteria::default()
    };
    assert!(session.search(None, &none, 10).unwrap().is_empty());
    assert_clean(&fake);
}

#[test]
fn what_search_cannot_say_is_checked_on_the_results() {
    let fake = FakeGraph::start();
    let (a, b, _) = searchable(&fake);
    let mut session = open(&fake);

    // `from` goes to KQL; unread, flagged and category have no KQL term.
    let unread = SearchCriteria {
        from: Some("ada".into()),
        unread: Some(true),
        ..SearchCriteria::default()
    };
    let found = session.search(Some(INBOX), &unread, 10).unwrap();
    assert_eq!(ids(&found), [a.as_str()], "the read message is left out");

    let flagged = SearchCriteria {
        from: Some("ada".into()),
        flagged: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(Some(INBOX), &flagged, 10).unwrap()),
        [b.as_str()]
    );

    let category = SearchCriteria {
        subject: Some("plan".into()),
        keyword: Some("blue".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(None, &category, 10).unwrap()),
        [a.as_str()]
    );

    // The exact time, where KQL knows only days: `a` was sent at T0 - 5.
    let since = SearchCriteria {
        text: Some("plan".into()),
        since: Some(T0 + 55),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(Some(INBOX), &since, 10).unwrap()),
        [b.as_str()]
    );
    let before = SearchCriteria {
        text: Some("plan".into()),
        before: Some(T0 + 55),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(Some(INBOX), &before, 10).unwrap()),
        [a.as_str()]
    );
    assert_clean(&fake);
}

#[test]
fn a_search_without_text_is_an_exact_filter() {
    let fake = FakeGraph::start();
    let (a, b, c) = searchable(&fake);
    let mut session = open(&fake);

    let mark = mark(&fake);
    let flagged = SearchCriteria {
        flagged: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(Some(INBOX), &flagged, 10).unwrap()),
        [b.as_str()]
    );
    {
        let state = fake.state();
        let request = &state.requests[mark].target;
        assert!(
            request.contains("?$filter=") && request.contains("&$orderby="),
            "{request}"
        );
        assert!(!request.contains("$search"), "{request}");
    }

    let recent = SearchCriteria {
        since: Some(T0 + 30),
        before: Some(T0 + 100),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(None, &recent, 10).unwrap()),
        [b.as_str()]
    );

    let unread = SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(None, &unread, 10).unwrap()),
        [c.as_str(), a.as_str()]
    );

    let category = SearchCriteria {
        keyword: Some("Blue".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        ids(&session.search(None, &category, 10).unwrap()),
        [a.as_str()]
    );

    let all = SearchCriteria::default();
    assert_eq!(session.search(None, &all, 10).unwrap().len(), 3);
    assert_eq!(session.search(None, &all, 2).unwrap().len(), 2);
    assert_clean(&fake);
}

#[test]
fn an_attachment_search_checks_the_attachment_flag() {
    let fake = FakeGraph::start();
    let (a, ..) = searchable(&fake);
    fake.state()
        .update(&a, |m| m.attachments.push(("f".into(), vec![0])));
    let mut session = open(&fake);
    let with = SearchCriteria {
        subject: Some("plan".into()),
        has_attachments: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(ids(&session.search(None, &with, 10).unwrap()), [a.as_str()]);
    let without = SearchCriteria {
        has_attachments: Some(false),
        ..SearchCriteria::default()
    };
    assert_eq!(session.search(None, &without, 10).unwrap().len(), 2);
}

// ---- what Graph does not offer ---------------------------------------

#[test]
fn quota_and_push_are_refused_as_unsupported() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let quota = session.quota().unwrap_err();
    assert_eq!(quota.kind, RemoteErrorKind::Unsupported);
    let wait = session.wait(std::time::Duration::from_secs(1)).unwrap_err();
    assert_eq!(wait.kind, RemoteErrorKind::Unsupported);
    assert_eq!(fake.state().requests.len(), 1, "nothing was sent");
}

// ---- failures ---------------------------------------------------------

#[test]
fn throttling_is_rate_limited_and_names_the_wait() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    fake.state().throttle = Some((1, 7));
    let error = session.folders().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert!(error.message.contains("429"), "{}", error.message);
    assert!(
        error.message.contains("retry after 7 s"),
        "{}",
        error.message
    );
    assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(7)));
}

#[test]
fn throttling_inside_a_batch_fails_the_call_with_the_wait() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let mut session = open(&fake);
    fake.state().throttle_batched = Some(3);
    let error = session
        .set_flags(&[(a, flags(true, false), vec![])])
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert!(
        error.message.contains("retry after 3 s"),
        "{}",
        error.message
    );
    assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(3)));
}

#[test]
fn throttling_while_connecting_is_rate_limited() {
    let fake = FakeGraph::start();
    fake.state().throttle = Some((1, 11));
    let error = open_error(&fake, Credential::Bearer(TOKEN));
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert!(
        error.message.contains("retry after 11 s"),
        "{}",
        error.message
    );
    assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(11)));
}

#[test]
fn an_interrupt_ends_a_blocked_call_and_every_later_one() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let interrupter = session
        .interrupter()
        .expect("Graph sessions can be interrupted");
    let gate = Gate::new();
    fake.state().hold = Some(Arc::clone(&gate));

    let worker = thread::spawn(move || {
        let first = session.folders();
        let second = session.folders();
        (first, second)
    });
    gate.wait_for_request();
    interrupter.interrupt();
    let (first, second) = worker.join().unwrap();
    gate.release();

    assert_eq!(first.unwrap_err().kind, RemoteErrorKind::Unreachable);
    assert_eq!(second.unwrap_err().kind, RemoteErrorKind::Unreachable);
}

#[test]
fn a_closed_session_fails_at_once() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    session.close();
    assert_eq!(
        session.folders().unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
}

// ---- folder delta -----------------------------------------------------

#[test]
fn later_folder_reads_ask_only_what_changed() {
    let fake = FakeGraph::start();
    {
        let mut state = fake.state();
        state.folder("work", "Work", ROOT);
        state.folder("old", "Old", ROOT);
        state.folder("old-kid", "Old kid", "old");
        state.folder("moving", "Moving", ROOT);
    }
    let mut session = open(&fake);
    assert_eq!(session.folders().unwrap().len(), 9);

    // Changes made through the session and elsewhere.
    let created = session.create_folder(Some("work"), "New", None).unwrap();
    session.rename_folder("work", None, "Projects").unwrap();
    session
        .rename_folder("moving", Some("work"), "Moving")
        .unwrap();
    session.delete_folder("old").unwrap();
    add(&fake, INBOX, "news", T0);

    let before = mark(&fake);
    let folders = session.folders().unwrap();
    assert_eq!(
        calls_since(&fake, before),
        ["GET /v1.0/users('u1')/mailFolders/delta"]
    );
    let by_id = |id: &str| folders.iter().find(|f| f.id == id);
    assert_eq!(folders.len(), 8, "{folders:?}");
    assert_eq!(by_id("work").unwrap().name, "Projects");
    assert_eq!(by_id("moving").unwrap().parent.as_deref(), Some("work"));
    assert_eq!(by_id(&created).unwrap().parent.as_deref(), Some("work"));
    assert!(by_id("old").is_none() && by_id("old-kid").is_none());
    let inbox = by_id(INBOX).unwrap();
    assert_eq!((inbox.total, inbox.unread), (1, 1));

    // Nothing changed: the same tree from the same one request.
    let again = mark(&fake);
    assert_eq!(session.folders().unwrap(), folders);
    assert_eq!(
        calls_since(&fake, again),
        ["GET /v1.0/users('u1')/mailFolders/delta"]
    );
    assert_clean(&fake);
}

#[test]
fn a_folder_delta_link_graph_forgot_starts_the_tree_over() {
    let fake = FakeGraph::start();
    fake.state().folder("gone", "Gone", ROOT);
    let mut session = open(&fake);
    assert_eq!(session.folders().unwrap().len(), 6);
    {
        let mut state = fake.state();
        state.expire_deltas();
        // Deleted elsewhere without a change the old link could report.
        state.folders.retain(|f| f.id != "gone");
    }

    let mark = mark(&fake);
    let folders = session.folders().unwrap();
    assert_eq!(
        calls_since(&fake, mark),
        [
            "GET /v1.0/users('u1')/mailFolders/delta",
            "GET /v1.0/me/mailFolders/delta"
        ]
    );
    assert_eq!(folders.len(), 5);
    assert_clean(&fake);
}

#[test]
fn a_throttled_folder_round_names_the_wait_and_the_next_one_recovers() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    session.folders().unwrap();
    fake.state().throttle = Some((1, 7));
    let error = session.folders().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert_eq!(error.retry_after, Some(Duration::from_secs(7)));
    assert_eq!(session.folders().unwrap().len(), 5);
    assert_clean(&fake);
}

// ---- shared mailboxes -------------------------------------------------

fn open_mailbox(fake: &FakeGraph, address: &str) -> Result<Box<dyn StoreSession>, RemoteError> {
    GraphConnector::at(&fake.api()).connect(
        "ignored",
        &Login {
            username: address,
            credential: Credential::Bearer(TOKEN),
        },
    )
}

#[test]
fn a_shared_mailbox_is_read_and_written_under_users() {
    let fake = FakeGraph::start();
    fake.state().shared.push("support@example.com".into());
    let id = add(&fake, INBOX, "Ticket", T0);
    let mut session = open_mailbox(&fake, "support@example.com").unwrap();

    let folders = session.folders().unwrap();
    assert_eq!(folders.len(), 5);
    assert!(folders.iter().all(|folder| folder.shared));
    session.changes(INBOX, None, 50).unwrap();
    session
        .set_flags(&[(id.clone(), flags(true, false), vec![])])
        .unwrap();
    assert!(session.fetch_raw(&id).unwrap().is_some());
    assert_eq!(
        session
            .search(None, &SearchCriteria::default(), 10)
            .unwrap()
            .len(),
        1
    );
    let envelope = Envelope::new("support@example.com", vec!["to@example.com".into()]);
    session
        .submit(
            b"From: support@example.com\r\nTo: to@example.com\r\nSubject: Re\r\n\r\nhi\r\n",
            &envelope,
            Some(SENT),
        )
        .unwrap();

    let state = fake.state();
    assert!(
        state.requests.iter().all(|r| !r.target.contains("/me/")),
        "{:?}",
        state.requests
    );
    assert_eq!(state.count("/v1.0/users/support%40example.com/sendMail"), 1);
    assert_eq!(state.sent_mail.len(), 1);
    assert!(!state.sub_requests.is_empty());
    for sub in &state.sub_requests {
        assert!(
            sub.target.starts_with("/users/support%40example.com/"),
            "{}",
            sub.target
        );
    }
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_mailbox_the_person_cannot_open_fails_when_connecting() {
    let fake = FakeGraph::start();
    fake.state().shared.push("support@example.com".into());
    let error = open_mailbox(&fake, "finance@example.com").err().unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("finance@example.com") && error.message.contains("cannot open"),
        "{}",
        error.message
    );
    assert_eq!(fake.state().requests.len(), 1, "no mail was read");
}

// ---- focused inbox ----------------------------------------------------

#[test]
fn the_focused_inbox_classification_is_read_and_follows_the_message() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let c = add(&fake, INBOX, "c", T0 + 2);
    {
        let mut state = fake.state();
        state.update(&a, |m| m.classification = Some("focused".into()));
        state.update(&b, |m| m.classification = Some("other".into()));
    }
    let mut session = open(&fake);
    let first = session.changes(INBOX, None, 50).unwrap();
    let focused = |delta: &fluxmail_engine::Delta, id: &str| {
        delta
            .upserted
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .focused
    };
    assert_eq!(focused(&first, &a), Some(true));
    assert_eq!(focused(&first, &b), Some(false));
    // A mailbox without the feature says nothing.
    assert_eq!(focused(&first, &c), None);

    fake.state()
        .update(&a, |m| m.classification = Some("other".into()));
    let second = session.changes(INBOX, Some(&first.state), 50).unwrap();
    assert_eq!(ids(&second.upserted), [a.as_str()]);
    assert_eq!(focused(&second, &a), Some(false));
    assert_clean(&fake);
}

// ---- large messages ---------------------------------------------------

/// What one `PUT` of an upload carries at most.
const CHUNK: usize = 3 * 1024 * 1024;

/// `len` bytes that no two places of a file share.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

/// A multipart/mixed message with a text body and `files` attached.
fn with_attachments(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut mime = String::from(
        "From: me@example.com\r\nTo: to@example.com\r\nSubject: Quarterly files\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
         --outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nThe files you asked for.\r\n",
    );
    for (name, bytes) in files {
        let encoded = STANDARD.encode(bytes);
        let lines: Vec<&str> = encoded
            .as_bytes()
            .chunks(76)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        mime.push_str(&format!(
            "--outer\r\nContent-Type: application/octet-stream; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            lines.join("\r\n")
        ));
    }
    mime.push_str("--outer--\r\n");
    mime.into_bytes()
}

fn two_recipients() -> Envelope {
    Envelope::new(
        "me@example.com",
        vec!["to@example.com".into(), "hidden@example.com".into()],
    )
}

/// The attachments uploaded to the one message in `SENT` or `DRAFTS`.
fn uploaded(fake: &FakeGraph) -> Vec<(String, Vec<u8>)> {
    fake.state().messages[0].attachments.clone()
}

#[test]
fn a_message_over_the_sendmail_limit_goes_as_a_draft_with_its_attachments_uploaded() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let small = pattern(1_000);
    let big = pattern(7_000_000);
    let raw = with_attachments(&[("small.txt", &small), ("big.bin", &big)]);

    let mark = mark(&fake);
    session.submit(&raw, &two_recipients(), Some(SENT)).unwrap();

    let id = fake.state().messages[0].id.clone();
    assert_eq!(
        calls_since(&fake, mark),
        [
            "POST /v1.0/me/messages".to_owned(),
            format!("POST /v1.0/me/messages/{id}/attachments"),
            format!("POST /v1.0/me/messages/{id}/attachments/createUploadSession"),
            "PUT /upload/1".to_owned(),
            "PUT /upload/1".to_owned(),
            "PUT /upload/1".to_owned(),
            format!("POST /v1.0/me/messages/{id}/send"),
        ]
    );
    let state = fake.state();
    assert_eq!(state.count("/sendMail"), 0);
    assert_eq!(state.messages.len(), 1);
    let sent = &state.messages[0];
    assert!(!sent.draft && sent.folder == SENT);
    assert_eq!(
        sent.attachments,
        [("small.txt".to_owned(), small), ("big.bin".to_owned(), big)]
    );
    // The draft was made from the message without its attachments, and kept
    // the blind copy `sendMail` would have been given too.
    assert!(sent.raw.len() < 2_000, "{} bytes", sent.raw.len());
    assert!(sent.raw.starts_with(b"Bcc: hidden@example.com\r\n"));
    assert!(String::from_utf8_lossy(&sent.raw).contains("The files you asked for."));
    assert_eq!(
        MessageParser::default()
            .parse(&sent.raw)
            .unwrap()
            .attachments()
            .len(),
        0
    );
    assert_eq!(state.sent_mail.len(), 1);
    assert_eq!(
        state.uploads[0].puts,
        [
            (0, CHUNK),
            (CHUNK, CHUNK),
            (2 * CHUNK, 7_000_000 - 2 * CHUNK)
        ]
    );
    drop(state);
    assert_clean(&fake);
}

#[test]
fn an_upload_resumes_at_the_byte_the_server_holds_after_a_failed_range() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let big = pattern(7_000_000);
    let raw = with_attachments(&[("big.bin", &big)]);
    // The first range arrives, the answer does not.
    fake.state().put_faults.push(PutFault {
        status: 503,
        kept: true,
        retry_after: None,
    });

    let mark = mark(&fake);
    session.submit(&raw, &two_recipients(), Some(SENT)).unwrap();

    let calls = calls_since(&fake, mark);
    assert_eq!(calls.iter().filter(|c| *c == "GET /upload/1").count(), 1);
    assert_eq!(
        fake.state().uploads[0].puts,
        [
            (0, CHUNK),
            (CHUNK, CHUNK),
            (2 * CHUNK, 7_000_000 - 2 * CHUNK)
        ],
        "the range the server kept is not sent again"
    );
    assert_eq!(uploaded(&fake), [("big.bin".to_owned(), big)]);
    assert_clean(&fake);
}

#[test]
fn an_upload_sends_a_lost_range_again() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let big = pattern(7_000_000);
    let raw = with_attachments(&[("big.bin", &big)]);
    fake.state().put_faults.push(PutFault {
        status: 503,
        kept: false,
        retry_after: None,
    });

    session.submit(&raw, &two_recipients(), Some(SENT)).unwrap();

    assert_eq!(
        fake.state().uploads[0].puts,
        [
            (0, CHUNK),
            (0, CHUNK),
            (CHUNK, CHUNK),
            (2 * CHUNK, 7_000_000 - 2 * CHUNK)
        ]
    );
    assert_eq!(uploaded(&fake), [("big.bin".to_owned(), big)]);
    assert_clean(&fake);
}

#[test]
fn a_throttled_range_fails_the_send_with_the_wait_and_removes_the_draft() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = with_attachments(&[("big.bin", &pattern(7_000_000))]);
    fake.state().put_faults.push(PutFault {
        status: 429,
        kept: false,
        retry_after: Some(9),
    });

    let mark = mark(&fake);
    let error = session
        .submit(&raw, &two_recipients(), Some(SENT))
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::RateLimited);
    assert_eq!(error.retry_after, Some(Duration::from_secs(9)));
    let calls = calls_since(&fake, mark);
    assert!(
        calls.iter().all(|call| call != "GET /upload/1"),
        "a throttled session is not asked again at once: {calls:?}"
    );
    assert!(
        calls.last().unwrap().ends_with("/permanentDelete"),
        "{calls:?}"
    );
    let state = fake.state();
    assert!(state.messages.is_empty(), "the draft is gone");
    assert!(state.sent_mail.is_empty());
}

#[test]
fn a_range_that_keeps_failing_ends_the_upload_and_removes_the_draft() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = with_attachments(&[("big.bin", &pattern(7_000_000))]);
    for _ in 0..4 {
        fake.state().put_faults.push(PutFault {
            status: 503,
            kept: false,
            retry_after: None,
        });
    }

    let mark = mark(&fake);
    let error = session
        .submit(&raw, &two_recipients(), Some(SENT))
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    let calls = calls_since(&fake, mark);
    assert_eq!(calls.iter().filter(|c| c.starts_with("PUT")).count(), 4);
    assert_eq!(calls.iter().filter(|c| c.starts_with("GET")).count(), 3);
    assert!(fake.state().messages.is_empty());
}

#[test]
fn a_large_draft_is_saved_with_its_attachments_uploaded() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let big = pattern(7_000_000);
    let raw = with_attachments(&[("big.bin", &big)]);

    let mark = mark(&fake);
    let id = session
        .append(DRAFTS, &raw, flags(true, false), None)
        .unwrap();

    assert_eq!(
        calls_since(&fake, mark),
        [
            "POST /v1.0/me/mailFolders/drafts-id/messages",
            "POST /v1.0/me/messages/m1/attachments/createUploadSession",
            "PUT /upload/1",
            "PUT /upload/1",
            "PUT /upload/1",
            "POST /v1.0/$batch",
        ]
    );
    let state = fake.state();
    let draft = state.message_ref(&id);
    assert_eq!(draft.folder, DRAFTS);
    assert!(draft.read && draft.draft);
    assert_eq!(draft.attachments, [("big.bin".to_owned(), big)]);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_message_that_is_too_large_without_attachments_is_refused_by_graph() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let mut raw = b"From: me@example.com\r\nTo: to@example.com\r\nSubject: huge\r\n\r\n".to_vec();
    raw.extend(std::iter::repeat_n(b'a', 3_100_000));

    let mark = mark(&fake);
    let error = session
        .submit(
            &raw,
            &Envelope::new("me@example.com", vec!["to@example.com".into()]),
            None,
        )
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("413"), "{}", error.message);
    assert_eq!(calls_since(&fake, mark), ["POST /v1.0/me/messages"]);
    assert!(fake.state().messages.is_empty());
}

// ---- batches that fail in part, drafts that replace, dates ---------------

fn fault(method: &'static str, needle: &str, status: u16, retry_after: Option<u32>) -> BatchFault {
    BatchFault {
        method,
        needle: needle.to_owned(),
        status,
        retry_after,
        committed: false,
    }
}

/// Every batch the server got after the one that opened the session (it
/// resolves the well-known folders), as the requests it held, each with the
/// places of what it waited for.
fn batches(fake: &FakeGraph) -> Vec<Vec<(String, Vec<String>)>> {
    fake.state()
        .batches
        .iter()
        .skip(1)
        .map(|batch| {
            batch
                .iter()
                .map(|item| (item.request.clone(), item.depends_on.clone()))
                .collect()
        })
        .collect()
}

#[test]
fn a_verb_waits_for_the_flags_of_its_message() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let mut session = open(&fake);
    let answered = MessageFlags {
        answered: true,
        ..flags(true, false)
    };

    session
        .set_flags(&[
            (a.clone(), answered, Vec::new()),
            (b.clone(), flags(true, false), Vec::new()),
        ])
        .unwrap();

    assert_eq!(
        batches(&fake),
        [vec![
            (format!("PATCH /me/messages/{a}"), vec![]),
            (format!("PATCH /me/messages/{a}"), vec!["0".to_owned()]),
            (format!("PATCH /me/messages/{b}"), vec![]),
        ]]
    );
    assert_eq!(fake.state().message_ref(&a).verb, Some(102));
    assert_clean(&fake);
}

#[test]
fn a_throttled_flag_change_is_repeated_alone_with_its_verb_and_the_rest_stand() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    let c = add(&fake, INBOX, "c", T0 + 2);
    fake.state()
        .batch_faults
        .push(fault("PATCH", &format!("/messages/{a}"), 429, Some(1)));
    let mut session = open(&fake);
    let answered = MessageFlags {
        answered: true,
        ..flags(true, false)
    };

    session
        .set_flags(&[
            (a.clone(), answered, Vec::new()),
            (b.clone(), flags(true, false), Vec::new()),
            (c.clone(), flags(true, true), Vec::new()),
        ])
        .unwrap();

    let sent = batches(&fake);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].len(), 4);
    // The message whose change was throttled: its flags and, blocked by their
    // failure, its verb. Nothing else.
    assert_eq!(
        sent[1],
        [
            (format!("PATCH /me/messages/{a}"), vec![]),
            (format!("PATCH /me/messages/{a}"), vec!["0".to_owned()]),
        ]
    );
    let state = fake.state();
    assert!(state.messages.iter().all(|m| m.read));
    assert_eq!(state.message_ref(&a).verb, Some(102));
    assert!(state.message_ref(&c).flagged);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_message_that_is_gone_skips_its_flags_and_its_verb() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let answered = MessageFlags {
        answered: true,
        ..flags(true, false)
    };

    session
        .set_flags(&[("gone".to_owned(), answered, Vec::new())])
        .unwrap();
    assert_clean(&fake);
}

#[test]
fn a_move_throttled_in_its_batch_is_repeated_alone() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    fake.state()
        .batch_faults
        .push(fault("POST", &format!("{b}/move"), 503, None));
    let mut session = open(&fake);

    let moved = session
        .move_items(&[a.clone(), b.clone()], INBOX, TRASH)
        .unwrap();

    assert_eq!(moved.len(), 2);
    let sent = batches(&fake);
    assert_eq!(sent.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    let state = fake.state();
    assert_eq!(state.message_ref(&a).folder, TRASH);
    assert_eq!(state.message_ref(&b).folder, TRASH);
}

#[test]
fn a_copy_that_landed_beside_one_that_gave_out_is_reported_as_unknown() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    fake.state().batch_faults.push(BatchFault {
        committed: true,
        ..fault("POST", &format!("{b}/copy"), 503, None)
    });
    let mut session = open(&fake);

    let error = session.copy_items(&[a, b], TRASH).unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert!(
        error.message.contains("copy result is unknown"),
        "{}",
        error.message
    );
    assert_eq!(batches(&fake).len(), 1, "a copy repeated is two copies");
    let copies = fake
        .state()
        .messages
        .iter()
        .filter(|m| m.folder == TRASH)
        .count();
    assert_eq!(copies, 2);
}

#[test]
fn an_appended_message_keeps_the_date_it_was_received() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: Imported\r\n\r\nhello\r\n";
    let received = 1_600_000_000;

    let sub = sub_mark(&fake);
    let wanted = MessageFlags {
        forwarded: true,
        ..flags(true, false)
    };
    let id = session.append(INBOX, raw, wanted, Some(received)).unwrap();

    assert_eq!(sub_calls_since(&fake, sub).len(), 2, "flags, then the rest");
    assert_eq!(
        batches(&fake),
        [vec![
            (format!("PATCH /me/messages/{id}"), vec![]),
            (format!("PATCH /me/messages/{id}"), vec!["0".to_owned()]),
        ]]
    );
    let state = fake.state();
    let stored = state.message_ref(&id);
    assert_eq!((stored.received, stored.sent), (received, received));
    assert_eq!(stored.verb, Some(104));
    drop(state);
    assert_clean(&fake);
}

#[test]
fn an_appended_message_without_a_date_is_left_as_graph_dated_it() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: Saved\r\n\r\nhello\r\n";

    let sub = sub_mark(&fake);
    let id = session
        .append(INBOX, raw, flags(true, false), None)
        .unwrap();

    assert_eq!(sub_calls_since(&fake, sub).len(), 1, "the flags alone");
    assert_eq!(fake.state().message_ref(&id).received, 1_700_000_000);
    assert_clean(&fake);
}

#[test]
fn a_replacing_append_removes_the_old_draft_after_the_new_one_is_complete() {
    let fake = FakeGraph::start();
    let old = add(&fake, DRAFTS, "old", T0);
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: New\r\n\r\nhello\r\n";
    let wanted = MessageFlags {
        answered: true,
        ..flags(true, false)
    };

    let (id, removed) = session
        .append_replacing(DRAFTS, raw, wanted, Some(1_600_000_000), &old)
        .unwrap();

    assert!(removed);
    assert_eq!(
        batches(&fake),
        [vec![
            (format!("PATCH /me/messages/{id}"), vec![]),
            (format!("PATCH /me/messages/{id}"), vec!["0".to_owned()]),
            (
                format!("POST /me/messages/{old}/permanentDelete"),
                vec!["1".to_owned()]
            ),
        ]]
    );
    let state = fake.state();
    assert!(state.messages.iter().all(|m| m.id != old));
    assert_eq!(state.message_ref(&id).raw, raw);
    assert_eq!(state.message_ref(&id).received, 1_600_000_000);
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_replacing_append_over_a_draft_that_is_gone_still_stores_the_new_one() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: New\r\n\r\nhello\r\n";

    let (id, removed) = session
        .append_replacing(DRAFTS, raw, flags(true, false), None, "gone")
        .unwrap();

    assert!(removed, "gone already is as good as gone");
    assert_eq!(fake.state().message_ref(&id).folder, DRAFTS);
}

#[test]
fn a_replacing_append_that_cannot_finish_the_new_draft_keeps_the_old_and_leaves_no_new() {
    let fake = FakeGraph::start();
    let old = add(&fake, DRAFTS, "old", T0);
    fake.state()
        .batch_faults
        .push(fault("PATCH", "/messages/", 400, None));
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: New\r\n\r\nhello\r\n";

    let error = session
        .append_replacing(DRAFTS, raw, flags(true, false), None, &old)
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    let state = fake.state();
    assert_eq!(state.messages.len(), 1, "only the old draft is left");
    assert_eq!(state.messages[0].id, old);
}

#[test]
fn a_replacing_append_reports_an_old_draft_that_would_not_go() {
    let fake = FakeGraph::start();
    let old = add(&fake, DRAFTS, "old", T0);
    fake.state()
        .batch_faults
        .push(fault("POST", "permanentDelete", 403, None));
    let mut session = open(&fake);
    let raw = b"From: a@example.com\r\nSubject: New\r\n\r\nhello\r\n";

    let (id, removed) = session
        .append_replacing(DRAFTS, raw, flags(true, false), None, &old)
        .unwrap();

    // The engine deletes it itself and reports why it could not.
    assert!(!removed);
    let state = fake.state();
    assert!(state.messages.iter().any(|m| m.id == old));
    assert!(state.messages.iter().any(|m| m.id == id));
}

#[test]
fn a_replacing_submit_sends_the_message_and_removes_the_draft_it_stands_for() {
    let fake = FakeGraph::start();
    let draft = add(&fake, DRAFTS, "draft", T0);
    let mut session = open(&fake);
    let raw = b"From: me@example.com\r\nTo: to@example.com\r\nSubject: Hi\r\n\r\nhello\r\n";
    let envelope = Envelope::new("me@example.com", vec!["to@example.com".into()]);

    let removed = session
        .submit_replacing(raw, &envelope, Some(SENT), &draft)
        .unwrap();

    assert!(removed);
    let state = fake.state();
    assert_eq!(state.sent_mail.len(), 1);
    assert!(state.messages.iter().all(|m| m.id != draft));
}

#[test]
fn a_replacing_submit_whose_draft_would_not_go_is_still_sent() {
    let fake = FakeGraph::start();
    let draft = add(&fake, DRAFTS, "draft", T0);
    fake.state()
        .batch_faults
        .push(fault("POST", "permanentDelete", 403, None));
    let mut session = open(&fake);
    let raw = b"From: me@example.com\r\nTo: to@example.com\r\nSubject: Hi\r\n\r\nhello\r\n";
    let envelope = Envelope::new("me@example.com", vec!["to@example.com".into()]);

    let removed = session
        .submit_replacing(raw, &envelope, Some(SENT), &draft)
        .unwrap();

    assert!(!removed, "the engine removes it and says why it could not");
    let state = fake.state();
    assert_eq!(state.sent_mail.len(), 1, "sent once");
    assert!(state.messages.iter().any(|m| m.id == draft));
}

#[test]
fn a_replacing_submit_that_fails_to_send_leaves_the_draft_alone() {
    let fake = FakeGraph::start();
    let draft = add(&fake, DRAFTS, "draft", T0);
    let mut session = open(&fake);
    // A recipient that cannot stand in a header is refused before sending.
    let envelope = Envelope::new("me@example.com", vec!["to example.com".into()]);

    let error = session
        .submit_replacing(b"Subject: x\r\n\r\nhi\r\n", &envelope, Some(SENT), &draft)
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(fake.state().messages.iter().any(|m| m.id == draft));
}

// ---- sending identities -----------------------------------------------

fn identity_addresses(session: &mut dyn StoreSession) -> Vec<(String, bool)> {
    session
        .server_identities()
        .unwrap()
        .into_iter()
        .map(|identity| (identity.address.as_str().to_owned(), identity.is_default))
        .collect()
}

#[test]
fn the_identities_are_the_primary_address_and_the_smtp_proxy_addresses() {
    let fake = FakeGraph::start();
    fake.state().profile = Some(serde_json::json!({
        "mail": "ada@example.com",
        "proxyAddresses": [
            "SMTP:ada@example.com", "smtp:ada@alias.example.com",
            "X500:/o=Org/cn=ada", "sip:ada@example.com"
        ],
        "displayName": "Ada Lovelace",
    }));
    let mut session = open(&fake);
    let mark = mark(&fake);

    let identities = session.server_identities().unwrap();

    assert_eq!(
        identities
            .iter()
            .map(|identity| (identity.address.as_str(), identity.is_default))
            .collect::<Vec<_>>(),
        [("ada@example.com", true), ("ada@alias.example.com", false)]
    );
    assert!(
        identities
            .iter()
            .all(|identity| identity.name == "Ada Lovelace")
    );
    assert_eq!(calls_since(&fake, mark), ["GET /v1.0/me"]);
    let state = fake.state();
    assert_eq!(
        state.requests.last().unwrap().target,
        "/v1.0/me?$select=mail,proxyAddresses,displayName"
    );
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_sign_in_that_may_not_read_the_user_has_no_identities_to_mirror() {
    let fake = FakeGraph::start();
    fake.state().profile = None;
    let mut session = open(&fake);
    let error = session.server_identities().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}

#[test]
fn a_shared_mailbox_sends_only_as_itself() {
    let fake = FakeGraph::start();
    fake.state().shared.push("support@example.com".into());
    let mut session = open_mailbox(&fake, "support@example.com").unwrap();
    let mark = mark(&fake);
    assert_eq!(
        identity_addresses(session.as_mut()),
        [("support@example.com".to_owned(), true)]
    );
    assert!(calls_since(&fake, mark).is_empty());
}

// ---- importance and follow-up -----------------------------------------

#[test]
fn importance_and_the_flags_dates_are_read_into_the_item() {
    let fake = FakeGraph::start();
    let urgent = add(&fake, INBOX, "urgent", T0);
    let plain = add(&fake, INBOX, "plain", T0 + 1);
    fake.state().update(&urgent, |m| {
        m.importance = Some("high".into());
        m.flagged = true;
        m.flag_due = Some(("2024-05-01T08:30:00.0000000".into(), "UTC".into()));
        m.flag_completed = Some(("2024-05-02T08:30:00.0000000".into(), "UTC".into()));
    });
    let mut session = open(&fake);

    let delta = session.changes(INBOX, None, 50).unwrap();

    let find = |id: &str| delta.upserted.iter().find(|item| item.id == id).unwrap();
    assert_eq!(find(&urgent).priority, Some(fluxmail_proto::Priority::High));
    assert_eq!(
        find(&urgent).follow_up,
        Some(fluxmail_proto::FollowUp {
            due: Some(1_714_552_200),
            completed: Some(1_714_552_200 + 86_400),
        })
    );
    assert_eq!(find(&plain).priority, None);
    assert_eq!(find(&plain).follow_up, None);
    assert_clean(&fake);
}

// ---- focused inbox: writing it ----------------------------------------

#[test]
fn messages_move_between_the_focused_and_other_tabs_in_one_batch() {
    let fake = FakeGraph::start();
    let a = add(&fake, INBOX, "a", T0);
    let b = add(&fake, INBOX, "b", T0 + 1);
    fake.state()
        .update(&a, |m| m.classification = Some("focused".into()));
    let mut session = open(&fake);
    let first = session.changes(INBOX, None, 50).unwrap();
    let sub_mark = fake.state().sub_requests.len();

    session.set_focused(&[a.clone(), b.clone()], false).unwrap();

    let state = fake.state();
    let sent: Vec<&str> = state.sub_requests[sub_mark..]
        .iter()
        .map(|call| call.method.as_str())
        .collect();
    assert_eq!(sent, ["PATCH", "PATCH"]);
    for id in [&a, &b] {
        assert_eq!(
            state.message_ref(id).classification.as_deref(),
            Some("other")
        );
    }
    drop(state);
    // The next delta carries the classification the server holds now.
    let second = session.changes(INBOX, Some(&first.state), 50).unwrap();
    assert!(
        second
            .upserted
            .iter()
            .all(|item| item.focused == Some(false))
    );
    session.set_focused(std::slice::from_ref(&b), true).unwrap();
    assert_eq!(
        fake.state().message_ref(&b).classification.as_deref(),
        Some("focused")
    );
    assert_clean(&fake);
}

// ---- category colors --------------------------------------------------

#[test]
fn category_colors_are_listed_made_and_changed() {
    use fluxmail_proto::{KeywordColor, KeywordHue};
    let fake = FakeGraph::start();
    fake.state().categories = vec![
        serde_json::json!({"id": "c1", "displayName": "Red category", "color": "preset0"}),
        serde_json::json!({"id": "c2", "displayName": "No color", "color": "none"}),
        serde_json::json!({"id": "c3", "displayName": "Plans", "color": "preset24"}),
    ];
    let mut session = open(&fake);
    let color = |keyword: &str, color| KeywordColor {
        keyword: keyword.to_owned(),
        color,
    };

    assert_eq!(
        session.keyword_colors().unwrap(),
        [
            color("Red category", KeywordHue::Red),
            color("Plans", KeywordHue::DarkCranberry)
        ]
    );

    // A name Outlook already has (letter case aside) is recolored, not made twice.
    session
        .set_keyword_color("plans", KeywordHue::Teal)
        .unwrap();
    session
        .set_keyword_color("Travel", KeywordHue::DarkBlue)
        .unwrap();
    assert_eq!(
        session.keyword_colors().unwrap(),
        [
            color("Red category", KeywordHue::Red),
            color("Plans", KeywordHue::Teal),
            color("Travel", KeywordHue::DarkBlue),
        ]
    );
    assert_eq!(fake.state().categories.len(), 4);
    assert_clean(&fake);
}

// ---- holding a message the person can take back -----------------------

const HELD: &[u8] =
    b"From: me@example.com\r\nTo: to@example.com\r\nMessage-ID: <held-1@example.com>\r\nSubject: Later\r\n\r\nhello\r\n";

fn held_until() -> Envelope {
    // 2030-01-01T00:30:00Z
    Envelope::new("me@example.com", vec!["to@example.com".into()]).with_hold_until(1_893_457_800)
}

#[test]
fn a_held_message_waits_in_the_outbox_and_deleting_it_there_takes_it_back() {
    use fluxmail_engine::SubmissionStatus;
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    assert_eq!(session.max_delayed_send(), 30 * 86_400);

    let (submission, status) = session
        .submit_delayed(HELD, &held_until(), Some(SENT), 3600)
        .unwrap();

    assert_eq!(submission, "<held-1@example.com>");
    assert_eq!(status, SubmissionStatus::Pending);
    {
        let state = fake.state();
        let held = state
            .messages
            .iter()
            .find(|m| m.message_id == "<held-1@example.com>")
            .unwrap();
        assert_eq!(held.folder, crate::fake::OUTBOX);
        assert_eq!(held.deferred.as_deref(), Some("2030-01-01T00:30:00Z"));
        assert_eq!(state.count("/sendMail"), 0);
    }
    assert_eq!(
        session.submission_status(&submission).unwrap(),
        SubmissionStatus::Pending
    );

    session.cancel_submission(&submission).unwrap();

    assert!(
        fake.state()
            .messages
            .iter()
            .all(|m| m.message_id != submission)
    );
    assert_eq!(
        session.submission_status(&submission).unwrap(),
        SubmissionStatus::Canceled
    );
    // A message the Outbox no longer holds cannot be taken back.
    let error = session.cancel_submission(&submission).unwrap_err();
    assert_eq!(
        (error.kind, error.message.as_str()),
        (RemoteErrorKind::Protocol, "cannotUnsend")
    );
    assert_clean(&fake);
}

#[test]
fn a_held_message_that_left_the_outbox_is_sent_and_cannot_be_taken_back() {
    use fluxmail_engine::SubmissionStatus;
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let (submission, _) = session
        .submit_delayed(HELD, &held_until(), Some(SENT), 3600)
        .unwrap();

    fake.state().deliver_outbox();

    assert_eq!(
        session.submission_status(&submission).unwrap(),
        SubmissionStatus::Final
    );
    let error = session.cancel_submission(&submission).unwrap_err();
    assert_eq!(error.message, "cannotUnsend");
    assert!(
        fake.state()
            .messages
            .iter()
            .any(|m| m.message_id == submission)
    );
}

#[test]
fn a_held_send_needs_the_time_to_send_at() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let envelope = Envelope::new("me@example.com", vec!["to@example.com".into()]);
    let error = session
        .submit_delayed(HELD, &envelope, Some(SENT), 3600)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(
        fake.state()
            .requests
            .iter()
            .all(|r| !r.target.contains("/messages"))
    );
}
