//! What a mail server that shares its mailboxes, lists its session's
//! accounts and makes folders with roles lets the engine do, over the fake
//! server of `identity.rs`.

use fluxmail_proto::{
    AclEntry, GmailSettings, JmapAccount, Mailbox, MailboxId, PrincipalKind, SharingPrincipal,
};

use super::identity::{Harness, Server};
use super::*;

fn jmap() -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.com/jmap".to_owned(),
        username: "ada@example.com".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    })
}

fn gmail() -> ServerSettings {
    ServerSettings::Gmail(GmailSettings::default())
}

fn sharing_server() -> Server {
    let server = Server::new(Vec::new());
    {
        let mut state = server.state();
        state.sharing = true;
        state.principals = vec![SharingPrincipal {
            id: "p2".to_owned(),
            kind: PrincipalKind::Individual,
            name: "Bob".to_owned(),
            email: Some("bob@example.com".to_owned()),
        }];
    }
    server
}

fn mailboxes(harness: &Harness) -> Vec<Mailbox> {
    match harness.engine.query(Query::Mailboxes).unwrap() {
        Response::Mailboxes(mailboxes) => mailboxes,
        other => panic!("{other:?}"),
    }
}

fn inbox(harness: &Harness) -> MailboxId {
    mailboxes(harness)
        .into_iter()
        .find(|mailbox| mailbox.role == MailboxRole::Inbox)
        .unwrap()
        .id
}

fn unsupported(error: &Error) -> bool {
    matches!(error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unsupported)
}

#[test]
fn a_jmap_account_lists_the_accounts_of_its_session() {
    let server = Server::new(Vec::new());
    let accounts = vec![
        JmapAccount {
            id: "A1".to_owned(),
            name: "ada@example.com".to_owned(),
            is_personal: true,
            is_read_only: false,
        },
        JmapAccount {
            id: "A2".to_owned(),
            name: "Team".to_owned(),
            is_personal: false,
            is_read_only: true,
        },
    ];
    server.state().accounts = accounts.clone();
    let harness = Harness::start(&jmap(), &server);

    let listed = harness
        .engine
        .query(Query::JmapAccounts {
            account: harness.account,
        })
        .unwrap();

    assert_eq!(listed, Response::JmapAccounts(accounts));
}

#[test]
fn an_account_without_a_session_of_accounts_is_refused() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .query(Query::JmapAccounts {
            account: harness.account,
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
}

#[test]
fn a_jmap_mailbox_is_shared_read_and_unshared_through_the_engine() {
    let server = sharing_server();
    let harness = Harness::start(&jmap(), &server);
    let mailbox = inbox(&harness);
    let account = harness.account;

    let principals = harness
        .engine
        .query(Query::SharingPrincipals { account })
        .unwrap();
    let Response::SharingPrincipals(principals) = principals else {
        panic!("{principals:?}");
    };
    assert_eq!(principals.len(), 1);
    assert_eq!(principals[0].id, "p2");

    harness
        .engine
        .execute(Command::SetMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
            rights: "lrs".to_owned(),
        })
        .unwrap();
    assert_eq!(
        server.state().acl_changes,
        [("inbox".to_owned(), "p2".to_owned(), "lrs".to_owned())]
    );
    let listed = harness
        .engine
        .query(Query::MailboxAcl { account, mailbox })
        .unwrap();
    assert_eq!(
        listed,
        Response::MailboxAcl(vec![AclEntry {
            identifier: "p2".to_owned(),
            rights: "lrs".to_owned(),
        }])
    );
    let rights = harness
        .engine
        .query(Query::MailboxAclRights {
            account,
            mailbox,
            identifier: "p2".to_owned(),
        })
        .unwrap();
    assert!(
        matches!(rights, Response::MailboxAclRights(_)),
        "{rights:?}"
    );

    harness
        .engine
        .execute(Command::DeleteMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
        })
        .unwrap();
    assert_eq!(
        harness
            .engine
            .query(Query::MailboxAcl { account, mailbox })
            .unwrap(),
        Response::MailboxAcl(Vec::new())
    );
}

#[test]
fn a_jmap_server_that_shares_nothing_refuses_access_lists() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&jmap(), &server);
    let mailbox = inbox(&harness);
    let account = harness.account;

    let list = harness
        .engine
        .query(Query::MailboxAcl { account, mailbox })
        .unwrap_err();
    let set = harness
        .engine
        .execute(Command::SetMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
            rights: "lr".to_owned(),
        })
        .unwrap_err();

    assert!(unsupported(&list), "{list:?}");
    assert!(unsupported(&set), "{set:?}");
    assert!(server.state().acl_changes.is_empty());
}

#[test]
fn a_gmail_account_has_no_principals() {
    let server = sharing_server();
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .query(Query::SharingPrincipals {
            account: harness.account,
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
}

#[test]
fn a_jmap_folder_is_made_with_its_role_and_a_role_is_given_once() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&jmap(), &server);
    let account = harness.account;

    harness
        .engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Receipts".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap();
    harness.sync();

    assert_eq!(
        server.state().made,
        [(None, "Receipts".to_owned(), Some(MailboxRole::Archive))]
    );
    let receipts = mailboxes(&harness)
        .into_iter()
        .find(|mailbox| mailbox.path == ["Receipts"])
        .unwrap();
    assert_eq!(receipts.role, MailboxRole::Archive);
    // The account has an Archive now: a second folder cannot be one.
    let error = harness
        .engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Old".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap_err();
    assert!(matches!(error, Error::MailboxExists(_)), "{error:?}");
    assert_eq!(server.state().made.len(), 1);
}

#[test]
fn a_server_that_cannot_give_a_folder_a_role_refuses_before_asking() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .execute(Command::CreateMailbox {
            account: harness.account,
            parent: None,
            name: "Receipts".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
    assert!(server.state().made.is_empty());
}
