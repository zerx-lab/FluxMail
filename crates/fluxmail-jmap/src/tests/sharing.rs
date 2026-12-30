//! The session's accounts, the principals a mailbox can be shared with
//! (RFC 9670), and a mailbox's access list as `shareWith`.

use fluxmail_engine::{RemoteErrorKind, StoreConnector as _};
use fluxmail_proto::{AclEntry, MailboxRole, PrincipalKind};
use serde_json::{Value, json};

use super::fake::{ACCOUNT, Fake};
use super::{connect, login};
use crate::JmapConnector;

/// A server that shares mailboxes, with a person and a group to share
/// with.
fn sharing_server() -> Fake {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.principals = true;
        model.principals = vec![
            json!({"id": "p2", "type": "individual", "name": "Bob", "email": "bob@example.com"}),
            json!({"id": "p3", "type": "group", "name": "Staff", "email": null}),
            json!({"id": "p4", "type": "resource", "name": "Projector"}),
        ];
    });
    fake
}

fn entry(identifier: &str, rights: &str) -> AclEntry {
    AclEntry {
        identifier: identifier.to_owned(),
        rights: rights.to_owned(),
        others: Vec::new(),
    }
}

fn shared_with(fake: &Fake, mailbox: &str, principal: &str) -> Option<Value> {
    fake.with(|model| {
        let id = model.mailbox(mailbox);
        model.mailboxes.get(&id)?.share_with.get(principal).cloned()
    })
}

#[test]
fn the_sessions_mail_accounts_are_listed_with_their_names() {
    let fake = Fake::start();
    fake.with(|model| model.config.shared_account = Some("A2"));

    let accounts = JmapConnector::plain_http()
        .accounts(&fake.session_url(), &login())
        .unwrap();

    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0].id, ACCOUNT);
    assert!(accounts[0].is_personal && !accounts[0].is_read_only);
    assert_eq!(accounts[1].id, "A2");
    assert_eq!(accounts[1].name, "Shared");
    assert!(!accounts[1].is_personal);
    // The session resource answers: no request goes to the API.
    assert!(fake.api_requests().is_empty());
}

#[test]
fn principals_are_listed_from_the_principals_account() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    assert!(session.features().sharing);

    let principals = session.principals().unwrap();

    assert_eq!(principals.len(), 3);
    assert_eq!(principals[0].id, "p2");
    assert_eq!(principals[0].kind, PrincipalKind::Individual);
    assert_eq!(principals[0].email.as_deref(), Some("bob@example.com"));
    assert_eq!(principals[1].kind, PrincipalKind::Group);
    assert_eq!(principals[1].email, None);
    assert_eq!(principals[2].kind, PrincipalKind::Resource);
    let calls = fake.api_requests();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].methods(), ["Principal/get"]);
}

#[test]
fn a_server_without_principals_shares_nothing() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert!(!session.features().sharing);

    for error in [
        session.principals().unwrap_err(),
        session.folder_acl("anything").unwrap_err(),
        session.set_folder_acl("anything", "p2", "lr").unwrap_err(),
        session.delete_folder_acl("anything", "p2").unwrap_err(),
    ] {
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    }
    assert!(fake.api_requests().is_empty());
}

#[test]
fn sharing_a_mailbox_writes_share_with_and_reads_it_back_as_letters() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    let inbox = fake.with(|model| model.mailbox("Inbox"));

    session.set_folder_acl(&inbox, "p2", "lrsw").unwrap();

    let stored = shared_with(&fake, "Inbox", "p2").unwrap();
    assert_eq!(stored["mayReadItems"], true);
    assert_eq!(stored["maySetSeen"], true);
    assert_eq!(stored["maySetKeywords"], true);
    assert_eq!(stored["mayAddItems"], false);
    assert_eq!(stored["mayAdmin"], false);
    assert_eq!(session.folder_acl(&inbox).unwrap(), [entry("p2", "lrsw")]);

    // A change adds or takes away just what it names.
    session.set_folder_acl(&inbox, "p2", "+it").unwrap_err();
    session.set_folder_acl(&inbox, "p2", "+i").unwrap();
    session.set_folder_acl(&inbox, "p2", "-w").unwrap();
    assert_eq!(session.folder_acl(&inbox).unwrap(), [entry("p2", "lrsi")]);
    session.set_folder_acl(&inbox, "p3", "lrx").unwrap();
    let mut listed = session.folder_acl(&inbox).unwrap();
    listed.sort_by(|a, b| a.identifier.cmp(&b.identifier));
    assert_eq!(listed, [entry("p2", "lrsi"), entry("p3", "lrx")]);
    let stored = shared_with(&fake, "Inbox", "p3").unwrap();
    assert_eq!(stored["mayRename"], true);
    assert_eq!(stored["mayDelete"], true);

    // Rights taken away down to nothing, and a deletion, stop the sharing.
    session.set_folder_acl(&inbox, "p2", "").unwrap();
    session.delete_folder_acl(&inbox, "p3").unwrap();
    assert_eq!(session.folder_acl(&inbox).unwrap(), []);
    assert_eq!(shared_with(&fake, "Inbox", "p2"), None);
    assert_eq!(shared_with(&fake, "Inbox", "p3"), None);
}

#[test]
fn a_share_made_meanwhile_is_not_overwritten_by_the_first_one() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    let inbox = fake.with(|model| model.mailbox("Inbox"));
    // Read as shared with nobody, and shared by somebody else before the
    // write arrives.
    fake.with(|model| {
        model.share_before_set = Some((
            "Inbox".to_owned(),
            "p3".to_owned(),
            json!({"mayReadItems": true}),
        ));
    });

    session.set_folder_acl(&inbox, "p2", "lr").unwrap();

    assert_eq!(
        session.folder_acl(&inbox).unwrap(),
        [entry("p2", "lr"), entry("p3", "lr")]
    );
}

#[test]
fn stopping_a_share_somebody_else_stopped_already_succeeds() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    let inbox = fake.with(|model| model.mailbox("Inbox"));

    session.delete_folder_acl(&inbox, "p2").unwrap();

    assert_eq!(session.folder_acl(&inbox).unwrap(), []);
}

#[test]
fn rights_without_a_letter_are_listed_and_outlast_a_change() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    let inbox = fake.with(|model| {
        let id = model.mailbox("Inbox");
        let mailbox = model.mailboxes.get_mut(&id).unwrap();
        mailbox.share_with.insert(
            "p2".to_owned(),
            json!({"mayReadItems": true, "mayRename": true, "mayDelete": false, "x:pin": true}),
        );
        mailbox
            .share_with
            .insert("p3".to_owned(), json!({"x:pin": true}));
        id
    });
    let others = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();

    // Whoever has only such rights is on the list too.
    let listed = session.folder_acl(&inbox).unwrap();
    assert_eq!(
        listed,
        [
            AclEntry {
                others: others(&["mayRename", "x:pin"]),
                ..entry("p2", "lr")
            },
            AclEntry {
                others: others(&["x:pin"]),
                ..entry("p3", "")
            },
        ]
    );

    session.set_folder_acl(&inbox, "p2", "+s").unwrap();
    session.set_folder_acl(&inbox, "p2", "-lr").unwrap();
    session.set_folder_acl(&inbox, "p2", "-s").unwrap();

    assert_eq!(
        shared_with(&fake, "Inbox", "p2").unwrap(),
        json!({
            "mayReadItems": false,
            "maySetSeen": false,
            "mayRename": true,
            "mayDelete": false,
            "x:pin": true,
        })
    );
}

#[test]
fn rights_a_jmap_server_cannot_state_are_refused_without_a_request() {
    let fake = sharing_server();
    let mut session = connect(&fake);
    let inbox = fake.with(|model| model.mailbox("Inbox"));
    session.set_folder_acl(&inbox, "p2", "lr").unwrap();
    fake.clear_log();

    // Part of a group, a letter without a right, and a negative entry.
    for (identifier, rights) in [("p2", "l"), ("p2", "lrd"), ("p2", "+t"), ("-p2", "lr")] {
        let error = session
            .set_folder_acl(&inbox, identifier, rights)
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{rights}");
    }
    assert_eq!(session.folder_acl(&inbox).unwrap(), [entry("p2", "lr")]);
}

#[test]
fn the_rights_that_can_be_given_are_the_groups_of_jmap_rights() {
    let fake = sharing_server();
    let mut session = connect(&fake);

    let rights = session.folder_acl_rights("any", "p2").unwrap();

    assert_eq!(rights.required, "");
    assert_eq!(
        rights.optional,
        ["lr", "s", "w", "i", "p", "k", "x", "te", "a"]
    );
}

#[test]
fn a_server_that_refuses_the_sharing_fails_the_change() {
    let fake = sharing_server();
    let mut session = connect(&fake);

    let error = session
        .set_folder_acl("no-such-mailbox", "p2", "lr")
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("no-such-mailbox"),
        "{}",
        error.message
    );
}

#[test]
fn a_special_folder_is_made_with_its_role() {
    let fake = Fake::start();
    let mut session = connect(&fake);

    let id = session
        .create_folder(None, "Notes", Some(MailboxRole::Memos))
        .unwrap();

    let role = fake.with(|model| model.mailboxes.get(&id).and_then(|m| m.role.clone()));
    assert_eq!(role.as_deref(), Some("memos"));
    // The role is the server's to give once: a second folder asking for the
    // role of the Archive is refused, and none is made.
    let error = session
        .create_folder(None, "Old", Some(MailboxRole::Archive))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("role"), "{}", error.message);
    assert!(fake.with(|model| model.mailboxes.values().all(|m| m.name != "Old")));
    // A folder with no special role needs none.
    session.create_folder(None, "Plain", None).unwrap();
    // `Other` stands for no role, which a request for one cannot name.
    let error = session
        .create_folder(None, "Other", Some(MailboxRole::Other))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}
