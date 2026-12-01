// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use fluxmail_engine::{
    Connector, Discovery, DiscoveryError, Engine, EngineOptions, MailSession, MailboxRecord,
    MailboxStatus, NewMessage, RemoteError, RemoteErrorKind, Secrets, SecretsError, Services,
    Storage, StorageError, StoredMailbox,
};
use fluxmail_proto::{
    Account, AccountId, Command, Correspondent, EmailAddress, Endpoint, Event, Failure,
    FailureKind, MailboxId, MailboxRole, MessageFlags, MessageId, MessageScope, NewAccount, Query,
    Response, Security, ServerSettings,
};
use fluxmail_store_sqlite::{OpenError, SchemaMode, SqliteStorage};
use rusqlite::Connection;

fn new_account(display_name: &str, address: &str) -> NewAccount {
    NewAccount {
        display_name: display_name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
    }
}

fn settings(host: &str, incoming: Security, outgoing: Security) -> ServerSettings {
    ServerSettings {
        incoming: Endpoint {
            host: format!("imap.{host}"),
            port: 993,
            security: incoming,
        },
        outgoing: Endpoint {
            host: format!("smtp.{host}"),
            port: 587,
            security: outgoing,
        },
        username: format!("ada@{host}"),
    }
}

fn record(remote: &str, role: MailboxRole) -> MailboxRecord {
    MailboxRecord {
        remote: remote.to_owned(),
        path: vec![remote.to_owned()],
        role,
    }
}

/// Adds or updates one mailbox and leaves the account's others as they are.
fn upsert(
    storage: &mut SqliteStorage,
    account: AccountId,
    wanted: &MailboxRecord,
) -> StoredMailbox {
    let mut listing: Vec<MailboxRecord> = storage
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .filter(|stored| stored.remote != wanted.remote)
        .map(|stored| MailboxRecord {
            remote: stored.remote,
            path: stored.mailbox.path,
            role: stored.mailbox.role,
        })
        .collect();
    listing.push(wanted.clone());
    storage
        .replace_mailboxes(account, &listing)
        .unwrap()
        .stored
        .into_iter()
        .find(|stored| stored.remote == wanted.remote)
        .unwrap()
}

fn message(uid: u32, date: i64) -> NewMessage {
    NewMessage {
        uid,
        subject: format!("Subject {uid}"),
        from: Some(Correspondent {
            name: Some("Grace".to_owned()),
            address: "grace@example.com".to_owned(),
        }),
        to: vec![
            Correspondent {
                name: None,
                address: "ada@example.com".to_owned(),
            },
            Correspondent {
                name: Some("Bob \"B\"".to_owned()),
                address: "bob@example.com".to_owned(),
            },
        ],
        date,
        flags: MessageFlags::default(),
        size: 1_000 + uid,
    }
}

fn ids(messages: &[fluxmail_proto::MessageSummary]) -> Vec<MessageId> {
    messages.iter().map(|message| message.id).collect()
}

fn count(path: &Path, table: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// What another connection to the file sees of the writes made through the
/// storage: `PRAGMA data_version` moves exactly when a transaction of another
/// connection commits a change.
struct Observer(Connection);

impl Observer {
    fn new(path: &Path) -> Self {
        Self(Connection::open(path).unwrap())
    }

    fn version(&self) -> i64 {
        self.0
            .pragma_query_value(None, "data_version", |row| row.get(0))
            .unwrap()
    }
}

fn read() -> MessageFlags {
    MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    }
}

/// An in-memory storage with one account holding an inbox.
fn with_inbox() -> (SqliteStorage, Account, MailboxId) {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let account = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let inbox = upsert(
        &mut storage,
        account.id,
        &record("INBOX", MailboxRole::Inbox),
    );
    (storage, account, inbox.mailbox.id)
}

/// A file-backed storage with one account holding an inbox, and the
/// observer of its file.
fn with_inbox_on_disk(dir: &tempfile::TempDir) -> (SqliteStorage, Observer, Account, MailboxId) {
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let account = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let inbox = upsert(
        &mut storage,
        account.id,
        &record("INBOX", MailboxRole::Inbox),
    );
    (storage, Observer::new(&path), account, inbox.mailbox.id)
}

#[test]
fn accounts_round_trip_in_insertion_order() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();

    assert_eq!(ada.settings, None);
    assert_eq!(storage.accounts().unwrap(), vec![ada.clone(), bob]);
    assert_eq!(storage.account(ada.id).unwrap(), Some(ada.clone()));
    assert_eq!(storage.account(AccountId::new(99)).unwrap(), None);
    assert!(storage.delete_account(ada.id).unwrap());
    assert!(!storage.delete_account(ada.id).unwrap());
    assert_eq!(storage.accounts().unwrap().len(), 1);
}

#[test]
fn addresses_are_unique_regardless_of_case() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();

    let error = storage
        .insert_account(&new_account("", "ADA@example.com"))
        .unwrap_err();
    assert!(matches!(error, StorageError::Duplicate));
    assert_eq!(storage.accounts().unwrap().len(), 1);
}

#[test]
fn data_survives_reopening_and_migrations_are_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("fluxmail.sqlite");
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
    }
    let storage = SqliteStorage::open(&path).unwrap();
    let accounts = storage.accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].address.as_str(), "ada@example.com");

    // A database already at the current version is not backed up again.
    let backups = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".bak"))
        .count();
    assert_eq!(backups, 0);
}

#[test]
fn a_version_one_database_migrates_keeps_its_accounts_and_leaves_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE accounts (
                    id INTEGER PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    address TEXT NOT NULL UNIQUE COLLATE NOCASE
                ) STRICT;
                INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com');
                PRAGMA user_version = 1;",
            )
            .unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    let accounts = storage.accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].display_name, "Ada");
    assert_eq!(accounts[0].settings, None);

    // The migrated database takes the new tables' rows.
    let inbox = upsert(
        &mut storage,
        accounts[0].id,
        &record("INBOX", MailboxRole::Inbox),
    );
    storage
        .insert_messages(inbox.mailbox.id, vec![message(1, 10)])
        .unwrap();
    let version: i64 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);

    // The backup is the database as it was: version 1, the account, no
    // new tables.
    let backup = Connection::open(dir.path().join("fluxmail.sqlite.v1.bak")).unwrap();
    let backed_up: i64 = backup
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(backed_up, 1);
    let rows: i64 = backup
        .query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    let tables: i64 = backup
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'mailboxes'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
}

#[test]
fn databases_from_newer_builds_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();

    for mode in [SchemaMode::Migrate, SchemaMode::MigrateThenSync] {
        let error = SqliteStorage::open_with(&path, mode).unwrap_err();
        assert!(matches!(error, OpenError::TooNew { found: 999, .. }));
        assert_eq!(Failure::from(error).kind, FailureKind::Unavailable);
    }
}

#[test]
fn unreadable_rows_surface_as_storage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    drop(SqliteStorage::open(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO accounts (display_name, address) VALUES ('', 'not an address')",
            [],
        )
        .unwrap();

    let storage = SqliteStorage::open(&path).unwrap();
    assert!(matches!(storage.accounts(), Err(StorageError::Backend(_))));
}

#[test]
fn unknown_roles_and_securities_surface_as_storage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("", "ada@example.com"))
            .unwrap();
        storage
            .set_account_settings(
                account.id,
                &settings("example.com", Security::Tls, Security::Tls),
            )
            .unwrap();
        upsert(
            &mut storage,
            account.id,
            &record("INBOX", MailboxRole::Inbox),
        );
    }
    let connection = Connection::open(&path).unwrap();
    connection
        .execute("UPDATE mailboxes SET role = 'spam'", [])
        .unwrap();
    let storage = SqliteStorage::open(&path).unwrap();
    assert!(matches!(
        storage.mailboxes(None),
        Err(StorageError::Backend(_))
    ));

    connection
        .execute("UPDATE accounts SET incoming_security = 'plain'", [])
        .unwrap();
    assert!(matches!(storage.accounts(), Err(StorageError::Backend(_))));
}

#[test]
fn server_settings_round_trip_and_are_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();

    let first = settings("example.com", Security::Tls, Security::StartTls);
    let updated = storage
        .set_account_settings(ada.id, &first)
        .unwrap()
        .unwrap();
    assert_eq!(updated.settings, Some(first.clone()));
    assert_eq!(updated.id, ada.id);
    assert_eq!(updated.display_name, "Ada");

    let second = settings("example.org", Security::StartTls, Security::Tls);
    storage.set_account_settings(ada.id, &second).unwrap();
    assert_eq!(
        storage.account(ada.id).unwrap().unwrap().settings,
        Some(second.clone())
    );
    assert_eq!(storage.account(bob.id).unwrap().unwrap().settings, None);
    assert_eq!(
        storage
            .set_account_settings(AccountId::new(99), &first)
            .unwrap(),
        None
    );

    drop(storage);
    let storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(
        storage.accounts().unwrap().first().unwrap().settings,
        Some(second)
    );
}

#[test]
fn deleting_an_account_deletes_its_mailboxes_messages_and_bodies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    for account in [&ada, &bob] {
        let inbox = upsert(
            &mut storage,
            account.id,
            &record("INBOX", MailboxRole::Inbox),
        );
        let messages = storage
            .insert_messages(inbox.mailbox.id, vec![message(1, 10), message(2, 20)])
            .unwrap();
        storage
            .set_message_body(messages[0].id, b"raw".to_vec(), "preview".to_owned())
            .unwrap();
    }
    assert_eq!(count(&path, "messages"), 4);
    assert_eq!(count(&path, "message_bodies"), 2);

    assert!(storage.delete_account(ada.id).unwrap());
    assert_eq!(count(&path, "mailboxes"), 1);
    assert_eq!(count(&path, "messages"), 2);
    assert_eq!(count(&path, "message_bodies"), 1);
    assert!(storage.mailboxes(Some(ada.id)).unwrap().is_empty());
    assert_eq!(storage.mailboxes(Some(bob.id)).unwrap().len(), 1);
}

#[test]
fn replacing_mailboxes_inserts_updates_and_deletes_with_the_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let account = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let other = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();

    let first = storage
        .replace_mailboxes(
            account.id,
            &[
                record("INBOX", MailboxRole::Inbox),
                record("Old", MailboxRole::Other),
            ],
        )
        .unwrap();
    assert!(first.changed);
    assert!(first.removed.is_empty());
    assert_eq!(
        first
            .stored
            .iter()
            .map(|stored| stored.remote.as_str())
            .collect::<Vec<_>>(),
        ["INBOX", "Old"]
    );
    let inbox = first.stored[0].mailbox.id;
    let old = first.stored[1].mailbox.id;
    for stored in &first.stored {
        assert_eq!(stored.uid_validity, None);
        assert_eq!(stored.status, None);
        assert_eq!((stored.mailbox.total, stored.mailbox.unread), (0, 0));
    }
    let theirs = upsert(&mut storage, other.id, &record("INBOX", MailboxRole::Inbox));
    assert_ne!(theirs.mailbox.id, inbox);
    let doomed = storage
        .insert_messages(old, vec![message(1, 10), message(2, 20)])
        .unwrap();
    let kept = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap();
    storage.set_mailbox_counts(inbox, 42, 7).unwrap();
    storage.reset_mailbox(inbox, 555).unwrap();
    storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap();

    // A rename and a role change keep identity, counts, validity, messages.
    let second = storage
        .replace_mailboxes(
            account.id,
            &[MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["Posteingang".to_owned(), "Wichtig".to_owned()],
                role: MailboxRole::Other,
            }],
        )
        .unwrap();
    assert!(second.changed);
    let mut removed = second.removed.clone();
    removed.sort();
    assert_eq!(removed, ids(&doomed));
    let renamed = &second.stored[0];
    assert_eq!(second.stored.len(), 1);
    assert_eq!(renamed.mailbox.id, inbox);
    assert_eq!(renamed.mailbox.path, ["Posteingang", "Wichtig"]);
    assert_eq!(renamed.mailbox.role, MailboxRole::Other);
    assert_eq!((renamed.mailbox.total, renamed.mailbox.unread), (42, 7));
    assert_eq!(renamed.uid_validity, Some(555));
    assert_eq!(storage.mailbox(inbox).unwrap().as_ref(), Some(renamed));
    assert_eq!(storage.mailbox(old).unwrap(), None);
    assert_eq!(
        storage.newest_refs(inbox, 10).unwrap().len(),
        1,
        "the renamed mailbox keeps its messages"
    );
    assert_ne!(storage.newest_refs(inbox, 10).unwrap()[0].id, kept[0].id);
    assert_eq!(count(&path, "messages"), 1);

    // The other account's mailboxes are untouched, same name or not.
    assert_eq!(storage.mailboxes(Some(other.id)).unwrap(), vec![theirs]);
    assert_eq!(storage.mailboxes(None).unwrap().len(), 2);

    // An empty listing deletes them all.
    let third = storage.replace_mailboxes(account.id, &[]).unwrap();
    assert!(third.changed && third.stored.is_empty());
    assert_eq!(third.removed.len(), 1);
    assert_eq!(storage.mailboxes(None).unwrap().len(), 1);
}

#[test]
fn replacing_mailboxes_with_what_is_stored_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, account, inbox) = with_inbox_on_disk(&dir);
    let listing = [
        record("INBOX", MailboxRole::Inbox),
        record("Sent", MailboxRole::Sent),
    ];
    assert!(
        storage
            .replace_mailboxes(account.id, &listing)
            .unwrap()
            .changed
    );

    let before = observer.version();
    let again = storage.replace_mailboxes(account.id, &listing).unwrap();
    assert!(!again.changed);
    assert!(again.removed.is_empty());
    assert_eq!(again.stored[0].mailbox.id, inbox);
    assert_eq!(observer.version(), before, "an unchanged listing wrote");

    // A server that lists a name twice still has one mailbox of it.
    let doubled = [listing[0].clone(), listing[1].clone(), listing[0].clone()];
    let replaced = storage.replace_mailboxes(account.id, &doubled).unwrap();
    assert_eq!(replaced.stored.len(), 2);
    assert!(!replaced.changed);
    assert_eq!(observer.version(), before);

    let mut moved = listing.clone();
    moved[1].role = MailboxRole::Archive;
    assert!(
        storage
            .replace_mailboxes(account.id, &moved)
            .unwrap()
            .changed
    );
    assert_ne!(observer.version(), before);
}

#[test]
fn mailboxes_list_by_account_then_id() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    let mut created = Vec::new();
    for (account, remote) in [
        (bob.id, "INBOX"),
        (ada.id, "INBOX"),
        (bob.id, "Sent"),
        (ada.id, "Sent"),
    ] {
        let role = if remote == "INBOX" {
            MailboxRole::Inbox
        } else {
            MailboxRole::Sent
        };
        created.push(upsert(&mut storage, account, &record(remote, role)).mailbox);
    }

    let listed: Vec<_> = storage
        .mailboxes(None)
        .unwrap()
        .into_iter()
        .map(|stored| (stored.mailbox.account, stored.mailbox.id))
        .collect();
    let mut expected: Vec<_> = created
        .iter()
        .map(|mailbox| (mailbox.account, mailbox.id))
        .collect();
    expected.sort();
    assert_eq!(listed, expected);
    assert_eq!(storage.mailboxes(Some(ada.id)).unwrap().len(), 2);
}

#[test]
fn counts_and_status_report_whether_they_changed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, _, inbox) = with_inbox_on_disk(&dir);

    assert!(storage.set_mailbox_counts(inbox, 10, 3).unwrap());
    let before = observer.version();
    assert!(!storage.set_mailbox_counts(inbox, 10, 3).unwrap());
    assert_eq!(observer.version(), before, "the same counts wrote");
    assert!(storage.set_mailbox_counts(inbox, 10, 4).unwrap());
    assert!(
        !storage
            .set_mailbox_counts(MailboxId::new(99), 1, 1)
            .unwrap()
    );

    let status = MailboxStatus {
        uid_validity: 7,
        uid_next: Some(11),
        exists: 10,
        unseen: 4,
        highest_mod_seq: Some(1_234),
    };
    // The status carries the counts, which already are those.
    assert!(storage.set_mailbox_status(inbox, &status).unwrap());
    let stored = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(stored.status, Some(status));
    assert_eq!((stored.mailbox.total, stored.mailbox.unread), (10, 4));

    let before = observer.version();
    assert!(!storage.set_mailbox_status(inbox, &status).unwrap());
    assert_eq!(observer.version(), before, "the same status wrote");

    // Each field alone makes a difference, absent ones included.
    for changed in [
        MailboxStatus {
            uid_validity: 8,
            ..status
        },
        MailboxStatus {
            uid_next: None,
            ..status
        },
        MailboxStatus {
            highest_mod_seq: None,
            ..status
        },
        MailboxStatus {
            exists: 11,
            ..status
        },
        MailboxStatus {
            unseen: 5,
            ..status
        },
    ] {
        assert!(storage.set_mailbox_status(inbox, &changed).unwrap());
        assert_eq!(
            storage.mailbox(inbox).unwrap().unwrap().status,
            Some(changed)
        );
        assert!(storage.set_mailbox_status(inbox, &status).unwrap());
    }
    assert!(
        !storage
            .set_mailbox_status(MailboxId::new(99), &status)
            .unwrap()
    );
    assert_eq!(storage.mailbox(MailboxId::new(99)).unwrap(), None);

    // Counts the engine works out do not disturb the status.
    assert!(storage.set_mailbox_counts(inbox, 9, 4).unwrap());
    let stored = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(stored.status, Some(status));
    assert_eq!(stored.mailbox.total, 9);
}

#[test]
fn inserting_messages_skips_known_uids_and_returns_the_new_ones_in_order() {
    let (mut storage, account, inbox) = with_inbox();
    let mut flagged = message(3, 30);
    flagged.flags = MessageFlags {
        seen: true,
        flagged: true,
        answered: false,
        draft: true,
    };
    flagged.from = None;
    flagged.to = Vec::new();

    let first = storage
        .insert_messages(inbox, vec![message(5, 50), flagged.clone()])
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].account, account.id);
    assert_eq!(first[0].mailbox, inbox);
    assert_eq!(first[0].subject, "Subject 5");
    assert_eq!(first[0].to.len(), 2);
    assert_eq!(first[0].preview, None);
    assert_eq!(first[1].flags, flagged.flags);
    assert_eq!(first[1].from, None);
    assert!(first[1].to.is_empty());

    let second = storage
        .insert_messages(
            inbox,
            vec![
                message(5, 51),
                message(7, 70),
                message(7, 71),
                message(4, 40),
            ],
        )
        .unwrap();
    assert_eq!(
        second
            .iter()
            .map(|m| m.subject.as_str())
            .collect::<Vec<_>>(),
        ["Subject 7", "Subject 4"]
    );

    // Skipped messages are left exactly as they were.
    let refs = storage.newest_refs(inbox, 100).unwrap();
    assert_eq!(refs.iter().map(|r| r.uid).collect::<Vec<_>>(), [3, 4, 5, 7]);
    assert_eq!(refs[2].id, first[0].id);
    assert_eq!(refs[1].flags, MessageFlags::default());
    assert!(refs.iter().all(|r| !r.dirty));
    let stored = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(
        stored.iter().find(|m| m.id == first[0].id).unwrap().date,
        50
    );
    assert_eq!(
        stored.iter().find(|m| m.id == first[1].id).unwrap(),
        &first[1]
    );

    assert!(
        storage
            .insert_messages(inbox, Vec::new())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn inserting_a_large_batch_stores_every_message_once() {
    let (mut storage, _, inbox) = with_inbox();
    // More rows than one statement carries, with a known uid in the middle.
    storage
        .insert_messages(inbox, vec![message(450, 1)])
        .unwrap();
    let batch: Vec<NewMessage> = (1..=1_000)
        .map(|uid| message(uid, i64::from(uid)))
        .collect();

    let stored = storage.insert_messages(inbox, batch).unwrap();
    assert_eq!(stored.len(), 999);
    assert_eq!(
        stored.iter().map(|m| m.subject.clone()).collect::<Vec<_>>(),
        (1..=1_000)
            .filter(|uid| *uid != 450)
            .map(|uid| format!("Subject {uid}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(storage.newest_refs(inbox, 5_000).unwrap().len(), 1_000);
}

#[test]
fn inserting_into_a_missing_mailbox_fails() {
    let (mut storage, _, _) = with_inbox();
    let error = storage
        .insert_messages(MailboxId::new(99), vec![message(1, 10)])
        .unwrap_err();
    assert!(matches!(error, StorageError::Backend(_)));
}

#[test]
fn refs_come_newest_uids_first_picked_and_uid_ascending() {
    let (mut storage, _, inbox) = with_inbox();
    let other = {
        let account = storage.accounts().unwrap()[0].id;
        upsert(&mut storage, account, &record("Sent", MailboxRole::Sent))
            .mailbox
            .id
    };
    storage
        .insert_messages(
            inbox,
            [9, 2, 7, 4, 12, 5]
                .map(|uid| message(uid, 100 + i64::from(uid)))
                .to_vec(),
        )
        .unwrap();
    storage.insert_messages(other, vec![message(8, 1)]).unwrap();
    let dirty = storage.newest_refs(inbox, 100).unwrap()[1];
    storage.set_flags(&[(dirty.id, read())], true).unwrap();

    let uids = |refs: Vec<fluxmail_engine::MessageRef>| -> Vec<u32> {
        refs.iter().map(|r| r.uid).collect()
    };
    assert_eq!(uids(storage.newest_refs(inbox, 3).unwrap()), [7, 9, 12]);
    assert_eq!(
        uids(storage.newest_refs(inbox, 100).unwrap()),
        [2, 4, 5, 7, 9, 12]
    );
    assert!(storage.newest_refs(inbox, 0).unwrap().is_empty());
    assert!(
        storage
            .newest_refs(MailboxId::new(99), 3)
            .unwrap()
            .is_empty()
    );

    // Inclusive on both ends, and only that mailbox's.
    assert_eq!(uids(storage.refs_in(inbox, 4..=9).unwrap()), [4, 5, 7, 9]);
    assert_eq!(uids(storage.refs_in(inbox, 5..=5).unwrap()), [5]);
    assert!(storage.refs_in(inbox, 13..=u32::MAX).unwrap().is_empty());
    assert_eq!(uids(storage.refs_in(inbox, 0..=u32::MAX).unwrap()).len(), 6);

    let in_range = storage.refs_in(inbox, 2..=4).unwrap();
    assert_eq!(in_range[0].flags, MessageFlags::default());
    assert!(!in_range[0].dirty);
    assert_eq!(in_range[1].uid, 4);
    assert!(in_range[1].dirty);
    assert_eq!(in_range[1].flags, read());
}

#[test]
fn messages_page_newest_first_with_id_breaking_date_ties() {
    let (mut storage, account, inbox) = with_inbox();
    // Dates collide on purpose; ids follow insertion order.
    let stored = storage
        .insert_messages(
            inbox,
            vec![
                message(1, 100),
                message(2, 300),
                message(3, 300),
                message(4, 200),
                message(5, 300),
                message(6, 100),
            ],
        )
        .unwrap();
    let by_uid = |uid: usize| stored[uid - 1].id;
    let expected = vec![
        by_uid(5),
        by_uid(3),
        by_uid(2),
        by_uid(4),
        by_uid(6),
        by_uid(1),
    ];
    let scope = MessageScope::Mailbox(inbox);

    assert_eq!(ids(&storage.messages(scope, None, 100).unwrap()), expected);
    assert_eq!(
        ids(&storage.messages(scope, None, 2).unwrap()),
        expected[..2]
    );
    assert!(storage.messages(scope, None, 0).unwrap().is_empty());

    let mut paged = Vec::new();
    let mut before = None;
    loop {
        let page = storage.messages(scope, before, 4).unwrap();
        let Some(last) = page.last() else { break };
        before = Some(last.id);
        paged.extend(ids(&page));
    }
    assert_eq!(paged, expected);

    // Mid-tie cursor: only what sorts after it.
    assert_eq!(
        ids(&storage.messages(scope, Some(by_uid(3)), 100).unwrap()),
        expected[2..]
    );
    assert!(
        storage
            .messages(scope, Some(by_uid(1)), 100)
            .unwrap()
            .is_empty()
    );
    assert!(
        storage
            .messages(scope, Some(MessageId::new(9_999)), 100)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage.messages(scope, None, 1).unwrap()[0].account,
        account.id
    );
}

#[test]
fn a_role_scope_spans_accounts_and_ignores_other_roles() {
    let (mut storage, ada, ada_inbox) = with_inbox();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    let bob_inbox = upsert(&mut storage, bob.id, &record("INBOX", MailboxRole::Inbox))
        .mailbox
        .id;
    let bob_sent = upsert(
        &mut storage,
        bob.id,
        &record("Sent Items", MailboxRole::Sent),
    )
    .mailbox
    .id;
    let a = storage
        .insert_messages(ada_inbox, vec![message(1, 100), message(2, 400)])
        .unwrap();
    let b = storage
        .insert_messages(bob_inbox, vec![message(1, 300), message(2, 100)])
        .unwrap();
    let sent = storage
        .insert_messages(bob_sent, vec![message(1, 500)])
        .unwrap();

    let inboxes = storage
        .messages(MessageScope::Role(MailboxRole::Inbox), None, 10)
        .unwrap();
    assert_eq!(ids(&inboxes), [a[1].id, b[0].id, b[1].id, a[0].id]);
    assert_eq!(inboxes[0].account, ada.id);
    assert_eq!(inboxes[1].account, bob.id);

    let after_bobs_first = storage
        .messages(MessageScope::Role(MailboxRole::Inbox), Some(b[0].id), 1)
        .unwrap();
    assert_eq!(ids(&after_bobs_first), [b[1].id]);

    assert_eq!(
        ids(&storage
            .messages(MessageScope::Role(MailboxRole::Sent), None, 10)
            .unwrap()),
        [sent[0].id]
    );
    assert!(
        storage
            .messages(MessageScope::Role(MailboxRole::Trash), None, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn flag_changes_mark_messages_dirty_until_cleared() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    let inbox = upsert(&mut storage, ada.id, &record("INBOX", MailboxRole::Inbox))
        .mailbox
        .id;
    let sent = upsert(&mut storage, ada.id, &record("Sent", MailboxRole::Sent))
        .mailbox
        .id;
    let theirs = upsert(&mut storage, bob.id, &record("INBOX", MailboxRole::Inbox))
        .mailbox
        .id;
    let inbox_messages = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();
    let sent_messages = storage.insert_messages(sent, vec![message(1, 30)]).unwrap();
    let their_messages = storage
        .insert_messages(theirs, vec![message(1, 40)])
        .unwrap();
    assert!(storage.dirty_messages(ada.id).unwrap().is_empty());

    // Dirty in an order that differs from the expected listing.
    let updated = storage
        .set_flags(
            &[
                (sent_messages[0].id, read()),
                (inbox_messages[1].id, read()),
                (their_messages[0].id, read()),
            ],
            true,
        )
        .unwrap();
    assert_eq!(
        ids(&updated),
        [
            sent_messages[0].id,
            inbox_messages[1].id,
            their_messages[0].id
        ]
    );
    assert!(updated.iter().all(|summary| summary.flags == read()));
    assert_eq!(updated[0].subject, sent_messages[0].subject);

    let dirty = storage.dirty_messages(ada.id).unwrap();
    assert_eq!(
        dirty
            .iter()
            .map(|d| (d.id, d.mailbox, d.remote.as_str(), d.uid, d.flags))
            .collect::<Vec<_>>(),
        [
            (inbox_messages[1].id, inbox, "INBOX", 2, read()),
            (sent_messages[0].id, sent, "Sent", 1, read()),
        ]
    );
    let refs = storage.newest_refs(inbox, 10).unwrap();
    assert!(!refs[0].dirty);
    assert!(refs[1].dirty);
    assert_eq!(refs[1].flags, read());
    assert_eq!(storage.dirty_messages(bob.id).unwrap().len(), 1);

    // Clearing keeps the flags and drops the message from the dirty list.
    let cleared = storage
        .set_flags(&[(inbox_messages[1].id, read())], false)
        .unwrap();
    assert_eq!(cleared[0].flags, read());
    assert_eq!(storage.dirty_messages(ada.id).unwrap().len(), 1);
    assert!(!storage.newest_refs(inbox, 10).unwrap()[1].dirty);

    // Unknown ids are skipped, known ones answered in the order given.
    let mixed = storage
        .set_flags(
            &[
                (MessageId::new(9_999), read()),
                (inbox_messages[0].id, read()),
            ],
            true,
        )
        .unwrap();
    assert_eq!(ids(&mixed), [inbox_messages[0].id]);
    assert!(
        storage
            .set_flags(&[(MessageId::new(9_999), read())], true)
            .unwrap()
            .is_empty()
    );
    assert!(storage.set_flags(&[], true).unwrap().is_empty());
}

#[test]
fn a_message_listed_twice_in_a_flag_change_is_answered_twice() {
    let (mut storage, _, inbox) = with_inbox();
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();

    let answered = storage
        .set_flags(
            &[
                (stored[0].id, read()),
                (stored[1].id, read()),
                (stored[0].id, MessageFlags::default()),
            ],
            true,
        )
        .unwrap();
    assert_eq!(ids(&answered), [stored[0].id, stored[1].id, stored[0].id]);
    // The last of the duplicate changes is the one that stays.
    assert_eq!(answered[0], answered[2]);
    assert_eq!(answered[2].flags, MessageFlags::default());
}

#[test]
fn setting_flags_a_message_already_has_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, _, inbox) = with_inbox_on_disk(&dir);
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();
    let changes = [(stored[0].id, read()), (stored[1].id, read())];
    storage.set_flags(&changes, false).unwrap();

    let before = observer.version();
    let again = storage.set_flags(&changes, false).unwrap();
    assert_eq!(again.len(), 2, "unchanged messages are still answered");
    assert_eq!(observer.version(), before);

    // Only the dirty mark differs: that is a change.
    storage.set_flags(&changes, true).unwrap();
    assert_ne!(observer.version(), before);
}

#[test]
fn a_large_flag_batch_is_answered_whole() {
    let (mut storage, _, inbox) = with_inbox();
    let stored = storage
        .insert_messages(inbox, (1..=1_000).map(|uid| message(uid, 1)).collect())
        .unwrap();
    let changes: Vec<_> = stored.iter().map(|m| (m.id, read())).collect();

    let updated = storage.set_flags(&changes, true).unwrap();
    assert_eq!(ids(&updated), ids(&stored));
    assert!(updated.iter().all(|m| m.flags == read()));
    assert_eq!(
        storage
            .dirty_messages(storage.accounts().unwrap()[0].id)
            .unwrap()
            .len(),
        1_000
    );
}

#[test]
fn clearing_dirty_marks_keeps_messages_changed_since_they_were_sent() {
    let (mut storage, account, inbox) = with_inbox();
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20), message(3, 30)])
        .unwrap();
    let id = |uid: usize| stored[uid - 1].id;
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    storage
        .set_flags(&[(id(1), read()), (id(2), read()), (id(3), read())], true)
        .unwrap();
    // Message 2 changes again while its first change is in flight.
    storage.set_flags(&[(id(2), starred)], true).unwrap();

    storage
        .clear_dirty(&[
            (id(1), read()),
            (id(2), read()),
            (id(3), starred),
            (MessageId::new(9_999), read()),
        ])
        .unwrap();
    let left = storage.dirty_messages(account.id).unwrap();
    assert_eq!(
        left.iter().map(|d| (d.id, d.flags)).collect::<Vec<_>>(),
        [(id(2), starred), (id(3), read())],
        "message 1 was sent as stored; 2 changed since; 3 was sent other flags"
    );

    storage.clear_dirty(&[]).unwrap();
    storage
        .clear_dirty(&[(id(2), starred), (id(3), read())])
        .unwrap();
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
    // The flags themselves stay.
    assert_eq!(storage.newest_refs(inbox, 10).unwrap()[1].flags, starred);
}

#[test]
fn resetting_a_mailbox_deletes_its_messages_and_records_the_validity() {
    let (mut storage, account, inbox) = with_inbox();
    let sent = upsert(&mut storage, account.id, &record("Sent", MailboxRole::Sent))
        .mailbox
        .id;
    let doomed = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20), message(3, 30)])
        .unwrap();
    let kept = storage.insert_messages(sent, vec![message(1, 10)]).unwrap();
    storage
        .set_flags(&[(doomed[0].id, MessageFlags::default())], true)
        .unwrap();
    let status = MailboxStatus {
        uid_validity: 6,
        uid_next: Some(4),
        exists: 3,
        unseen: 3,
        highest_mod_seq: Some(9),
    };
    storage.set_mailbox_status(inbox, &status).unwrap();

    let mut deleted = storage.reset_mailbox(inbox, 7).unwrap();
    deleted.sort();
    assert_eq!(deleted, ids(&doomed));
    assert!(storage.newest_refs(inbox, 10).unwrap().is_empty());
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
    assert_eq!(storage.newest_refs(sent, 10).unwrap()[0].id, kept[0].id);
    let stored = storage.mailboxes(Some(account.id)).unwrap();
    assert_eq!(stored[0].uid_validity, Some(7));
    assert_eq!(stored[0].status, None, "the old numbering's status is void");
    assert_eq!(stored[1].uid_validity, None);

    // Renumbered messages are new messages.
    let again = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap();
    assert!(doomed.iter().all(|m| m.id != again[0].id));
    assert!(storage.reset_mailbox(inbox, 8).unwrap().len() == 1);
    assert!(storage.reset_mailbox(inbox, 9).unwrap().is_empty());
    assert_eq!(
        storage.mailbox(inbox).unwrap().unwrap().uid_validity,
        Some(9)
    );
    assert!(
        storage
            .reset_mailbox(MailboxId::new(99), 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_mod_seq_beyond_what_the_database_holds_fails_the_status_write() {
    let (mut storage, _, inbox) = with_inbox();
    let status = MailboxStatus {
        uid_validity: 7,
        uid_next: Some(11),
        exists: 10,
        unseen: 4,
        highest_mod_seq: Some(u64::try_from(i64::MAX).unwrap() + 1),
    };
    assert!(matches!(
        storage.set_mailbox_status(inbox, &status),
        Err(StorageError::Backend(_))
    ));
    let stored = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(stored.status, None, "the failed write stored nothing");

    let largest = MailboxStatus {
        highest_mod_seq: Some(u64::try_from(i64::MAX).unwrap()),
        ..status
    };
    assert!(storage.set_mailbox_status(inbox, &largest).unwrap());
    assert_eq!(
        storage.mailbox(inbox).unwrap().unwrap().status,
        Some(largest)
    );
}

#[test]
fn resetting_a_mailbox_deletes_the_bodies_of_its_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (mut storage, _, _, inbox) = with_inbox_on_disk(&dir);
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();
    for message in &stored {
        storage
            .set_message_body(message.id, b"raw".to_vec(), "raw".to_owned())
            .unwrap();
    }
    assert_eq!(count(&path, "message_bodies"), 2);

    assert_eq!(storage.reset_mailbox(inbox, 7).unwrap().len(), 2);
    assert_eq!(count(&path, "message_bodies"), 0);
    assert_eq!(storage.message_body(stored[0].id).unwrap(), None);
}

#[test]
fn message_location_names_the_server_side_address_and_flags() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = upsert(
        &mut storage,
        account.id,
        &MailboxRecord {
            remote: "Arch&AOQ-".to_owned(),
            path: vec!["Archä".to_owned()],
            role: MailboxRole::Archive,
        },
    )
    .mailbox
    .id;
    let in_inbox = storage
        .insert_messages(inbox, vec![message(9, 10)])
        .unwrap();
    let in_archive = storage
        .insert_messages(archive, vec![message(4, 10)])
        .unwrap();
    storage
        .set_flags(&[(in_archive[0].id, read())], true)
        .unwrap();

    let location = storage.message_location(in_archive[0].id).unwrap().unwrap();
    assert_eq!(location.account, account.id);
    assert_eq!(location.mailbox, archive);
    assert_eq!(location.remote, "Arch&AOQ-");
    assert_eq!(location.uid, 4);
    assert_eq!(location.flags, read());
    let other = storage.message_location(in_inbox[0].id).unwrap().unwrap();
    assert_eq!(other.uid, 9);
    assert_eq!(other.flags, MessageFlags::default());
    assert_eq!(
        storage.message_location(MessageId::new(9_999)).unwrap(),
        None
    );
}

#[test]
fn bodies_and_previews_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let account = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let inbox = upsert(
        &mut storage,
        account.id,
        &record("INBOX", MailboxRole::Inbox),
    )
    .mailbox
    .id;
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();
    assert_eq!(storage.message_body(stored[0].id).unwrap(), None);

    let raw = b"Subject: hi\r\n\r\nbody \xff\x00 bytes".to_vec();
    let updated = storage
        .set_message_body(stored[0].id, raw.clone(), "body bytes".to_owned())
        .unwrap()
        .unwrap();
    assert_eq!(updated.preview.as_deref(), Some("body bytes"));
    assert_eq!(updated.subject, stored[0].subject);
    assert_eq!(
        storage.message_body(stored[0].id).unwrap(),
        Some(raw.clone())
    );
    assert_eq!(storage.message_body(stored[1].id).unwrap(), None);

    // The preview shows in lists; an empty body is still a body.
    let listed = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(listed[1].preview.as_deref(), Some("body bytes"));
    assert_eq!(listed[0].preview, None);
    storage
        .set_message_body(stored[1].id, Vec::new(), String::new())
        .unwrap();
    assert_eq!(
        storage.message_body(stored[1].id).unwrap(),
        Some(Vec::new())
    );

    // Fetching a body again replaces it.
    storage
        .set_message_body(stored[0].id, b"second".to_vec(), "second".to_owned())
        .unwrap();
    assert_eq!(
        storage.message_body(stored[0].id).unwrap(),
        Some(b"second".to_vec())
    );
    assert_eq!(count(&path, "message_bodies"), 2);
    storage
        .set_message_body(stored[0].id, raw.clone(), "body bytes".to_owned())
        .unwrap();

    drop(storage);
    let storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.message_body(stored[0].id).unwrap(), Some(raw));

    assert_eq!(storage.message_body(MessageId::new(9_999)).unwrap(), None);
    let mut storage = storage;
    assert_eq!(
        storage
            .set_message_body(MessageId::new(9_999), b"x".to_vec(), "x".to_owned())
            .unwrap(),
        None
    );
    assert_eq!(count(&path, "message_bodies"), 2);
}

#[test]
fn deleting_messages_ignores_unknown_ids_and_deletes_their_bodies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (mut storage, _, _, inbox) = with_inbox_on_disk(&dir);
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20), message(3, 30)])
        .unwrap();
    storage
        .set_message_body(stored[0].id, b"raw".to_vec(), "raw".to_owned())
        .unwrap();

    storage
        .delete_messages(&[stored[0].id, MessageId::new(9_999), stored[2].id])
        .unwrap();
    storage.delete_messages(&[]).unwrap();

    let refs = storage.newest_refs(inbox, 10).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].id, stored[1].id);
    assert_eq!(count(&path, "message_bodies"), 0);
}

#[test]
fn a_storage_works_from_any_thread_and_releases_its_file_when_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();

    let storage = std::thread::spawn(move || {
        let mut storage = storage;
        storage
            .insert_account(&new_account("Bob", "bob@example.com"))
            .unwrap();
        storage
    })
    .join()
    .unwrap();
    assert_eq!(storage.accounts().unwrap().len(), 2);

    drop(storage);
    // A closed database leaves no write-ahead log behind to recover.
    assert!(!dir.path().join("fluxmail.sqlite-wal").exists());
    assert_eq!(
        SqliteStorage::open(&path)
            .unwrap()
            .accounts()
            .unwrap()
            .len(),
        2
    );
}

struct MemorySecrets(Mutex<HashMap<AccountId, String>>);

impl Secrets for MemorySecrets {
    fn password(&self, account: AccountId) -> Result<Option<String>, SecretsError> {
        Ok(self.0.lock().unwrap().get(&account).cloned())
    }

    fn set_password(&self, account: AccountId, password: &str) -> Result<(), SecretsError> {
        self.0.lock().unwrap().insert(account, password.to_owned());
        Ok(())
    }

    fn delete_password(&self, account: AccountId) -> Result<(), SecretsError> {
        self.0.lock().unwrap().remove(&account);
        Ok(())
    }
}

struct Offline;

impl Connector for Offline {
    fn connect(
        &self,
        _server: &Endpoint,
        _username: &str,
        _password: &str,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        Err(RemoteError::new(RemoteErrorKind::Unreachable, "offline"))
    }
}

struct NoDiscovery;

impl Discovery for NoDiscovery {
    fn discover(&self, _address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError> {
        Ok(None)
    }
}

#[test]
fn engine_over_sqlite_applies_commands_and_publishes_events() {
    let engine = Engine::new(
        Services {
            storage: Box::new(SqliteStorage::open_in_memory().unwrap()),
            secrets: Box::new(MemorySecrets(Mutex::new(HashMap::new()))),
            connector: Box::new(Offline),
            discovery: Box::new(NoDiscovery),
        },
        EngineOptions::default(),
    );
    let events = engine.subscribe();

    engine
        .execute(Command::AddAccount(new_account(" Ada ", "ada@example.com")))
        .unwrap();
    let Response::Accounts(accounts) = engine.query(Query::Accounts).unwrap() else {
        panic!("Query::Accounts answers Response::Accounts");
    };
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].display_name, "Ada");
    assert_eq!(
        events.try_recv().unwrap(),
        Event::AccountAdded(accounts[0].clone())
    );

    let duplicate = engine
        .execute(Command::AddAccount(new_account("", "Ada@Example.com")))
        .unwrap_err();
    assert_eq!(Failure::from(duplicate).kind, FailureKind::Conflict);

    let id = accounts[0].id;
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(events.try_recv().unwrap(), Event::AccountRemoved { id });
    assert!(events.try_recv().is_err());
}
