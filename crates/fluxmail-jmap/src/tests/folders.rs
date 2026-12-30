//! The mailbox list, kept in step with `Mailbox/changes`.

use fluxmail_engine::{RemoteErrorKind, RemoteFolder};
use serde_json::json;

use super::fake::{Fake, Garble, Mail, PastLimit};
use super::{connect, seed};

fn names(folders: &[RemoteFolder]) -> Vec<&str> {
    let mut names: Vec<&str> = folders.iter().map(|f| f.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn folder<'a>(folders: &'a [RemoteFolder], name: &str) -> &'a RemoteFolder {
    folders.iter().find(|f| f.name == name).unwrap()
}

/// The methods of the API requests so far, one list per request.
fn methods(fake: &Fake) -> Vec<Vec<String>> {
    fake.api_requests().iter().map(|r| r.methods()).collect()
}

#[test]
fn the_first_listing_reads_everything_and_a_quiet_one_asks_what_changed() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let first = session.folders().unwrap();
    assert_eq!(names(&first), ["Archive", "Drafts", "Inbox", "Sent"]);
    assert_eq!(methods(&fake), [["Mailbox/get"]]);

    // Nothing changed: one request, answered with no mailbox at all.
    fake.clear_log();
    assert_eq!(session.folders().unwrap(), first);
    assert_eq!(
        methods(&fake),
        [["Mailbox/changes", "Mailbox/get", "Mailbox/get"]]
    );
    let calls = fake.api_requests()[0].calls();
    assert!(calls[0].1["sinceState"].is_string());
    // The mailboxes to fetch are the answer's created and updated ones,
    // by back-reference.
    assert_eq!(
        calls[1].1["#ids"],
        json!({ "resultOf": "c0", "name": "Mailbox/changes", "path": "/created" })
    );
    assert_eq!(
        calls[2].1["#ids"],
        json!({ "resultOf": "c0", "name": "Mailbox/changes", "path": "/updated" })
    );
}

#[test]
fn what_another_client_created_renamed_and_removed_is_picked_up() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.folders().unwrap();
    let (projects, archive, drafts) = fake.with(|model| {
        let archive = model.mailbox("Archive");
        let drafts = model.mailbox("Drafts");
        let projects = model.add_mailbox("Projects", None, None);
        model.edit_mailbox(&archive, |mailbox| "Old".clone_into(&mut mailbox.name));
        model.remove_mailbox(&drafts);
        (projects, archive, drafts)
    });

    fake.clear_log();
    let folders = session.folders().unwrap();
    assert_eq!(names(&folders), ["Inbox", "Old", "Projects", "Sent"]);
    assert_eq!(folder(&folders, "Projects").id, projects);
    assert_eq!(folder(&folders, "Old").id, archive);
    assert!(folders.iter().all(|f| f.id != drafts));
    // One request brought all of it.
    assert_eq!(
        methods(&fake),
        [["Mailbox/changes", "Mailbox/get", "Mailbox/get"]]
    );
}

#[test]
fn counts_follow_the_emails_the_server_gains_and_loses() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let mut session = connect(&fake);
    let before = session.folders().unwrap();
    assert_eq!(
        (
            folder(&before, "Inbox").total,
            folder(&before, "Inbox").unread
        ),
        (3, 3)
    );

    fake.with(|model| {
        model.add_email(&["Inbox"], Mail::new("fresh"));
        model.edit(&ids[0], |email| {
            email.keywords.insert("$seen".to_owned());
        });
        let archive = model.mailbox("Archive");
        model.edit(&ids[1], |email| email.mailboxes = [archive].into());
    });
    let after = session.folders().unwrap();
    // One more arrived, one was read, one left for the archive.
    assert_eq!(
        (
            folder(&after, "Inbox").total,
            folder(&after, "Inbox").unread
        ),
        (3, 2)
    );
    assert_eq!(
        (
            folder(&after, "Archive").total,
            folder(&after, "Archive").unread
        ),
        (1, 1)
    );
}

#[test]
fn more_mailboxes_than_one_get_carries_are_all_listed() {
    for past in [PastLimit::Truncate, PastLimit::Refuse] {
        let fake = Fake::start();
        fake.with(|model| {
            model.add_mailbox("Projects", None, None);
            model.add_mailbox("Receipts", None, None);
            model.config.max_get = 3;
            model.config.past_mailbox_limit = Some(past);
        });
        let all = ["Archive", "Drafts", "Inbox", "Projects", "Receipts", "Sent"];
        let mut session = connect(&fake);
        let first = session.folders().unwrap();
        assert_eq!(names(&first), all);
        // A later listing from scratch loses none of them either.
        fake.with(|model| {
            model.config.fail_method = Some(("Mailbox/changes", "cannotCalculateChanges"));
        });
        assert_eq!(session.folders().unwrap(), first);
    }
}

#[test]
fn a_mailbox_removed_between_two_pages_costs_no_other_its_place() {
    let fake = Fake::start();
    let expected = fake.with(|model| {
        model.add_mailbox("Projects", None, None);
        model.add_mailbox("Receipts", None, None);
        model.config.max_get = 3;
        model.config.max_query_limit = Some(2);
        model.config.past_mailbox_limit = Some(PastLimit::Truncate);
        // The one listed first goes: those after it move up a position.
        let first = model.mailboxes.keys().next().unwrap().clone();
        let gone = model.mailboxes[&first].name.clone();
        model.config.remove_after_mailbox_query = [first].into();
        let mut left: Vec<String> = model
            .mailboxes
            .values()
            .map(|mailbox| mailbox.name.clone())
            .filter(|name| *name != gone)
            .collect();
        left.sort_unstable();
        left
    });

    let folders = connect(&fake).folders().unwrap();

    assert_eq!(names(&folders), expected);
}

#[test]
fn mail_that_keeps_coming_in_does_not_stop_the_listing_of_mailboxes() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.max_get = 3;
        model.config.max_query_limit = Some(2);
        model.config.past_mailbox_limit = Some(PastLimit::Truncate);
        model.config.restless_mailboxes = true;
    });

    let folders = connect(&fake).folders().unwrap();

    assert_eq!(names(&folders), ["Archive", "Drafts", "Inbox", "Sent"]);
}

#[test]
fn mailboxes_that_keep_moving_under_the_pages_are_not_listed() {
    let fake = Fake::start();
    let left = fake.with(|model| {
        for n in 0..8 {
            model.add_mailbox(&format!("Project {n}"), None, None);
        }
        model.config.max_get = 3;
        model.config.max_query_limit = Some(2);
        model.config.past_mailbox_limit = Some(PastLimit::Truncate);
        // One goes after each of the two pages of all four attempts.
        model.config.remove_after_mailbox_query = model.mailboxes.keys().take(8).cloned().collect();
        model.mailboxes.len() - 8
    });
    let mut session = connect(&fake);

    // A list that may be short would have the missing folders deleted.
    let error = session.folders().unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Deferred);
    assert_eq!(session.folders().unwrap().len(), left);
}

#[test]
fn a_server_that_does_not_page_mailboxes_is_asked_no_further() {
    let fake = Fake::start();
    fake.with(|model| {
        for n in model.mailboxes.len()..500 {
            model.add_mailbox(&format!("Project {n}"), None, None);
        }
        model.config.max_get = 500;
        model.config.unpaged_mailbox_query = true;
    });

    // As many as one get carries, so that the list may have been cut.
    let folders = connect(&fake).folders().unwrap();

    assert_eq!(folders.len(), 500);
}

#[test]
fn a_mailbox_is_created_without_a_role_it_does_not_have() {
    let fake = Fake::start();
    fake.with(|model| model.config.role_is_server_set = true);
    let mut session = connect(&fake);
    let id = session.create_folder(None, "Mine", None).unwrap();
    fake.with(|model| assert_eq!(model.mailboxes[&id].name, "Mine"));
}

#[test]
fn changes_the_client_made_itself_are_not_missed() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.folders().unwrap();
    let id = session.create_folder(None, "Mine", None).unwrap();
    session.rename_folder(&id, None, "Mine too").unwrap();

    fake.clear_log();
    let folders = session.folders().unwrap();
    assert_eq!(folder(&folders, "Mine too").id, id);
    assert!(folders.iter().all(|f| f.name != "Mine"));
    assert_eq!(
        methods(&fake),
        [["Mailbox/changes", "Mailbox/get", "Mailbox/get"]]
    );

    session.delete_folder(&id).unwrap();
    assert_eq!(
        names(&session.folders().unwrap()),
        ["Archive", "Drafts", "Inbox", "Sent"]
    );
}

#[test]
fn a_folder_change_whose_answer_was_lost_succeeds_when_it_is_sent_again() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let parent = session.create_folder(None, "Parent", None).unwrap();
    // The same name elsewhere is another folder.
    session.create_folder(None, "Mine", None).unwrap();
    let lose = |lost: bool| {
        fake.with(|model| {
            model.config.garble = lost.then_some(("Mailbox/set", Garble::Truncated));
        });
    };

    lose(true);
    assert!(session.create_folder(Some(&parent), "Mine", None).is_err());
    lose(false);
    let id = session.create_folder(Some(&parent), "Mine", None).unwrap();
    fake.with(|model| {
        let made = &model.mailboxes[&id];
        assert_eq!(made.parent.as_deref(), Some(parent.as_str()));
        assert_eq!(model.mailboxes.len(), 7);
    });

    lose(true);
    assert!(session.delete_folder(&id).is_err());
    lose(false);
    session.delete_folder(&id).unwrap();
    fake.with(|model| assert_eq!(model.mailboxes.len(), 6));
}

#[test]
fn a_server_that_forgot_its_history_is_asked_for_everything_again() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.folders().unwrap();
    fake.with(|model| {
        model.add_mailbox("Later", None, None);
        model.forget_history();
    });

    fake.clear_log();
    let folders = session.folders().unwrap();
    assert_eq!(
        names(&folders),
        ["Archive", "Drafts", "Inbox", "Later", "Sent"]
    );
    // The changes could not be calculated, so the list was read whole.
    assert_eq!(
        methods(&fake),
        [
            vec!["Mailbox/changes", "Mailbox/get", "Mailbox/get"],
            vec!["Mailbox/get"],
        ]
    );

    // And the list is current again afterwards.
    fake.with(|model| {
        model.add_mailbox("Latest", None, None);
    });
    fake.clear_log();
    assert_eq!(session.folders().unwrap().len(), 6);
    assert_eq!(
        methods(&fake),
        [["Mailbox/changes", "Mailbox/get", "Mailbox/get"]]
    );
}

#[test]
fn more_changes_than_an_answer_holds_are_fetched_in_rounds() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_get = 2);
    let mut session = connect(&fake);
    session.folders().unwrap();
    fake.with(|model| {
        for n in 0..5 {
            model.add_mailbox(&format!("New {n}"), None, None);
        }
    });

    fake.clear_log();
    let folders = session.folders().unwrap();
    assert_eq!(folders.len(), 9);
    for n in 0..5 {
        assert!(folders.iter().any(|f| f.name == format!("New {n}")));
    }
    // Two mailboxes a round: 2 + 2 + 1.
    let requests = fake.api_requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|r| r.calls()[0].1["maxChanges"] == json!(2))
    );
}

#[test]
fn a_mailbox_created_and_removed_between_two_looks_never_shows() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.folders().unwrap();
    fake.with(|model| {
        let id = model.add_mailbox("Blink", None, None);
        model.remove_mailbox(&id);
    });
    assert_eq!(
        names(&session.folders().unwrap()),
        ["Archive", "Drafts", "Inbox", "Sent"]
    );
}

#[test]
fn rights_sort_order_and_the_newer_roles_come_with_the_listing() {
    use fluxmail_proto::{MailboxRights, MailboxRole};

    let fake = Fake::start();
    fake.with(|model| {
        for (name, order) in [("Archive", 5), ("Inbox", 10), ("Drafts", 20), ("Sent", 20)] {
            let id = model.mailbox(name);
            model.edit_mailbox(&id, |mailbox| mailbox.sort_order = order);
        }
        let all = json!({
            "mayReadItems": true, "mayAddItems": true, "mayRemoveItems": true,
            "maySetSeen": true, "maySetKeywords": true, "mayCreateChild": true,
            "mayRename": true, "mayDelete": true, "maySubmit": true
        });
        let read_only = json!({
            "mayReadItems": true, "mayAddItems": false, "mayRemoveItems": false,
            "maySetSeen": false, "maySetKeywords": false, "mayCreateChild": false,
            "mayRename": false, "mayDelete": false, "maySubmit": false
        });
        let inbox = model.mailbox("Inbox");
        model.edit_mailbox(&inbox, |mailbox| mailbox.rights = Some(all));
        let archive = model.mailbox("Archive");
        model.edit_mailbox(&archive, |mailbox| mailbox.rights = Some(read_only));
        for (name, role) in [
            ("Important", "important"),
            ("Starred", "flagged"),
            ("Later", "snoozed"),
            ("Outbox", "scheduled"),
            ("Notes", "memos"),
        ] {
            model.add_mailbox(name, None, Some(role));
        }
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let folders = session.folders().unwrap();

    let properties = &fake.api_requests()[0].calls()[0].1["properties"];
    for property in ["sortOrder", "myRights"] {
        assert!(
            properties
                .as_array()
                .is_some_and(|all| all.iter().any(|p| p == property)),
            "{property} is not asked for: {properties}"
        );
    }
    let listed = |folders: &[RemoteFolder]| -> Vec<String> {
        folders.iter().map(|f| f.name.clone()).collect()
    };
    // The server's order: `sortOrder`, then name.
    assert_eq!(
        listed(&folders),
        [
            "Important",
            "Later",
            "Notes",
            "Outbox",
            "Starred",
            "Archive",
            "Inbox",
            "Drafts",
            "Sent"
        ]
    );
    let roles: Vec<Option<MailboxRole>> = folders.iter().map(|f| f.role).collect();
    assert_eq!(
        roles[..5],
        [
            Some(MailboxRole::Important),
            Some(MailboxRole::Snoozed),
            Some(MailboxRole::Memos),
            Some(MailboxRole::Scheduled),
            Some(MailboxRole::Flagged),
        ]
    );
    assert_eq!(
        folder(&folders, "Inbox").rights,
        Some(MailboxRights {
            read: true,
            write: true,
            insert: true,
            delete: true,
            admin: true,
        })
    );
    assert_eq!(
        folder(&folders, "Archive").rights,
        Some(MailboxRights {
            read: true,
            write: false,
            insert: false,
            delete: false,
            admin: false,
        })
    );
    // A server that does not say leaves the rights open.
    assert_eq!(folder(&folders, "Sent").rights, None);
    assert!(folders.iter().all(|f| !f.shared));

    // A new order arrives with the changes, not with a second full listing.
    fake.with(|model| {
        let id = model.mailbox("Archive");
        model.edit_mailbox(&id, |mailbox| mailbox.sort_order = 99);
    });
    fake.clear_log();
    let later = session.folders().unwrap();
    assert_eq!(listed(&later).last().map(String::as_str), Some("Archive"));
    assert_eq!(methods(&fake)[0][0], "Mailbox/changes");
}
