// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use fluxmail_engine as engine;
use fluxmail_engine::{
    AttachmentListing, AutocryptPeer, BodyState, BookState, ContactLink, ContactState, DsnNotify,
    DsnRequest, DsnReturn, Engine, EngineOptions, Envelope, InvitationAttendee, InvitationRecord,
    MailboxAccess, MailboxRecord, MailboxStatus, MailboxUpdate, MaildropRename, MessageText,
    NewKey, NewMessage, NewOp, NewOutbox, OpId, OpKind, OutboxPhase, QueueImport, Relocation,
    Schedule, SecretSlot, Secrets, SecretsError, Services, Storage, StorageError,
    StoredAddressBook, StoredContact, StoredMailbox, StoredPart, SystemClock, ThreadLinks,
};
use fluxmail_proto::{
    Account, AccountId, Auth, CardDavSettings, CertificateInfo, CertificatePin, Command, ComposeId,
    Contact, ContactEmail, ContactFields, ContactId, ContactSource, Correspondent, CryptoScheme,
    EmailAddress, Endpoint, Event, Failure, FailureKind, GmailView, IdentityFields, IdentityId,
    ImapSettings, InvitationResponse, KeyId, KeyOrigin, KeyVerification, KeywordHue, MailCategory,
    MailView, MailboxId, MailboxRights, MailboxRole, MessageFlags, MessageId, MessageScope,
    NewAccount, OutboxId, OutboxKind, OutboxState, PartId, Participant, ParticipantRole,
    ParticipationStatus, Priority, Proxy, ProxyKind, Query, ReplyReminder, Response,
    RetentionAction, RetentionPolicy, SavedSearch, SavedSearchId, Scheduled, Screening, Search,
    SearchCriteria, SearchScope, Security, SendUndo, SenderDecision, SenderGroupCursor,
    SenderGrouping, ServerSettings, TagId, Template, TemplateDraft, TemplateId, ThreadId,
    TrustedCertificate, UnsubscribeHint,
};
use fluxmail_proto::{CorrespondenceCursor, ScopePick};
use fluxmail_store_sqlite::{OpenError, SchemaMode, SqliteStorage};
use rusqlite::Connection;

// Share the engine unit tests' adapters for unexpected service calls.
#[path = "../../fluxmail-engine/src/testing/unused.rs"]
mod unused;

#[path = "storage/attachment_usage.rs"]
mod attachment_usage;

#[path = "storage/calendar_parking.rs"]
mod calendar_parking;

// What the engine's in-memory storage does with a deleted account and with
// marks, this one does too.
#[path = "../../fluxmail-engine/src/testing/account_semantics.rs"]
mod account_semantics;
#[path = "../../fluxmail-engine/src/testing/mark_semantics.rs"]
mod mark_semantics;

use unused::UnusedService;

/// The storage [`account_semantics`] and [`mark_semantics`] test.
fn empty_storage() -> impl Storage {
    SqliteStorage::open_in_memory().unwrap()
}

fn new_account(display_name: &str, address: &str) -> NewAccount {
    NewAccount {
        display_name: display_name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
    }
}

fn settings(host: &str, incoming: Security, outgoing: Security) -> ServerSettings {
    ServerSettings::Imap(ImapSettings {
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
        auth: Auth::Password,
        sieve: None,
    })
}

fn record(remote: &str, role: MailboxRole) -> MailboxRecord {
    MailboxRecord {
        remote: remote.to_owned(),
        path: vec![remote.to_owned()],
        role,
        subscribed: true,
        selectable: true,
        parent_remote: None,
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
            subscribed: stored.mailbox.subscribed,
            selectable: stored.mailbox.selectable,
            parent_remote: stored.parent_remote,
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
        ..NewMessage::default()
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

#[test]
fn contact_scan_reads_mail_in_id_order_after_the_cursor() {
    let (mut storage, account, inbox) = with_inbox();
    let folder = |storage: &mut SqliteStorage, remote: &str, role| {
        upsert(storage, account.id, &record(remote, role))
            .mailbox
            .id
    };
    let sent = folder(&mut storage, "Sent", MailboxRole::Sent);
    let junk = folder(&mut storage, "Junk", MailboxRole::Junk);
    let trash = folder(&mut storage, "Trash", MailboxRole::Trash);
    let drafts = folder(&mut storage, "Drafts", MailboxRole::Drafts);
    let scheduled = folder(&mut storage, "Scheduled", MailboxRole::Scheduled);
    let memos = folder(&mut storage, "Memos", MailboxRole::Memos);

    let mut drafted = message(3, 3);
    drafted.flags.draft = true;
    let added = storage
        .insert_messages(
            inbox,
            vec![message(1, 1), message(2, 2), drafted, message(4, 4)],
        )
        .unwrap()
        .added;
    let [first, second, _, fourth] = added.as_slice() else {
        panic!("unexpected inserted messages");
    };
    let sent_message = storage
        .insert_messages(sent, vec![message(5, 5)])
        .unwrap()
        .added[0]
        .clone();
    let _ = storage.insert_messages(junk, vec![message(6, 6)]).unwrap();
    let _ = storage.insert_messages(trash, vec![message(7, 7)]).unwrap();
    let _ = storage
        .insert_messages(drafts, vec![message(8, 8)])
        .unwrap();
    let _ = storage
        .insert_messages(scheduled, vec![message(9, 9)])
        .unwrap();
    let _ = storage
        .insert_messages(memos, vec![message(10, 10)])
        .unwrap();

    assert_eq!(
        ids(&storage
            .contact_mail(account.id, MessageId::new(0), 2)
            .unwrap()),
        [first.id, second.id]
    );
    assert_eq!(
        ids(&storage.contact_mail(account.id, second.id, 2).unwrap()),
        [fourth.id, sent_message.id]
    );
    assert!(
        storage
            .contact_mail(account.id, sent_message.id, 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        storage
            .contact_mail(account.id, MessageId::new(0), 0)
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        storage.contact_scan_cursor(account.id).unwrap(),
        MessageId::new(0)
    );
    storage
        .set_contact_scan_cursor(account.id, second.id)
        .unwrap();
    assert_eq!(storage.contact_scan_cursor(account.id).unwrap(), second.id);
    storage
        .set_contact_scan_cursor(account.id, sent_message.id)
        .unwrap();
    assert_eq!(
        storage.contact_scan_cursor(account.id).unwrap(),
        sent_message.id
    );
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
    // Every step after the first ran; how many there are changes with the schema.
    assert!(version > 1, "{version}");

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
        .execute(
            "UPDATE accounts SET settings = json_set(settings, '$.data.incoming.security', 'opportunistic')",
            [],
        )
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
    let (updated, identity) = storage
        .set_account_settings(ada.id, &first)
        .unwrap()
        .unwrap();
    assert_eq!(updated.settings, Some(first.clone()));
    assert_eq!(updated.id, ada.id);
    assert_eq!(updated.display_name, "Ada");
    let identity = identity.unwrap();
    assert_eq!(identity.account, ada.id);
    assert_eq!(identity.address, ada.address);
    assert!(identity.is_default);

    let second = settings("example.org", Security::StartTls, Security::Tls);
    let (_, new_identity) = storage
        .set_account_settings(ada.id, &second)
        .unwrap()
        .unwrap();
    assert_eq!(new_identity, None);
    assert_eq!(storage.identities(Some(ada.id)).unwrap(), [identity]);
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
fn rejecting_an_initial_identity_rolls_back_the_account_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_initial_identity BEFORE INSERT ON identities
             BEGIN SELECT RAISE(ABORT, 'identity write failed'); END;",
        )
        .unwrap();
    let ada = new_account("Ada", "ada@example.com");

    assert!(matches!(
        storage.insert_account_with_identity(&ada),
        Err(StorageError::Backend(_))
    ));
    assert!(storage.accounts().unwrap().is_empty());

    let bare = storage.insert_account(&ada).unwrap();
    let settings = settings("example.com", Security::Tls, Security::Tls);
    assert!(matches!(
        storage.set_account_settings(bare.id, &settings),
        Err(StorageError::Backend(_))
    ));
    assert_eq!(storage.account(bare.id).unwrap(), Some(bare));
    assert!(storage.identities(None).unwrap().is_empty());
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
            .unwrap()
            .added;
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
        .unwrap()
        .added;
    let kept = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added;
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
                subscribed: true,
                selectable: true,
                parent_remote: None,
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
fn a_deleted_mailbox_is_stored_again_under_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let owner = store
        .insert_account(&new_account("", "owner@example.com"))
        .unwrap()
        .id;
    let other = store
        .insert_account(&new_account("", "other@example.com"))
        .unwrap()
        .id;
    let record = |remote: &str| record(remote, MailboxRole::Other);
    let old = store.insert_mailbox(owner, &record("Old")).unwrap();
    let id = old.mailbox.id;
    let last = store.insert_mailbox(owner, &record("Last")).unwrap();
    store.set_mailbox_counts(id, 4, 2).unwrap();

    // Its id is taken, then its name.
    assert!(
        !store
            .restore_mailbox(id, owner, &record("New"), Some(7))
            .unwrap()
    );
    store.delete_mailbox(id).unwrap();
    assert!(
        !store
            .restore_mailbox(id, owner, &record("Last"), Some(7))
            .unwrap()
    );
    assert_eq!(
        store.mailboxes(Some(owner)).unwrap(),
        std::slice::from_ref(&last)
    );

    // Another account may have the name.
    store.insert_mailbox(other, &record("Old")).unwrap();
    assert!(
        store
            .restore_mailbox(id, owner, &record("Old"), Some(7))
            .unwrap()
    );
    let restored = fluxmail_engine::StoredMailbox {
        uid_validity: Some(7),
        ..old
    };
    assert_eq!(store.mailboxes(Some(owner)).unwrap(), [restored, last]);
    let next = store.insert_mailbox(owner, &record("Next")).unwrap();
    assert!(next.mailbox.id > id);
    assert!(
        store
            .restore_mailbox(
                fluxmail_proto::MailboxId::new(99),
                fluxmail_proto::AccountId::new(99),
                &record("Old"),
                None
            )
            .is_err()
    );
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
        size: Some(4_096),
    };
    // The status carries the counts, which already are those.
    assert!(storage.set_mailbox_status(inbox, &status).unwrap());
    let stored = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(stored.status, Some(status));
    assert_eq!((stored.mailbox.total, stored.mailbox.unread), (10, 4));
    assert_eq!(stored.mailbox.size, Some(4_096));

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
            size: None,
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
        forwarded: false,
    };
    flagged.from = None;
    flagged.to = Vec::new();

    let first = storage
        .insert_messages(inbox, vec![message(5, 50), flagged.clone()])
        .unwrap()
        .added;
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
        .unwrap()
        .added;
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
            .added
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

    let stored = storage.insert_messages(inbox, batch).unwrap().added;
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
    let dirty = storage.newest_refs(inbox, 100).unwrap().remove(1);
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
        .unwrap()
        .added;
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
        .unwrap()
        .added;
    let b = storage
        .insert_messages(bob_inbox, vec![message(1, 300), message(2, 100)])
        .unwrap()
        .added;
    let sent = storage
        .insert_messages(bob_sent, vec![message(1, 500)])
        .unwrap()
        .added;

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
        .unwrap()
        .added;
    let sent_messages = storage
        .insert_messages(sent, vec![message(1, 30)])
        .unwrap()
        .added;
    let their_messages = storage
        .insert_messages(theirs, vec![message(1, 40)])
        .unwrap()
        .added;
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

    // Changing the flag back leaves the server nothing to be told.
    let cleared = storage
        .set_flags(&[(inbox_messages[1].id, MessageFlags::default())], true)
        .unwrap();
    assert_eq!(cleared[0].flags, MessageFlags::default());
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
        .unwrap()
        .added;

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
        .unwrap()
        .added;
    let changes = [(stored[0].id, read()), (stored[1].id, read())];
    storage.set_flags(&changes, false).unwrap();

    let before = observer.version();
    for dirty in [false, true] {
        let again = storage.set_flags(&changes, dirty).unwrap();
        assert_eq!(again.len(), 2, "unchanged messages are still answered");
    }
    assert_eq!(observer.version(), before);
}

#[test]
fn a_large_flag_batch_is_answered_whole() {
    let (mut storage, _, inbox) = with_inbox();
    let stored = storage
        .insert_messages(inbox, (1..=1_000).map(|uid| message(uid, 1)).collect())
        .unwrap()
        .added;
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
        .unwrap()
        .added;
    let id = |uid: usize| stored[uid - 1].id;
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let both = MessageFlags {
        seen: true,
        ..starred
    };
    storage
        .set_flags(&[(id(1), seen), (id(2), seen), (id(3), seen)], true)
        .unwrap();
    let sent = storage.dirty_messages(account.id).unwrap();
    assert_eq!(sent.len(), 3);
    // While these are in flight message 2 is starred instead, and message 3
    // goes back to unread.
    storage
        .set_flags(&[(id(2), starred), (id(3), MessageFlags::default())], true)
        .unwrap();
    storage.delete_messages(&[id(1)]).unwrap();

    storage.clear_dirty(&sent).unwrap();
    let left = storage.dirty_messages(account.id).unwrap();
    assert_eq!(
        left.iter()
            .map(|d| (d.id, d.flags, d.edits.flags))
            .collect::<Vec<_>>(),
        [
            (id(2), starred, both),
            (id(3), MessageFlags::default(), seen)
        ],
        "both were sent as read, so unread is what the server has to learn"
    );

    storage.clear_dirty(&[]).unwrap();
    storage.clear_dirty(&left).unwrap();
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
    // The flags themselves stay.
    assert_eq!(storage.newest_refs(inbox, 10).unwrap()[0].flags, starred);
}

#[test]
fn the_servers_flags_are_merged_around_local_edits() {
    let (mut storage, account, inbox) = with_inbox();
    let stored = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap()
        .added;
    let (edited, clean) = (stored[0].id, stored[1].id);
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    storage.set_flags(&[(edited, starred)], true).unwrap();
    storage
        .set_keywords(&[(edited, strings(&["mine"]))], true)
        .unwrap();

    let server = [
        (edited, seen, strings(&["theirs"])),
        (clean, seen, strings(&["theirs"])),
        (MessageId::new(9_999), seen, Vec::new()),
    ];
    let merged = storage.merge_flags(&server).unwrap();

    assert_eq!(ids(&merged), [edited, clean]);
    assert!(merged[0].flags.seen && merged[0].flags.flagged);
    assert_eq!(merged[0].keywords, ["mine", "theirs"]);
    assert_eq!((merged[1].flags, &merged[1].keywords), (seen, &server[1].2));
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].edits.flags, starred);
    assert_eq!(dirty[0].edits.added, ["mine"]);
    // Nothing new: nothing is reported again.
    assert!(storage.merge_flags(&server).unwrap().is_empty());
    assert_eq!(storage.dirty_messages(account.id).unwrap(), dirty);
    // The server has the edits by now.
    let both = MessageFlags {
        seen: true,
        ..starred
    };
    let caught_up = [(edited, both, strings(&["mine", "theirs"]))];
    assert!(storage.merge_flags(&caught_up).unwrap().is_empty());
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
}

#[test]
fn keywords_removed_one_after_the_other_all_wait_to_be_sent() {
    let (mut storage, account, inbox) = with_inbox();
    let id = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    storage
        .set_keywords(&[(id, strings(&["a", "b"]))], false)
        .unwrap();
    let edits = |storage: &mut SqliteStorage, keywords: &[&str]| {
        storage
            .set_keywords(&[(id, strings(keywords))], true)
            .unwrap();
        storage
            .dirty_messages(account.id)
            .unwrap()
            .pop()
            .map(|dirty| (dirty.edits.added, dirty.edits.removed))
    };

    assert_eq!(edits(&mut storage, &["b"]), Some((vec![], strings(&["a"]))));
    assert_eq!(
        edits(&mut storage, &[]),
        Some((vec![], strings(&["a", "b"])))
    );
    assert_eq!(
        edits(&mut storage, &["c"]),
        Some((strings(&["c"]), strings(&["a", "b"])))
    );
    assert_eq!(edits(&mut storage, &["a", "b"]), None);
}

#[test]
fn renaming_a_keyword_renames_it_in_unsent_edits_too() {
    let (mut storage, account, inbox) = with_inbox();
    let id = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    storage
        .set_keywords(&[(id, strings(&["Old", "kept"]))], true)
        .unwrap();

    let renamed = storage
        .rename_keywords(account.id, &[("old".to_owned(), "New".to_owned())])
        .unwrap();

    assert_eq!(renamed[0].keywords, ["New", "kept"]);
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert_eq!(dirty[0].edits.added, ["New", "kept"]);
}

#[test]
fn resetting_a_mailbox_deletes_its_messages_and_records_the_validity() {
    let (mut storage, account, inbox) = with_inbox();
    let sent = upsert(&mut storage, account.id, &record("Sent", MailboxRole::Sent))
        .mailbox
        .id;
    let doomed = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20), message(3, 30)])
        .unwrap()
        .added;
    let kept = storage
        .insert_messages(sent, vec![message(1, 10)])
        .unwrap()
        .added;
    storage
        .set_flags(&[(doomed[0].id, MessageFlags::default())], true)
        .unwrap();
    let status = MailboxStatus {
        uid_validity: 6,
        uid_next: Some(4),
        exists: 3,
        unseen: 3,
        highest_mod_seq: Some(9),
        size: None,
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
        .unwrap()
        .added;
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
        size: None,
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
        .unwrap()
        .added;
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
            subscribed: true,
            selectable: true,
            parent_remote: None,
        },
    )
    .mailbox
    .id;
    assert!(
        storage
            .initialize_mailbox_uid_validity(archive, 77)
            .unwrap()
    );
    let in_inbox = storage
        .insert_messages(inbox, vec![message(9, 10)])
        .unwrap()
        .added;
    let in_archive = storage
        .insert_messages(archive, vec![message(4, 10)])
        .unwrap()
        .added;
    storage
        .set_flags(&[(in_archive[0].id, read())], true)
        .unwrap();

    let location = storage.message_location(in_archive[0].id).unwrap().unwrap();
    assert_eq!(location.account, account.id);
    assert_eq!(location.mailbox, archive);
    assert_eq!(location.remote, "Arch&AOQ-");
    assert_eq!(location.uid, 4);
    assert_eq!(location.uid_validity, Some(77));
    assert_eq!(location.flags, read());
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert!(location.edits.flags.seen);
    assert_eq!(location.edits, dirty[0].edits);
    let other = storage.message_location(in_inbox[0].id).unwrap().unwrap();
    assert_eq!(other.edits, engine::FlagEdits::default());
    assert_eq!(other.uid, 9);
    assert_eq!(other.uid_validity, None);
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
        .unwrap()
        .added;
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
        .unwrap()
        .added;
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
fn opening_a_database_while_its_last_storage_closes_does_not_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    drop(SqliteStorage::open(&path).unwrap());
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // SQLite up to 3.51.1 takes its two file-lock mutexes in opposite orders
    // here and in the close below, hanging both threads for good.
    let opener = std::thread::spawn({
        let (path, closed) = (path.clone(), closed.clone());
        move || {
            while !closed.load(std::sync::atomic::Ordering::Relaxed) {
                drop(Connection::open(&path).unwrap());
            }
        }
    });
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..500 {
            drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());
        }
        done.send(()).unwrap();
    });

    finished
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("opening and closing the database deadlocked");
    closed.store(true, std::sync::atomic::Ordering::Relaxed);
    opener.join().unwrap();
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

struct MemorySecrets(Mutex<HashMap<SecretSlot, String>>);

impl Secrets for MemorySecrets {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        Ok(self.0.lock().unwrap().get(&slot).cloned())
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        self.0.lock().unwrap().insert(slot, value.to_owned());
        Ok(())
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        self.0.lock().unwrap().remove(&slot);
        Ok(())
    }
}

fn engine_with_storage(storage: SqliteStorage) -> Engine {
    Engine::new(
        Services {
            storage: Box::new(storage),
            secrets: Box::new(MemorySecrets(Mutex::new(HashMap::new()))),
            connector: Box::new(UnusedService),
            discovery: Box::new(UnusedService),
            clock: Box::new(SystemClock),
            pop3: Box::new(UnusedService),
            jmap: Box::new(UnusedService),
            graph: Box::new(UnusedService),
            gmail: Box::new(UnusedService),
            submitter: Box::new(UnusedService),
            authorizer: Box::new(UnusedService),
            sieve: Box::new(UnusedService),
            crypto: Box::new(UnusedService),
            unsubscribe_http: Box::new(UnusedService),
            list_verifier: Box::new(UnusedService),
            mail_auth: Box::new(UnusedService),
            network: Box::new(UnusedService),
            certificates: Box::new(UnusedService),
            directory: Box::new(UnusedService),
            addressbook: Box::new(UnusedService),
            files: Box::new(UnusedService),
            translator: Box::new(UnusedService),
            scratch: None,
        },
        EngineOptions::default(),
    )
}

#[test]
fn engine_over_sqlite_applies_commands_and_publishes_events() {
    let engine = engine_with_storage(SqliteStorage::open_in_memory().unwrap());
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
    let id = accounts[0].id;
    let Event::IdentitiesChanged {
        account,
        identities,
    } = events.try_recv().unwrap()
    else {
        panic!("the initial identity is announced after the account");
    };
    assert_eq!(account, id);
    let [identity] = identities.as_slice() else {
        panic!("a new account has one identity");
    };
    assert_eq!(identity.name, "Ada");
    assert_eq!(identity.address, accounts[0].address);
    assert!(identity.is_default);
    assert_eq!(
        engine.query(Query::Identities).unwrap(),
        Response::Identities(identities)
    );

    let duplicate = engine
        .execute(Command::AddAccount(new_account("", "Ada@Example.com")))
        .unwrap_err();
    assert_eq!(Failure::from(duplicate).kind, FailureKind::Conflict);
    assert!(events.try_recv().is_err());

    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(events.try_recv().unwrap(), Event::AccountRemoved { id });
    assert!(events.try_recv().is_err());
}

// ---------------------------------------------------------------------------
// What the protocols beyond IMAP need: fields, ids, local mailboxes, POP3
// bookkeeping, operations, threads, bodies, search, identities, the outbox
// and keys.
// ---------------------------------------------------------------------------

fn person(address: &str) -> Correspondent {
    Correspondent {
        name: None,
        address: address.to_owned(),
    }
}

/// A message a JMAP-like server names by `remote_id`; the uid is for storage
/// to choose.
fn remote_message(remote_id: &str, date: i64) -> NewMessage {
    NewMessage {
        uid: 999,
        remote_id: Some(remote_id.to_owned()),
        subject: format!("Remote {remote_id}"),
        date,
        ..NewMessage::default()
    }
}

#[test]
fn gmail_archive_uses_account_membership_and_pages_within_all_mail() {
    let (mut storage, ada, inbox) = with_inbox();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let all = add_mailbox(&mut storage, ada.id, "all", MailboxRole::All);
    let bob_all = add_mailbox(&mut storage, bob.id, "all", MailboxRole::All);
    let bob_inbox = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    let custom = add_mailbox(&mut storage, ada.id, "Receipts", MailboxRole::Other);
    let excluded = [
        (inbox, "inbox-item"),
        (
            add_mailbox(&mut storage, ada.id, "Sent", MailboxRole::Sent),
            "sent-item",
        ),
        (
            add_mailbox(&mut storage, ada.id, "Drafts", MailboxRole::Drafts),
            "drafts-item",
        ),
        (
            add_mailbox(&mut storage, ada.id, "Junk", MailboxRole::Junk),
            "junk-item",
        ),
        (
            add_mailbox(&mut storage, ada.id, "Trash", MailboxRole::Trash),
            "trash-item",
        ),
    ];

    for (folder, remote) in excluded {
        storage
            .insert_messages(folder, vec![remote_message(remote, 100)])
            .unwrap();
    }
    for folder in [custom, bob_inbox, bob_all] {
        storage
            .insert_messages(folder, vec![remote_message("archive-recent", 100)])
            .unwrap();
    }

    let conversation = |remote, date, flags| NewMessage {
        links: ThreadLinks {
            server_thread: Some("conversation".to_owned()),
            ..ThreadLinks::default()
        },
        flags,
        ..remote_message(remote, date)
    };
    let added = storage
        .insert_messages(
            all,
            vec![
                conversation(
                    "archive-old",
                    20,
                    MessageFlags {
                        seen: true,
                        flagged: true,
                        ..MessageFlags::default()
                    },
                ),
                conversation("archive-recent", 50, MessageFlags::default()),
                remote_message("different-thread", 50),
                conversation("inbox-item", 80, MessageFlags::default()),
                remote_message("sent-item", 81),
                remote_message("drafts-item", 82),
                remote_message("junk-item", 83),
                remote_message("trash-item", 84),
                NewMessage {
                    flags: MessageFlags {
                        draft: true,
                        ..MessageFlags::default()
                    },
                    ..message(500, 85)
                },
                remote_message("snoozed", 90),
                message(501, 10),
            ],
        )
        .unwrap()
        .added;
    let [old, recent, different, .., snoozed, unknown_id] = added.as_slice() else {
        panic!("missing fixture messages");
    };
    storage.set_snoozed(&[snoozed.id], Some(1_000)).unwrap();

    let scope = MessageScope::Gmail {
        all,
        view: GmailView::Archive,
    };
    let first = storage.messages(scope, None, 2).unwrap();
    assert_eq!(ids(&first), [different.id, recent.id]);
    let next = storage.messages(scope, Some(recent.id), 10).unwrap();
    assert_eq!(ids(&next), [old.id, unknown_id.id]);

    let first = storage.threads(scope, None, 1).unwrap();
    assert_eq!(thread_ids(&first), [different.thread]);
    let next = storage.threads(scope, Some(first[0].id), 1).unwrap();
    let thread = &next[0];
    assert_eq!(thread.latest.id, recent.id);
    assert_eq!((thread.count, thread.unread, thread.flagged), (2, 1, true));
    let last = storage.threads(scope, Some(thread.id), 10).unwrap();
    assert_eq!(thread_ids(&last), [unknown_id.thread]);
}

#[test]
fn gmail_classifications_match_exact_all_mail_keywords_or_the_star_flag() {
    let (mut storage, ada, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, ada.id, "all", MailboxRole::All);
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let bob_all = add_mailbox(&mut storage, bob.id, "all", MailboxRole::All);
    let categories = [
        (GmailView::Important, "IMPORTANT"),
        (GmailView::Personal, "CATEGORY_PERSONAL"),
        (GmailView::Social, "CATEGORY_SOCIAL"),
        (GmailView::Promotions, "CATEGORY_PROMOTIONS"),
        (GmailView::Updates, "CATEGORY_UPDATES"),
        (GmailView::Forums, "CATEGORY_FORUMS"),
    ];
    let mut almost = vec!["STARRED".to_owned()];
    for (_, label) in categories {
        almost.extend([label.to_ascii_lowercase(), format!("{label}_EXTRA")]);
    }
    let matches = categories.map(|(_, label)| NewMessage {
        keywords: vec![label.to_owned()],
        ..remote_message(label, 20)
    });
    for folder in [inbox, bob_all] {
        storage.insert_messages(folder, matches.to_vec()).unwrap();
    }
    let starred = NewMessage {
        flags: MessageFlags {
            flagged: true,
            ..MessageFlags::default()
        },
        ..remote_message("starred-item", 10)
    };
    let mut candidates = matches.to_vec();
    candidates.extend([
        starred,
        NewMessage {
            keywords: almost,
            ..remote_message("near-miss", 30)
        },
    ]);
    let added = storage.insert_messages(all, candidates).unwrap().added;
    for (index, view) in categories
        .map(|(view, _)| view)
        .into_iter()
        .chain([GmailView::Starred])
        .enumerate()
    {
        let scope = MessageScope::Gmail { all, view };
        assert_eq!(
            ids(&storage.messages(scope, None, 10).unwrap()),
            [added[index].id]
        );
        let threads = storage.threads(scope, None, 10).unwrap();
        assert_eq!(thread_ids(&threads), [added[index].thread]);
        assert_eq!(threads[0].latest.id, added[index].id);
        assert_eq!(threads[0].count, 1);
    }

    let invalid = MessageScope::Gmail {
        all: inbox,
        view: GmailView::Important,
    };
    assert!(storage.messages(invalid, None, 10).unwrap().is_empty());
    assert!(storage.threads(invalid, None, 10).unwrap().is_empty());
}

/// A message with the headers that link it to others.
#[test]
fn direct_reply_candidates_obey_account_and_exact_parent_even_for_shared_threads() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (one, _) = account_with_inbox(&mut db, "one@org.test", 0);
    let (two, _) = account_with_inbox(&mut db, "two@org.test", 0);
    for account in [one, two] {
        let sent = upsert(&mut db, account, &record("Sent", MailboxRole::Sent))
            .mailbox
            .id;
        let rows = db
            .insert_messages(
                sent,
                vec![
                    linked("direct@x", 100, &["ticket@x"], &["ticket@x"]),
                    linked("branch@x", 200, &["other@x"], &["ticket@x", "other@x"]),
                    linked("unrelated@x", 300, &[], &[]),
                ],
            )
            .unwrap();
        assert_eq!(
            db.direct_replies(account, "ticket@x").unwrap(),
            [rows.added[0].id]
        );
        assert_eq!(
            db.direct_replies(account, "other@x").unwrap(),
            [rows.added[1].id]
        );
    }
}

fn linked(message_id: &str, date: i64, in_reply_to: &[&str], references: &[&str]) -> NewMessage {
    NewMessage {
        uid: u32::try_from(date).unwrap(),
        subject: format!("Subject {message_id}"),
        date,
        links: ThreadLinks {
            message_id: Some(message_id.to_owned()),
            in_reply_to: in_reply_to.iter().map(|id| (*id).to_owned()).collect(),
            references: references.iter().map(|id| (*id).to_owned()).collect(),
            server_thread: None,
        },
        ..NewMessage::default()
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// A second mailbox of the account.
fn add_mailbox(
    storage: &mut SqliteStorage,
    account: AccountId,
    remote: &str,
    role: MailboxRole,
) -> MailboxId {
    upsert(storage, account, &record(remote, role)).mailbox.id
}

#[test]
fn a_message_keeps_its_cc_keywords_forwarded_flag_attachments_and_thread() {
    let (mut storage, _, inbox) = with_inbox();

    let added = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                cc: vec![person("cc@example.com")],
                keywords: strings(&["$b", "$a", "$a"]),
                flags: MessageFlags {
                    forwarded: true,
                    ..MessageFlags::default()
                },
                has_attachments: Some(true),
                preview: Some("Hello".to_owned()),
                ..message(1, 10)
            }],
        )
        .unwrap()
        .added;

    let stored = &added[0];
    assert_eq!(stored.cc, [person("cc@example.com")]);
    assert_eq!(stored.keywords, ["$a", "$b"]);
    assert!(stored.flags.forwarded);
    assert_eq!(stored.has_attachments, Some(true));
    assert_eq!(stored.preview.as_deref(), Some("Hello"));
    assert_eq!(stored.thread.get(), stored.id.get());
    let listed = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(listed, added);
    let location = storage.message_location(stored.id).unwrap().unwrap();
    assert_eq!(location.keywords, ["$a", "$b"]);
    assert!(location.flags.forwarded);
}

#[test]
fn attachment_search_excludes_unknown_until_confirmed() {
    let (mut storage, _, inbox) = with_inbox();
    let rows = storage
        .insert_messages(
            inbox,
            vec![
                NewMessage {
                    has_attachments: Some(true),
                    ..message(1, 10)
                },
                NewMessage {
                    has_attachments: Some(false),
                    ..message(2, 20)
                },
                NewMessage {
                    has_attachments: None,
                    ..message(3, 30)
                },
            ],
        )
        .unwrap()
        .added;
    let (attached, plain, unknown) = (rows[0].id, rows[1].id, rows[2].id);
    let hits = |storage: &SqliteStorage, has_files| {
        find(
            storage,
            SearchScope::All,
            SearchCriteria {
                has_attachments: Some(has_files),
                ..SearchCriteria::default()
            },
        )
    };
    assert_eq!(hits(&storage, true), [attached]);
    assert_eq!(hits(&storage, false), [plain]);

    let changed = storage
        .fill_attachment_flags(vec![(attached, false), (plain, true), (unknown, true)])
        .unwrap();
    assert_eq!(changed, [unknown]);
    assert_eq!(hits(&storage, true), [unknown, attached]);
    assert_eq!(hits(&storage, false), [plain]);

    storage
        .set_message_text(unknown, &MessageText::default())
        .unwrap();
    assert_eq!(hits(&storage, true), [attached]);
    assert_eq!(hits(&storage, false), [unknown, plain]);
}

#[test]
fn keyword_changes_are_dirty_state_like_flags() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, account, inbox) = with_inbox_on_disk(&dir);
    let id = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());

    let changed = storage
        .set_keywords(&[(id, strings(&["$work", "$label1", "$work"]))], true)
        .unwrap();

    assert_eq!(changed[0].keywords, ["$label1", "$work"]);
    assert_eq!(changed[0].flags, MessageFlags::default());
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].keywords, ["$label1", "$work"]);
    assert_eq!(
        storage.newest_refs(inbox, 1).unwrap()[0].keywords,
        ["$label1", "$work"]
    );

    // A keyword that was not among those sent leaves the mark.
    let mut stale = dirty[0].clone();
    stale.edits.added = strings(&["$label1"]);
    storage.clear_dirty(&[stale]).unwrap();
    let left = storage.dirty_messages(account.id).unwrap();
    assert_eq!(left[0].edits.added, ["$work"]);
    storage.clear_dirty(&left).unwrap();
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());

    // Setting what is stored writes nothing; ids that do not exist are
    // skipped.
    let before = observer.version();
    let again = storage
        .set_keywords(
            &[
                (id, strings(&["$work", "$label1"])),
                (MessageId::new(9_999), strings(&["$x"])),
            ],
            false,
        )
        .unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(observer.version(), before);
    assert!(storage.set_keywords(&[], true).unwrap().is_empty());
}

#[test]
fn the_focused_inbox_classification_is_stored_with_the_message_and_changes_without_a_dirty_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, account, inbox) = with_inbox_on_disk(&dir);
    let added = storage
        .insert_messages(
            inbox,
            vec![
                NewMessage {
                    focused: Some(true),
                    ..message(1, 10)
                },
                message(2, 20),
            ],
        )
        .unwrap()
        .added;
    assert_eq!(added[0].focused, Some(true));
    assert_eq!(added[1].focused, None);
    let refs = storage.newest_refs(inbox, 2).unwrap();
    assert_eq!(
        refs.iter().map(|entry| entry.focused).collect::<Vec<_>>(),
        [Some(true), None]
    );

    let changed = storage
        .set_focused(&[
            (added[0].id, Some(false)),
            (added[1].id, Some(true)),
            (MessageId::new(9_999), Some(true)),
        ])
        .unwrap();

    assert_eq!(
        changed.iter().map(|item| item.focused).collect::<Vec<_>>(),
        [Some(false), Some(true)]
    );
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
    // What is stored already writes nothing.
    let before = observer.version();
    storage
        .set_focused(&[(added[0].id, Some(false)), (added[1].id, Some(true))])
        .unwrap();
    assert_eq!(observer.version(), before);
    assert!(storage.set_focused(&[]).unwrap().is_empty());

    // A classification the server stops giving can be cleared.
    let cleared = storage.set_focused(&[(added[0].id, None)]).unwrap();
    assert_eq!(cleared[0].focused, None);
}

#[test]
fn mailboxes_keep_subscription_selectability_parent_and_the_all_role() {
    let (mut storage, account, _) = with_inbox();
    let listing = vec![
        record("INBOX", MailboxRole::Inbox),
        MailboxRecord {
            remote: "all".to_owned(),
            path: vec!["All Mail".to_owned()],
            role: MailboxRole::All,
            subscribed: false,
            selectable: true,
            parent_remote: None,
        },
        MailboxRecord {
            remote: "child".to_owned(),
            path: vec!["Work".to_owned(), "Child".to_owned()],
            role: MailboxRole::Other,
            subscribed: true,
            selectable: false,
            parent_remote: Some("work".to_owned()),
        },
    ];

    let first = storage.replace_mailboxes(account.id, &listing).unwrap();

    assert!(first.changed);
    let all = &first.stored[1];
    assert_eq!(all.mailbox.role, MailboxRole::All);
    assert!(!all.mailbox.subscribed && all.mailbox.selectable);
    let child = &first.stored[2];
    assert!(child.mailbox.subscribed && !child.mailbox.selectable);
    assert_eq!(child.parent_remote.as_deref(), Some("work"));
    assert!(!child.local);
    assert_eq!(
        storage.mailbox(child.mailbox.id).unwrap().as_ref(),
        Some(child)
    );

    // The role scope finds the All mailbox's messages.
    storage
        .insert_messages(all.mailbox.id, vec![message(1, 10)])
        .unwrap();
    assert_eq!(
        storage
            .messages(MessageScope::Role(MailboxRole::All), None, 10)
            .unwrap()
            .len(),
        1
    );

    // The same listing writes nothing; a changed attribute is an update that
    // keeps the mailbox and its messages.
    assert!(
        !storage
            .replace_mailboxes(account.id, &listing)
            .unwrap()
            .changed
    );
    let mut changed = listing.clone();
    changed[1].subscribed = true;
    changed[2].parent_remote = None;
    changed[2].selectable = true;
    let second = storage.replace_mailboxes(account.id, &changed).unwrap();
    assert!(second.changed && second.removed.is_empty());
    assert_eq!(second.stored[1].mailbox.id, all.mailbox.id);
    assert!(second.stored[1].mailbox.subscribed);
    assert_eq!(second.stored[2].parent_remote, None);
    assert!(second.stored[2].mailbox.selectable);
    assert_eq!(
        storage
            .messages(MessageScope::Mailbox(all.mailbox.id), None, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn mailbox_updates_change_what_is_set_and_refuse_a_taken_name() {
    let (mut storage, account, inbox) = with_inbox();
    let work = add_mailbox(&mut storage, account.id, "work", MailboxRole::Other);

    let updated = storage
        .update_mailbox(
            work,
            &MailboxUpdate {
                path: Some(vec!["Projects".to_owned()]),
                role: Some(MailboxRole::Archive),
                subscribed: Some(false),
                parent_remote: Some(Some("root".to_owned())),
                ..MailboxUpdate::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(updated.remote, "work");
    assert_eq!(updated.mailbox.path, ["Projects"]);
    assert_eq!(updated.mailbox.role, MailboxRole::Archive);
    assert!(!updated.mailbox.subscribed);
    assert_eq!(updated.parent_remote.as_deref(), Some("root"));

    // A folder made here takes the id its server assigns; it can become a
    // top-level folder again.
    let renamed = storage
        .update_mailbox(
            work,
            &MailboxUpdate {
                remote: Some("srv-17".to_owned()),
                parent_remote: Some(None),
                ..MailboxUpdate::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(renamed.remote, "srv-17");
    assert_eq!(renamed.parent_remote, None);
    assert_eq!(renamed.mailbox.path, ["Projects"]);

    let error = storage
        .update_mailbox(
            work,
            &MailboxUpdate {
                remote: Some("INBOX".to_owned()),
                path: Some(vec!["changed".to_owned()]),
                ..MailboxUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(error, StorageError::Duplicate), "{error}");
    assert_eq!(
        storage.mailbox(work).unwrap().unwrap().mailbox.path,
        ["Projects"],
        "a refused update changes nothing"
    );
    assert!(
        storage
            .update_mailbox(MailboxId::new(999), &MailboxUpdate::default())
            .unwrap()
            .is_none()
    );

    let made = storage
        .insert_mailbox(
            account.id,
            &MailboxRecord {
                remote: "new".to_owned(),
                ..record("New", MailboxRole::Other)
            },
        )
        .unwrap();
    assert_eq!(made.remote, "new");
    assert_eq!(made.uid_validity, None);
    assert!(matches!(
        storage
            .insert_mailbox(account.id, &record("INBOX", MailboxRole::Inbox))
            .unwrap_err(),
        StorageError::Duplicate
    ));
    assert_eq!(storage.mailbox(inbox).unwrap().unwrap().remote, "INBOX");
}

#[test]
fn messages_named_by_remote_ids_get_uids_from_storage_and_stay_unique() {
    let (mut storage, account, inbox) = with_inbox();
    let other = add_mailbox(&mut storage, account.id, "Other", MailboxRole::Other);

    let first = storage
        .insert_messages(
            inbox,
            vec![remote_message("a", 300), remote_message("b", 100)],
        )
        .unwrap()
        .added;
    let again = storage
        .insert_messages(
            inbox,
            vec![
                remote_message("a", 999),
                remote_message("c", 100),
                remote_message("c", 100),
            ],
        )
        .unwrap()
        .added;

    assert_eq!(first.len(), 2);
    assert_eq!(again.len(), 1, "known and repeated remote ids are skipped");
    let uids: Vec<u32> = storage
        .refs_in(inbox, 0..=u32::MAX)
        .unwrap()
        .iter()
        .map(|r| r.uid)
        .collect();
    assert_eq!(
        uids,
        [1, 2, 3],
        "the uid the server's message carried is ignored"
    );
    // The same remote id lives in another mailbox on its own.
    storage
        .insert_messages(other, vec![remote_message("a", 5)])
        .unwrap();

    // Lookups by remote id come uid ascending and skip what is not held.
    let found = storage
        .refs_by_remote(inbox, &strings(&["c", "zzz", "a"]))
        .unwrap();
    assert_eq!(
        found
            .iter()
            .map(|r| r.remote_id.as_deref())
            .collect::<Vec<_>>(),
        [Some("a"), Some("c")]
    );
    assert_eq!(found[0].id, first[0].id);
    assert_eq!(found[0].uid, 1);
    assert!(storage.refs_by_remote(inbox, &[]).unwrap().is_empty());
    let location = storage.message_location(first[1].id).unwrap().unwrap();
    assert_eq!(location.remote_id.as_deref(), Some("b"));
    assert_eq!(location.uid, 2);

    // The oldest message by date, ties to the lowest id.
    assert_eq!(
        storage.oldest_remote_id(inbox).unwrap().as_deref(),
        Some("b")
    );
    assert_eq!(storage.lowest_uid(inbox).unwrap(), Some(1));
    storage.delete_messages(&[first[0].id]).unwrap();
    assert_eq!(storage.lowest_uid(inbox).unwrap(), Some(2));
    // A deleted message's uid is not handed out again while others are above.
    let next = storage
        .insert_messages(inbox, vec![remote_message("d", 1)])
        .unwrap()
        .added;
    let location = storage.message_location(next[0].id).unwrap().unwrap();
    assert_eq!(location.uid, 4);
    assert_eq!(
        storage.oldest_remote_id(inbox).unwrap().as_deref(),
        Some("d")
    );
    assert_eq!(
        storage.oldest_remote_id(other).unwrap().as_deref(),
        Some("a")
    );
    assert_eq!(storage.oldest_remote_id(MailboxId::new(999)).unwrap(), None);
}

#[test]
fn remote_id_lookups_answer_batches_larger_than_one_statement() {
    let (mut storage, _, inbox) = with_inbox();
    let batch: Vec<NewMessage> = (0..1_000)
        .map(|n| remote_message(&format!("id-{n}"), i64::from(n)))
        .collect();
    let ids: Vec<String> = (0..1_000).map(|n| format!("id-{n}")).collect();

    assert_eq!(
        storage.insert_messages(inbox, batch).unwrap().added.len(),
        1_000
    );

    let found = storage.refs_by_remote(inbox, &ids).unwrap();
    assert_eq!(found.len(), 1_000);
    assert!(found.windows(2).all(|pair| pair[0].uid < pair[1].uid));
    assert_eq!(found[999].remote_id.as_deref(), Some("id-999"));
}

#[test]
fn an_accounts_display_name_changes_without_touching_its_identities() {
    let (mut storage, account, _inbox) = with_inbox();
    let identities = storage.identities(Some(account.id)).unwrap();

    let updated = storage
        .set_account_display_name(account.id, "Ada L.")
        .unwrap()
        .unwrap();

    assert_eq!(updated.display_name, "Ada L.");
    assert_eq!(updated.address, account.address);
    assert_eq!(storage.account(account.id).unwrap().unwrap(), updated);
    assert_eq!(storage.identities(Some(account.id)).unwrap(), identities);
    assert!(
        storage
            .set_account_display_name(AccountId::new(99), "Nobody")
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_accounts_sync_interval_override_is_stored_and_cleared() {
    let (mut storage, account, _inbox) = with_inbox();
    assert_eq!(account.sync_interval_secs, None);

    let updated = storage
        .set_account_sync_interval(account.id, Some(300))
        .unwrap()
        .unwrap();
    assert_eq!(updated.sync_interval_secs, Some(300));
    assert_eq!(storage.account(account.id).unwrap().unwrap(), updated);

    let cleared = storage
        .set_account_sync_interval(account.id, None)
        .unwrap()
        .unwrap();
    assert_eq!(cleared.sync_interval_secs, None);
    assert_eq!(storage.account(account.id).unwrap().unwrap(), cleared);

    assert!(
        storage
            .set_account_sync_interval(AccountId::new(99), Some(60))
            .unwrap()
            .is_none()
    );
}

#[test]
fn mailbox_state_strings_and_the_older_marker_are_kept_and_forgotten() {
    let (mut storage, _account, inbox) = with_inbox();

    assert!(storage.set_mailbox_sync_state(inbox, Some("m1")).unwrap());
    assert!(!storage.set_mailbox_sync_state(inbox, Some("m1")).unwrap());
    assert_eq!(
        storage
            .mailbox(inbox)
            .unwrap()
            .unwrap()
            .sync_state
            .as_deref(),
        Some("m1")
    );
    assert!(
        !storage
            .set_mailbox_sync_state(MailboxId::new(99), Some("x"))
            .unwrap()
    );

    assert!(!storage.mailbox(inbox).unwrap().unwrap().mailbox.has_older);
    assert!(storage.set_mailbox_has_older(inbox, true).unwrap());
    assert!(!storage.set_mailbox_has_older(inbox, true).unwrap());
    assert!(storage.mailbox(inbox).unwrap().unwrap().mailbox.has_older);
    assert!(
        !storage
            .set_mailbox_has_older(MailboxId::new(99), true)
            .unwrap()
    );

    assert_eq!(
        storage.mailbox(inbox).unwrap().unwrap().history_from,
        None,
        "nothing was read yet"
    );
    assert!(storage.set_mailbox_history_from(inbox, 40).unwrap());
    assert!(!storage.set_mailbox_history_from(inbox, 40).unwrap());
    assert!(storage.set_mailbox_history_from(inbox, 12).unwrap());
    assert_eq!(
        storage.mailbox(inbox).unwrap().unwrap().history_from,
        Some(12)
    );
    assert!(
        !storage
            .set_mailbox_history_from(MailboxId::new(99), 1)
            .unwrap()
    );

    // A reset forgets the state with the messages; clearing does too but
    // keeps what the server reported.
    storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap();
    let status = MailboxStatus {
        uid_validity: 7,
        uid_next: Some(3),
        exists: 2,
        unseen: 1,
        highest_mod_seq: None,
        size: None,
    };
    storage.set_mailbox_status(inbox, &status).unwrap();
    assert_eq!(storage.clear_mailbox(inbox).unwrap().len(), 2);
    let cleared = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(cleared.sync_state, None);
    assert_eq!(cleared.status, Some(status));
    assert!(
        storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap()
            .is_empty()
    );
    assert!(storage.clear_mailbox(inbox).unwrap().is_empty());

    storage.set_mailbox_sync_state(inbox, Some("m2")).unwrap();
    storage
        .insert_messages(inbox, vec![message(5, 50)])
        .unwrap();
    assert_eq!(storage.reset_mailbox(inbox, 8).unwrap().len(), 1);
    let reset = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(reset.sync_state, None);
    assert_eq!(reset.status, None);
    assert_eq!(reset.history_from, None);
    assert_eq!(reset.uid_validity, Some(8));
}

#[test]
fn local_mailboxes_hold_messages_with_their_bodies_and_survive_listings() {
    let (mut storage, account, inbox) = with_inbox();

    let sent = storage
        .create_local_mailbox(account.id, vec!["Sent".to_owned()], MailboxRole::Sent)
        .unwrap();
    let saved = storage
        .create_local_mailbox(account.id, vec!["Saved".to_owned()], MailboxRole::Other)
        .unwrap();

    assert!(sent.local && saved.local);
    assert!(sent.remote.starts_with("local:"));
    assert_ne!(sent.remote, saved.remote);
    assert!(sent.mailbox.subscribed && sent.mailbox.selectable);
    assert_eq!(sent.mailbox.role, MailboxRole::Sent);

    // A server listing neither contains nor removes them.
    let listing = [record("INBOX", MailboxRole::Inbox)];
    let replaced = storage.replace_mailboxes(account.id, &listing).unwrap();
    assert!(!replaced.changed);
    assert_eq!(replaced.stored.len(), 1);
    assert_eq!(storage.mailboxes(Some(account.id)).unwrap().len(), 3);

    // Storage numbers their messages, and a message made here has its raw
    // bytes at once.
    let raw = b"Subject: Made here\r\n\r\nBody".to_vec();
    let added = storage
        .insert_messages(
            sent.mailbox.id,
            vec![
                NewMessage {
                    uid: 777,
                    raw: Some(raw.clone()),
                    ..message(1, 10)
                },
                NewMessage {
                    uid: 777,
                    raw: Some(b"second".to_vec()),
                    ..message(2, 20)
                },
            ],
        )
        .unwrap()
        .added;
    assert_eq!(added.len(), 2);
    let uids: Vec<u32> = storage
        .refs_in(sent.mailbox.id, 0..=u32::MAX)
        .unwrap()
        .iter()
        .map(|r| r.uid)
        .collect();
    assert_eq!(uids, [1, 2]);
    assert_eq!(storage.message_body(added[0].id).unwrap(), Some(raw));
    assert_eq!(
        storage.body_state(added[0].id).unwrap(),
        Some(BodyState::Complete)
    );
    let location = storage.message_location(added[0].id).unwrap().unwrap();
    assert!(location.local);
    let in_inbox = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added;
    let location = storage.message_location(in_inbox[0].id).unwrap().unwrap();
    assert!(!location.local);

    // Deleting the folder deletes its messages and bodies.
    assert_eq!(
        storage
            .delete_mailbox(sent.mailbox.id)
            .unwrap()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(storage.message_body(added[0].id).unwrap(), None);
    assert_eq!(storage.delete_mailbox(sent.mailbox.id).unwrap(), None);
}

#[test]
fn downloaded_uidls_outlive_their_messages_and_belong_to_one_account() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, _, ada, _) = with_inbox_on_disk(&dir);
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    assert!(storage.downloaded_uidls(ada.id).unwrap().is_empty());

    storage
        .mark_downloaded(ada.id, &strings(&["u1", "u2", "u1"]), 100)
        .unwrap();
    // A UIDL keeps the time it was first downloaded at.
    storage
        .mark_downloaded(ada.id, &strings(&["u2", "u3"]), 300)
        .unwrap();
    storage
        .mark_downloaded(bob.id, &strings(&["u9"]), 400)
        .unwrap();
    storage.mark_downloaded(ada.id, &[], 500).unwrap();

    let held = storage.downloaded_uidls(ada.id).unwrap();
    assert_eq!(
        held,
        HashMap::from([
            ("u1".to_owned(), 100),
            ("u2".to_owned(), 100),
            ("u3".to_owned(), 300)
        ])
    );
    assert_eq!(
        storage.downloaded_uidls(bob.id).unwrap(),
        HashMap::from([("u9".to_owned(), 400)])
    );

    storage
        .forget_downloaded(ada.id, &strings(&["u2", "nope"]))
        .unwrap();
    assert_eq!(
        storage.downloaded_uidls(ada.id).unwrap(),
        HashMap::from([("u1".to_owned(), 100), ("u3".to_owned(), 300)])
    );

    // More than one statement's worth.
    let many: Vec<String> = (0..1_200).map(|n| format!("big-{n}")).collect();
    storage.mark_downloaded(bob.id, &many, 600).unwrap();
    assert_eq!(storage.downloaded_uidls(bob.id).unwrap().len(), 1_201);
    storage.forget_downloaded(bob.id, &many).unwrap();
    assert_eq!(storage.downloaded_uidls(bob.id).unwrap().len(), 1);

    assert!(storage.delete_account(bob.id).unwrap());
    assert!(storage.downloaded_uidls(bob.id).unwrap().is_empty());
}

#[test]
fn moving_a_maildrop_renames_what_is_stored_of_it_with_the_settings() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let inbox = add_mailbox(&mut storage, ada.id, "INBOX", MailboxRole::Inbox);
    let trash = add_mailbox(&mut storage, ada.id, "Trash", MailboxRole::Trash);
    let bobs = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    // Prefixes count in characters, not bytes, and `%` and `_` are no
    // wildcards in them.
    let (from, to) = ("h:110:\u{fc}_%:", "h:995:\u{fc}_%:");
    let old = |uid: &str| format!("{from}{uid}");
    let new = |uid: &str| format!("{to}{uid}");
    let other = "h:110:\u{fc}xx:a".to_owned();

    storage
        .mark_downloaded(ada.id, &[old("a"), old("b"), other.clone()], 100)
        .unwrap();
    // Recorded under both names: the first time counts, whichever has it.
    storage.mark_downloaded(ada.id, &[new("a")], 50).unwrap();
    storage.mark_downloaded(ada.id, &[new("b")], 300).unwrap();
    storage.mark_downloaded(bob.id, &[old("a")], 100).unwrap();
    let kept = storage
        .insert_messages(inbox, vec![remote_message(&old("a 1"), 10)])
        .unwrap()
        .added[0]
        .id;
    let file = catalog_file();
    storage
        .index_attachments(kept, None, listing(std::slice::from_ref(&file), false))
        .unwrap();
    storage
        .set_message_part(kept, &file.part, vec![1; 7])
        .unwrap();
    let generation = storage.attachment_generation(kept).unwrap();
    storage
        .insert_messages(trash, vec![remote_message(&old("b 2"), 20)])
        .unwrap();
    storage
        .insert_messages(bobs, vec![remote_message(&old("a 1"), 30)])
        .unwrap();

    let next = settings("example.com", Security::Tls, Security::StartTls);
    let rename = MaildropRename {
        from: from.to_owned(),
        to: to.to_owned(),
        sync_state: Some((inbox, "renamed".to_owned())),
    };
    let missing = AccountId::new(99);
    assert_eq!(
        storage.move_maildrop(missing, &next, &rename).unwrap(),
        None
    );
    let (account, _) = storage
        .move_maildrop(ada.id, &next, &rename)
        .unwrap()
        .unwrap();
    assert_eq!(account.settings, Some(next));
    assert_eq!(
        storage.downloaded_uidls(ada.id).unwrap(),
        HashMap::from([(new("a"), 50), (new("b"), 100), (other, 100)])
    );
    assert_eq!(
        storage.refs_by_remote(inbox, &[new("a 1")]).unwrap().len(),
        1
    );
    assert_eq!(
        storage.refs_by_remote(trash, &[new("b 2")]).unwrap().len(),
        1
    );
    let row = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!(row.sync_state.as_deref(), Some("renamed"));
    // It is the same mail: what is known of its files holds.
    assert_eq!(storage.attachment_generation(kept).unwrap(), generation);
    assert!(storage.part_cached(kept, &file.part).unwrap());
    assert_eq!(attachment_total(&storage, ""), 1);

    assert_eq!(
        storage.downloaded_uidls(bob.id).unwrap(),
        HashMap::from([(old("a"), 100)])
    );
    assert_eq!(
        storage.remote_ids_outside_trash(bob.id).unwrap(),
        [old("a 1")]
    );
}

#[test]
fn switching_the_mailbox_forgets_the_old_one_but_no_local_folder() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let mut filled = Vec::new();
    for account in [ada.id, bob.id] {
        let inbox = add_mailbox(&mut storage, account, "inbox", MailboxRole::Inbox);
        storage.set_mailbox_sync_state(inbox, Some("s1")).unwrap();
        storage
            .insert_messages(inbox, vec![remote_message("m1", 10)])
            .unwrap();
        storage
            .enqueue_op(account, OpKind::Move, vec![1], 5)
            .unwrap();
        let held = storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap();
        filled.push((inbox, ids(&held)));
    }
    let local = storage
        .create_local_mailbox(ada.id, vec!["Here".to_owned()], MailboxRole::Other)
        .unwrap();
    storage
        .insert_messages(local.mailbox.id, vec![message(1, 20)])
        .unwrap();
    let next = settings("example.com", Security::Tls, Security::StartTls);

    assert_eq!(
        storage
            .switch_mailbox(AccountId::new(99), &next, &[])
            .unwrap(),
        None
    );
    let switched = storage.switch_mailbox(ada.id, &next, &[]).unwrap().unwrap();

    assert_eq!(switched.account.settings, Some(next));
    assert_eq!(switched.removed, filled[0].1);
    assert!(storage.queued_ops(ada.id).unwrap().is_empty());
    let left: Vec<_> = storage
        .mailboxes(Some(ada.id))
        .unwrap()
        .into_iter()
        .map(|stored| stored.mailbox.id)
        .collect();
    assert_eq!(left, [local.mailbox.id]);
    let kept = MessageScope::Mailbox(local.mailbox.id);
    assert_eq!(storage.messages(kept, None, 10).unwrap().len(), 1);

    // The other account, with the same server ids, keeps everything.
    assert_eq!(storage.queued_ops(bob.id).unwrap().len(), 1);
    let row = storage.mailbox(filled[1].0).unwrap().unwrap();
    assert_eq!(row.sync_state.as_deref(), Some("s1"));
    let theirs = MessageScope::Mailbox(filled[1].0);
    assert_eq!(storage.messages(theirs, None, 10).unwrap().len(), 1);
}

#[test]
fn private_records_and_one_click_requests_return_only_with_their_own_mailbox() {
    use fluxmail_proto::{
        Expense, ExpenseStatus, MailTask, MessageRecord, OrganizerQuery, OrganizerView, TaskStatus,
    };
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let who = db
        .insert_account(&new_account("Ada", "ada@example.org"))
        .unwrap()
        .id;
    let next = settings("example.org", Security::Tls, Security::StartTls);
    let fill = |db: &mut SqliteStorage, name: &str| {
        db.set_opened_mailbox(who, name).unwrap();
        let folder = add_mailbox(db, who, "Inbox", MailboxRole::Inbox);
        let email = NewMessage {
            list_id: Some("daily".to_owned()),
            from: Some(Correspondent {
                name: None,
                address: "daily@example.org".to_owned(),
            }),
            ..remote_message("m1", 120)
        };
        db.insert_messages(folder, vec![email]).unwrap().added[0].id
    };
    let groups = OrganizerQuery {
        view: OrganizerView::Subscriptions,
        account: Some(who),
        text: String::new(),
        dated: None,
        after: None,
        limit: 5,
    };
    let first = fill(&mut db, "own");
    let original = MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            note: "Private".to_owned(),
            due: None,
            remind_at: Some(260),
            ..Default::default()
        }),
        expense: Some(Expense {
            status: ExpenseStatus::Pending,
            number: "R21".to_owned(),
            note: "Station".to_owned(),
            currency: "CNY".to_owned(),
            hundredths: Some(400),
            ..Expense::default()
        }),
        ..Default::default()
    };
    db.set_message_record(first, &original).unwrap();
    db.record_unsubscribe(first, 129).unwrap();
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    let other = fill(&mut db, "team");
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert!(db.next_task_reminder().unwrap().is_none());
    assert_eq!(
        db.message_record(other).unwrap(),
        Some(MessageRecord::default())
    );
    assert_eq!(
        db.organizer(&groups).unwrap().items[0].unsubscribe_requested_at,
        None
    );
    let kept = db.local_mail_coverage(SearchScope::Account(who)).unwrap();
    assert_eq!((kept.tasks, kept.expenses), (1, 1));
    assert_eq!(
        db.local_mail_coverage(SearchScope::Role(MailboxRole::Inbox))
            .unwrap()
            .tasks,
        0
    );
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    let back = fill(&mut db, "own");
    let mut edited = original.clone();
    edited.task = None;
    edited.expense.as_mut().unwrap().note = "Edited since".to_owned();
    db.set_message_record(back, &edited).unwrap();
    assert_eq!(db.restore_parked(who).unwrap().len(), 1);
    let found = db.message_record(back).unwrap().unwrap();
    assert_eq!(found.task, original.task);
    assert_eq!(found.expense, edited.expense);
    assert!(found.other_tasks.is_empty());
    assert_eq!(found.other_expenses, [original.expense.unwrap()]);
    assert_eq!(db.next_task_reminder().unwrap(), Some((back, 260)));
    assert_eq!(
        db.organizer(&groups).unwrap().items[0].unsubscribe_requested_at,
        Some(129)
    );
    assert_eq!(db.local_mail_coverage(SearchScope::All).unwrap().tasks, 1);
    assert!(db.restore_parked(who).unwrap().is_empty());
}

#[test]
fn what_only_this_device_knows_comes_back_with_its_mailbox() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let next = settings("example.com", Security::Tls, Security::StartTls);
    let mail = |remote_id: &str, date| NewMessage {
        links: ThreadLinks {
            message_id: Some("a@x".to_owned()),
            ..ThreadLinks::default()
        },
        ..remote_message(remote_id, date)
    };
    // Opens a mailbox and downloads one message of it.
    let fill = |storage: &mut SqliteStorage, opened: &str, new: NewMessage| {
        storage.set_opened_mailbox(ada, opened).unwrap();
        let inbox = add_mailbox(storage, ada, "inbox", MailboxRole::Inbox);
        storage.insert_messages(inbox, vec![new]).unwrap();
        let held = storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap();
        (inbox, held[0].id)
    };
    let (_, id) = fill(&mut storage, "own", mail("m1", 10));
    let kept = storage.insert_tag("Kept", KeywordHue::Red).unwrap().id;
    let deleted = storage.insert_tag("Deleted", KeywordHue::Blue).unwrap().id;
    storage
        .set_message_tags(&[(id, vec![kept, deleted])])
        .unwrap();
    let reminder = ReplyReminder {
        message: id,
        account: ada,
        due: 700,
        fired: false,
    };
    storage.put_reply_reminder(&reminder).unwrap();
    storage.set_snoozed(&[id], Some(600)).unwrap();
    storage.end_snoozes(&[id], 650).unwrap();
    storage.set_snoozed(&[id], Some(900)).unwrap();

    storage.switch_mailbox(ada, &next, &[]).unwrap().unwrap();
    assert!(storage.reply_reminders().unwrap().is_empty());
    storage.delete_tag(deleted).unwrap();

    // The same message in another mailbox is not the one that was marked.
    fill(&mut storage, "team", mail("m1", 10));
    assert!(storage.restore_parked(ada).unwrap().is_empty());
    storage.switch_mailbox(ada, &next, &[]).unwrap().unwrap();

    // Nor is another message that took its Message-ID.
    let (inbox, _) = fill(&mut storage, "own", mail("m2", 11));
    assert!(storage.restore_parked(ada).unwrap().is_empty());
    assert!(storage.reply_reminders().unwrap().is_empty());

    storage
        .insert_messages(inbox, vec![mail("m3", 10)])
        .unwrap();
    let back = storage.restore_parked(ada).unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].date, 10);
    assert_eq!(back[0].snoozed_until, Some(900));
    assert_eq!(back[0].returned_at, Some(650));
    assert_eq!(back[0].tags, [kept]);
    assert_eq!(
        storage.reply_reminders().unwrap(),
        [ReplyReminder {
            message: back[0].id,
            ..reminder
        }]
    );
    assert!(storage.restore_parked(ada).unwrap().is_empty());
}

#[test]
fn remote_ids_outside_trash_leave_out_the_trash_and_other_accounts() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let inbox = add_mailbox(&mut storage, ada.id, "INBOX", MailboxRole::Inbox);
    let archive = add_mailbox(&mut storage, ada.id, "Archive", MailboxRole::Archive);
    let trash = add_mailbox(&mut storage, ada.id, "Trash", MailboxRole::Trash);
    let bobs = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    storage
        .insert_messages(
            inbox,
            vec![remote_message("in-1", 10), remote_message("in-2", 20)],
        )
        .unwrap();
    storage
        .insert_messages(archive, vec![remote_message("kept", 30)])
        .unwrap();
    storage
        .insert_messages(trash, vec![remote_message("binned", 40)])
        .unwrap();
    // A message without a remote id has nothing to report.
    storage
        .insert_messages(inbox, vec![message(1, 50)])
        .unwrap();
    storage
        .insert_messages(bobs, vec![remote_message("bobs", 60)])
        .unwrap();

    let mut ids = storage.remote_ids_outside_trash(ada.id).unwrap();
    ids.sort();
    assert_eq!(ids, strings(&["in-1", "in-2", "kept"]));
    assert_eq!(
        storage.remote_ids_outside_trash(bob.id).unwrap(),
        strings(&["bobs"])
    );

    // Moving a message to the trash takes it out; moving it back returns it.
    let moved = storage
        .refs_by_remote(inbox, &strings(&["in-1"]))
        .unwrap()
        .remove(0)
        .id;
    storage.move_messages(&[moved], trash, false).unwrap();
    let mut ids = storage.remote_ids_outside_trash(ada.id).unwrap();
    ids.sort();
    assert_eq!(ids, strings(&["in-2", "kept"]));
    storage.move_messages(&[moved], inbox, false).unwrap();
    assert_eq!(storage.remote_ids_outside_trash(ada.id).unwrap().len(), 3);
}

/// An account with an inbox and an archive, and three messages in the inbox
/// (uids 1 to 3, dates 10, 20, 30).
fn with_three_messages() -> (
    SqliteStorage,
    Account,
    MailboxId,
    MailboxId,
    Vec<fluxmail_proto::MessageSummary>,
) {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let added = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20), message(3, 30)])
        .unwrap()
        .added;
    (storage, account, inbox, archive, added)
}

fn uids_of(refs: &[fluxmail_engine::MessageRef]) -> Vec<u32> {
    refs.iter().map(|r| r.uid).collect()
}

#[test]
fn a_snoozed_message_leaves_every_list_of_messages_but_storage_still_holds_it() {
    let (mut storage, _, inbox, archive, added) = with_three_messages();

    let snoozed = storage
        .set_snoozed(
            &[added[2].id, MessageId::new(9_999), added[0].id],
            Some(500),
        )
        .unwrap();

    // The messages that exist, in the order given; the unknown id is skipped.
    assert_eq!(ids(&snoozed), [added[2].id, added[0].id]);
    assert!(snoozed.iter().all(|m| m.snoozed_until == Some(500)));
    for scope in [
        MessageScope::Mailbox(inbox),
        MessageScope::Role(MailboxRole::Inbox),
    ] {
        assert_eq!(
            ids(&storage.messages(scope, None, 10).unwrap()),
            [added[1].id],
            "{scope:?}"
        );
    }
    let held = storage.summaries(&[added[0].id, added[2].id]).unwrap();
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|m| m.snoozed_until == Some(500)));

    // It follows the message to another folder and stays hidden there.
    storage
        .move_messages(&[added[0].id], archive, false)
        .unwrap();
    assert!(
        storage
            .messages(MessageScope::Mailbox(archive), None, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage.summaries(&[added[0].id]).unwrap()[0].snoozed_until,
        Some(500)
    );

    // Ending the snooze lists it again, where it is now.
    let back = storage.set_snoozed(&[added[0].id], None).unwrap();
    assert_eq!(back[0].snoozed_until, None);
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(archive), None, 10)
            .unwrap()),
        [added[0].id]
    );
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap()),
        [added[1].id]
    );
}

#[test]
fn a_snoozed_message_is_left_out_of_the_conversations_that_a_list_shows_and_not_of_the_conversation()
 {
    let (mut storage, _, inbox) = with_inbox();
    let added = storage
        .insert_messages(
            inbox,
            vec![
                linked("a@x", 10, &[], &[]),
                linked("b@x", 20, &["a@x"], &["a@x"]),
                linked("c@x", 30, &["b@x"], &["a@x", "b@x"]),
                linked("d@x", 40, &[], &[]),
            ],
        )
        .unwrap()
        .added;
    let (a, b, c, d) = (added[0].id, added[1].id, added[2].id, added[3].id);
    let conversation = added[0].thread;
    assert_eq!(added[2].thread, conversation);
    let list = |storage: &SqliteStorage, scope| storage.threads(scope, None, 10).unwrap();
    let scopes = [
        MessageScope::Mailbox(inbox),
        MessageScope::Role(MailboxRole::Inbox),
    ];

    // The newest message of a conversation is snoozed: the one before it
    // stands for the conversation, and the counts leave the snoozed out.
    storage.set_snoozed(&[c], Some(500)).unwrap();
    for scope in scopes {
        let threads = list(&storage, scope);
        assert_eq!(thread_ids(&threads), [added[3].thread, conversation]);
        assert_eq!(threads[1].latest.id, b);
        assert_eq!(threads[1].count, 2);
    }
    // The conversation itself still holds all three, the snoozed one marked.
    let whole = storage.thread(conversation).unwrap();
    assert_eq!(ids(&whole), [a, b, c]);
    assert_eq!(
        whole.iter().map(|m| m.snoozed_until).collect::<Vec<_>>(),
        [None, None, Some(500)]
    );

    // A conversation with nothing left to show leaves the list.
    storage.set_snoozed(&[a, b, d], Some(900)).unwrap();
    for scope in scopes {
        assert!(list(&storage, scope).is_empty(), "{scope:?}");
    }
    storage.set_snoozed(&[d], None).unwrap();
    for scope in scopes {
        assert_eq!(thread_ids(&list(&storage, scope)), [added[3].thread]);
    }

    // Paging starts after the last conversation of the previous page, whether
    // or not snoozed messages lie between.
    storage.set_snoozed(&[a, b, c], None).unwrap();
    storage.set_snoozed(&[b], Some(500)).unwrap();
    let first = storage
        .threads(MessageScope::Mailbox(inbox), None, 1)
        .unwrap();
    assert_eq!(thread_ids(&first), [added[3].thread]);
    let second = storage
        .threads(MessageScope::Mailbox(inbox), Some(first[0].id), 10)
        .unwrap();
    assert_eq!(thread_ids(&second), [conversation]);
    assert_eq!((second[0].latest.id, second[0].count), (c, 2));
}

#[test]
fn the_snoozes_that_are_due_come_earliest_first_and_the_next_one_is_the_earliest_pending() {
    let (mut storage, _, _, _, added) = with_three_messages();
    assert_eq!(storage.next_snooze().unwrap(), None);
    assert!(storage.snoozed_until(i64::MAX).unwrap().is_empty());

    storage.set_snoozed(&[added[0].id], Some(300)).unwrap();
    // The same time: the older id first.
    storage
        .set_snoozed(&[added[2].id, added[1].id], Some(100))
        .unwrap();

    assert_eq!(storage.next_snooze().unwrap(), Some(100));
    assert!(storage.snoozed_until(99).unwrap().is_empty());
    assert_eq!(
        storage.snoozed_until(100).unwrap(),
        [added[1].id, added[2].id]
    );
    assert_eq!(
        storage.snoozed_until(300).unwrap(),
        [added[1].id, added[2].id, added[0].id]
    );

    // A message gone takes its snooze with it; one brought back has none.
    storage.delete_messages(&[added[1].id]).unwrap();
    assert_eq!(
        storage.snoozed_until(300).unwrap(),
        [added[2].id, added[0].id]
    );
    storage.set_snoozed(&[added[2].id], None).unwrap();
    assert_eq!(storage.next_snooze().unwrap(), Some(300));
    storage.delete_messages(&[added[0].id]).unwrap();
    assert_eq!(storage.next_snooze().unwrap(), None);
    assert!(storage.snoozed_until(i64::MAX).unwrap().is_empty());
}

#[test]
fn a_snooze_is_kept_in_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, _, _, inbox) = with_inbox_on_disk(&dir);
    let added = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap()
        .added;
    storage.set_snoozed(&[added[1].id], Some(777)).unwrap();
    drop(storage);

    let storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(storage.next_snooze().unwrap(), Some(777));
    assert_eq!(storage.snoozed_until(777).unwrap(), [added[1].id]);
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap()),
        [added[0].id]
    );
}

#[test]
fn a_pending_move_shows_in_lists_but_not_to_sync_until_the_server_answers() {
    let (mut storage, account, inbox, archive, added) = with_three_messages();
    storage.set_flags(&[(added[0].id, read())], true).unwrap();

    let moved = storage
        .move_messages(&[added[0].id, added[1].id], archive, true)
        .unwrap();

    // Ids, order and messages are kept; the uids are placeholders.
    assert_eq!(
        ids(&moved.moved),
        [added[0].id, added[1].id],
        "the ids stay"
    );
    assert!(moved.moved.iter().all(|m| m.mailbox == archive));
    assert!(moved.dropped.is_empty());
    assert_eq!(moved.moved[0].flags, read());
    let listed = storage
        .messages(MessageScope::Mailbox(archive), None, 10)
        .unwrap();
    assert_eq!(ids(&listed), [added[1].id, added[0].id]);
    assert_eq!(
        storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap()
            .len(),
        1
    );
    // Sync sees neither a message in the archive nor the dirty flags of the
    // message that moved; the inbox shows what is left.
    assert!(storage.newest_refs(archive, 10).unwrap().is_empty());
    assert!(storage.refs_in(archive, 0..=u32::MAX).unwrap().is_empty());
    assert_eq!(uids_of(&storage.newest_refs(inbox, 10).unwrap()), [3]);
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());
    assert_eq!(storage.lowest_uid(archive).unwrap(), None);
    let location = storage.message_location(added[0].id).unwrap().unwrap();
    assert_eq!(location.mailbox, archive);
    assert!(
        location.uid > 1_000_000,
        "a placeholder from the top of the range"
    );
    // What is changed while the move waits is kept for later as well.
    storage
        .set_keywords(&[(added[1].id, strings(&["$work"]))], true)
        .unwrap();
    assert!(storage.dirty_messages(account.id).unwrap().is_empty());

    // The first COPYUID establishes the epoch without dropping pending rows.
    assert!(storage.initialize_mailbox_uid_validity(archive, 7).unwrap());
    assert!(!storage.initialize_mailbox_uid_validity(archive, 8).unwrap());
    assert_eq!(
        storage.mailbox(archive).unwrap().unwrap().uid_validity,
        Some(7)
    );
    let settled = storage
        .relocate_messages(&[
            Relocation {
                id: added[0].id,
                mailbox: archive,
                uid: Some(50),
                remote_id: None,
            },
            Relocation {
                id: added[1].id,
                mailbox: archive,
                uid: Some(51),
                remote_id: None,
            },
        ])
        .unwrap();
    assert_eq!(ids(&settled.moved), [added[0].id, added[1].id]);
    assert!(settled.dropped.is_empty());
    assert_eq!(
        uids_of(&storage.refs_in(archive, 0..=u32::MAX).unwrap()),
        [50, 51]
    );
    assert_eq!(storage.lowest_uid(archive).unwrap(), Some(50));
    // The changes that were waiting travel with the messages again.
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert_eq!(
        dirty
            .iter()
            .map(|message| (message.uid, message.edits.clone()))
            .collect::<Vec<_>>(),
        [
            (
                50,
                engine::FlagEdits {
                    flags: read(),
                    ..engine::FlagEdits::default()
                }
            ),
            (
                51,
                engine::FlagEdits {
                    added: strings(&["$work"]),
                    ..engine::FlagEdits::default()
                }
            ),
        ]
    );
}

#[test]
fn a_failed_move_puts_the_messages_back_under_their_old_uids() {
    let (mut storage, _, inbox, archive, added) = with_three_messages();
    storage
        .move_messages(&[added[0].id, added[2].id], archive, true)
        .unwrap();

    let back = storage
        .relocate_messages(&[
            Relocation {
                id: added[0].id,
                mailbox: inbox,
                uid: Some(1),
                remote_id: None,
            },
            Relocation {
                id: added[2].id,
                mailbox: inbox,
                uid: Some(3),
                remote_id: None,
            },
        ])
        .unwrap();

    assert_eq!(ids(&back.moved), [added[0].id, added[2].id]);
    assert_eq!(uids_of(&storage.newest_refs(inbox, 10).unwrap()), [1, 2, 3]);
    assert!(
        storage
            .messages(MessageScope::Mailbox(archive), None, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_move_settled_without_a_uid_takes_the_next_free_one() {
    let (mut storage, _, _, archive, added) = with_three_messages();
    storage
        .insert_messages(archive, vec![message(40, 5)])
        .unwrap();
    storage
        .move_messages(&[added[1].id, added[2].id], archive, true)
        .unwrap();

    storage
        .relocate_messages(&[
            Relocation {
                id: added[1].id,
                mailbox: archive,
                uid: None,
                remote_id: None,
            },
            Relocation {
                id: added[2].id,
                mailbox: archive,
                uid: None,
                remote_id: None,
            },
        ])
        .unwrap();

    assert_eq!(
        uids_of(&storage.refs_in(archive, 0..=u32::MAX).unwrap()),
        [40, 41, 42]
    );
}

#[test]
fn a_message_put_back_without_its_old_uid_stays_beside_the_one_that_has_it_now() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = storage
        .insert_mailbox(
            account.id,
            &MailboxRecord {
                remote: "Archive".to_owned(),
                path: vec!["Archive".to_owned()],
                role: MailboxRole::Archive,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    let moved = storage
        .insert_messages(inbox, vec![remote_message("moved", 1)])
        .unwrap()
        .added
        .remove(0);
    let old = storage.message_location(moved.id).unwrap().unwrap().uid;
    storage.move_messages(&[moved.id], archive, true).unwrap();
    let new = storage
        .insert_messages(inbox, vec![remote_message("new", 2)])
        .unwrap()
        .added
        .remove(0);
    assert_eq!(storage.message_location(new.id).unwrap().unwrap().uid, old);

    let settled = storage
        .relocate_messages(&[Relocation {
            id: moved.id,
            mailbox: inbox,
            uid: None,
            remote_id: Some("moved".to_owned()),
        }])
        .unwrap();

    assert!(settled.dropped.is_empty());
    let uid = |id| storage.message_location(id).unwrap().unwrap().uid;
    assert_eq!((uid(new.id), uid(moved.id)), (old, old + 1));
}

#[test]
fn a_message_whose_new_place_another_message_holds_is_dropped() {
    let (mut storage, _, _, archive, added) = with_three_messages();
    // Sync found the moved copy in the archive before the move's answer came.
    let found = storage
        .insert_messages(archive, vec![message(60, 20)])
        .unwrap()
        .added;
    storage
        .move_messages(&[added[1].id], archive, true)
        .unwrap();

    let settled = storage
        .relocate_messages(&[Relocation {
            id: added[1].id,
            mailbox: archive,
            uid: Some(60),
            remote_id: None,
        }])
        .unwrap();

    assert!(settled.moved.is_empty());
    assert_eq!(settled.dropped, [added[1].id]);
    assert!(storage.message_location(added[1].id).unwrap().is_none());
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(archive), None, 10)
            .unwrap()),
        [found[0].id]
    );
}

#[test]
fn moves_skip_what_cannot_move_and_a_final_move_keeps_remote_ids() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let bob_box = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    let added = storage
        .insert_messages(
            inbox,
            vec![
                remote_message("a", 10),
                remote_message("b", 20),
                remote_message("c", 30),
            ],
        )
        .unwrap()
        .added;
    // The target holds "b" already.
    storage
        .insert_messages(
            archive,
            vec![remote_message("b", 20), remote_message("z", 1)],
        )
        .unwrap();

    let moved = storage
        .move_messages(
            &[added[0].id, MessageId::new(9_999), added[1].id, added[0].id],
            archive,
            false,
        )
        .unwrap();

    // "a" moved (listed once per mention only if it moved), "b" is the
    // target's already, unknown ids are skipped.
    assert_eq!(moved.dropped, [added[1].id]);
    assert_eq!(moved.moved.first().map(|m| m.id), Some(added[0].id));
    assert!(storage.message_location(added[1].id).unwrap().is_none());
    let location = storage.message_location(added[0].id).unwrap().unwrap();
    assert_eq!(location.mailbox, archive);
    assert_eq!(location.remote_id.as_deref(), Some("a"));
    assert_eq!(location.uid, 3, "the next free uid of the target");
    assert_eq!(
        storage
            .refs_by_remote(archive, &strings(&["a"]))
            .unwrap()
            .len(),
        1
    );

    // Moving into the mailbox the message is in, or into another account's,
    // does nothing.
    assert!(
        storage
            .move_messages(&[added[2].id], inbox, false)
            .unwrap()
            .moved
            .is_empty()
    );
    assert!(
        storage
            .move_messages(&[added[2].id], bob_box, false)
            .unwrap()
            .moved
            .is_empty()
    );
    assert_eq!(
        storage
            .message_location(added[2].id)
            .unwrap()
            .unwrap()
            .mailbox,
        inbox
    );
    assert!(
        storage
            .move_messages(&[], archive, true)
            .unwrap()
            .moved
            .is_empty()
    );
}

#[test]
fn foreign_mailboxes_cannot_receive_copies_or_settle_moves_even_on_uid_collision() {
    let (mut storage, _, inbox, _, added) = with_three_messages();
    let other = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let foreign = add_mailbox(&mut storage, other.id, "INBOX", MailboxRole::Inbox);
    let id = added.first().unwrap().id;
    for pending in [true, false] {
        assert!(
            storage
                .copy_messages(&[id], foreign, pending)
                .unwrap()
                .is_empty()
        );
        let result = storage.move_messages(&[id], foreign, pending).unwrap();
        assert!(result.moved.is_empty() && result.dropped.is_empty());
    }
    assert!(
        storage
            .messages(MessageScope::Mailbox(foreign), None, 10)
            .unwrap()
            .is_empty()
    );
    let existing = storage
        .insert_messages(foreign, vec![remote_message("other", 1)])
        .unwrap()
        .added;
    let result = storage
        .relocate_messages(&[Relocation {
            id,
            mailbox: foreign,
            uid: Some(1),
            remote_id: Some("other".to_owned()),
        }])
        .unwrap();
    assert!(result.moved.is_empty() && result.dropped.is_empty());
    assert_eq!(
        storage.message_location(id).unwrap().unwrap().mailbox,
        inbox
    );
    assert_eq!(
        storage
            .messages(MessageScope::Mailbox(foreign), None, 10)
            .unwrap(),
        existing
    );
}

#[test]
fn pending_placeholders_never_collide_with_uids_storage_hands_out() {
    let (mut storage, _, inbox, archive, added) = with_three_messages();
    storage
        .move_messages(&[added[0].id, added[1].id], archive, true)
        .unwrap();

    let later = storage
        .insert_messages(
            archive,
            vec![remote_message("r1", 5), remote_message("r2", 6)],
        )
        .unwrap()
        .added;

    let location = |id| storage.message_location(id).unwrap().unwrap();
    assert_eq!(location(later[0].id).uid, 1);
    assert_eq!(location(later[1].id).uid, 2);
    let first = location(added[0].id).uid;
    let second = location(added[1].id).uid;
    assert_ne!(first, second);
    assert!(first > 2 && second > 2);
    // Another pending move takes a placeholder below the earlier ones.
    storage
        .move_messages(&[added[2].id], archive, true)
        .unwrap();
    let third = storage.message_location(added[2].id).unwrap().unwrap().uid;
    assert!(third < first.min(second));
    assert!(storage.newest_refs(inbox, 5).unwrap().is_empty());
}

#[test]
fn a_copy_carries_flags_keywords_thread_body_and_text_but_is_not_dirty() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let original = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                links: ThreadLinks {
                    message_id: Some("orig@x".to_owned()),
                    ..ThreadLinks::default()
                },
                priority: Some(fluxmail_proto::Priority::High),
                sensitivity: Some(fluxmail_proto::Sensitivity::CompanyConfidential),
                list_id: Some("dev.lists.example.org".to_owned()),
                unsubscribe_hint: Some(fluxmail_proto::UnsubscribeHint::OneClick),
                saved: Some(500),
                ..remote_message("orig", 10)
            }],
        )
        .unwrap()
        .added
        .remove(0);
    storage
        .set_message_body(original.id, b"raw bytes".to_vec(), "prev".to_owned())
        .unwrap();
    storage
        .set_message_text(
            original.id,
            &MessageText {
                text: "unicorn sighting".to_owned(),
                preview: "prev".to_owned(),
                has_attachments: true,
                ..MessageText::default()
            },
        )
        .unwrap();
    storage.set_flags(&[(original.id, read())], true).unwrap();
    storage
        .set_keywords(&[(original.id, strings(&["$work"]))], true)
        .unwrap();

    let copies = storage
        .copy_messages(&[original.id, MessageId::new(9_999)], archive, false)
        .unwrap();

    assert_eq!(copies.len(), 1);
    let (source, copy) = &copies[0];
    assert_eq!(*source, original.id);
    assert_ne!(copy.id, original.id);
    assert_eq!(copy.mailbox, archive);
    assert_eq!(copy.flags, read());
    assert_eq!(copy.keywords, ["$work"]);
    assert_eq!(copy.thread, original.thread);
    assert_eq!(copy.priority, original.priority);
    assert_eq!(copy.sensitivity, original.sensitivity);
    assert_eq!(copy.list_id, original.list_id);
    assert_eq!(copy.unsubscribe_hint, original.unsubscribe_hint);
    let saved = storage
        .search(
            SearchScope::Mailbox(archive),
            &SearchCriteria {
                saved_since: Some(500),
                ..SearchCriteria::default()
            },
            None,
            10,
        )
        .unwrap();
    assert_eq!(ids(&saved), [copy.id], "the save date is kept");
    assert_eq!(copy.has_attachments, Some(true));
    assert_eq!(
        storage.message_body(copy.id).unwrap().as_deref(),
        Some(&b"raw bytes"[..])
    );
    assert_eq!(
        storage.body_state(copy.id).unwrap(),
        Some(BodyState::Complete)
    );
    let location = storage.message_location(copy.id).unwrap().unwrap();
    assert_eq!(location.remote_id.as_deref(), Some("orig"));
    assert_eq!(location.uid, 1);
    assert_eq!(
        storage.dirty_messages(account.id).unwrap().len(),
        1,
        "only the source is dirty"
    );
    let found = storage
        .search(
            SearchScope::Mailbox(archive),
            &SearchCriteria {
                body: Some("unicorn".to_owned()),
                ..SearchCriteria::default()
            },
            None,
            10,
        )
        .unwrap();
    assert_eq!(ids(&found), [copy.id]);
    let thread = storage.thread(original.thread).unwrap();
    assert_eq!(thread.len(), 2, "the copy is in the conversation");

    // The target holds the message already: no second copy.
    assert!(
        storage
            .copy_messages(&[original.id], archive, false)
            .unwrap()
            .is_empty()
    );
    // A copy that waits for the server has a placeholder uid and no remote id.
    let pending = storage
        .copy_messages(&[original.id], archive, true)
        .unwrap();
    assert_eq!(pending.len(), 1);
    let location = storage.message_location(pending[0].1.id).unwrap().unwrap();
    assert_eq!(location.remote_id, None);
    assert!(location.uid > 1_000_000);
    assert_eq!(storage.newest_refs(archive, 10).unwrap().len(), 1);
}

#[test]
fn queued_operations_keep_their_order_payload_and_failures_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (ada, bob, first, second, other);
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        ada = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap()
            .id;
        bob = storage
            .insert_account(&new_account("Bob", "bob@example.com"))
            .unwrap()
            .id;
        first = storage
            .enqueue_op(ada, OpKind::Move, b"move 1".to_vec(), 100)
            .unwrap();
        other = storage
            .enqueue_op(bob, OpKind::Append, Vec::new(), 101)
            .unwrap();
        second = storage
            .enqueue_op(ada, OpKind::Expunge, vec![0, 255, 7], 102)
            .unwrap();
        assert!(first.id < other.id && other.id < second.id);
        assert_eq!((first.attempts, first.failure.clone()), (0, None));
        assert_eq!(first.kind, OpKind::Move);
        assert_eq!(first.queued_at, 100);

        assert!(storage.fail_op(first.id, "timed out").unwrap());
        assert!(storage.fail_op(first.id, "refused").unwrap());
        assert!(!storage.fail_op(OpId(9_999), "x").unwrap());
        assert!(
            storage
                .replace_op_payload(first.id, b"move remainder".to_vec())
                .unwrap()
        );
        assert!(!storage.replace_op_payload(OpId(9_999), Vec::new()).unwrap());
        assert_eq!(storage.op_mark(first.id).unwrap(), None);
        assert!(storage.set_op_mark(first.id, vec![1, 0, 2]).unwrap());
        assert!(!storage.set_op_mark(OpId(9_999), vec![1]).unwrap());
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.op_mark(first.id).unwrap(), Some(vec![1, 0, 2]));
    assert_eq!(storage.op_mark(second.id).unwrap(), None);
    let queue = storage.queued_ops(ada).unwrap();
    assert_eq!(
        queue.iter().map(|op| op.id).collect::<Vec<_>>(),
        [first.id, second.id]
    );
    assert_eq!(queue[0].payload, b"move remainder");
    assert_eq!(queue[0].attempts, 2);
    assert_eq!(queue[0].failure.as_deref(), Some("refused"));
    assert_eq!(queue[1].payload, [0, 255, 7]);
    assert_eq!(queue[1].attempts, 0);
    assert_eq!(
        storage.queued_ops(bob).unwrap(),
        std::slice::from_ref(&other)
    );

    assert!(storage.finish_op(first.id).unwrap());
    assert!(!storage.finish_op(first.id).unwrap());
    assert_eq!(storage.op_mark(first.id).unwrap(), None);
    assert_eq!(storage.queued_ops(ada).unwrap().len(), 1);
    // An operation queued after a finished one still goes last.
    let third = storage
        .enqueue_op(ada, OpKind::Delete, Vec::new(), 103)
        .unwrap();
    assert_eq!(
        storage
            .queued_ops(ada)
            .unwrap()
            .iter()
            .map(|op| op.id)
            .collect::<Vec<_>>(),
        [second.id, third.id]
    );
    assert!(storage.delete_account(ada).unwrap());
    assert!(storage.queued_ops(ada).unwrap().is_empty());
    assert_eq!(storage.queued_ops(bob).unwrap().len(), 1);
}

#[test]
fn bodies_move_from_missing_through_partial_to_complete() {
    let (mut storage, _, inbox) = with_inbox();
    let added = storage
        .insert_messages(
            inbox,
            vec![
                message(1, 10),
                message(2, 20),
                NewMessage {
                    raw: Some(b"Subject: x\r\n\r\nbody".to_vec()),
                    ..message(3, 30)
                },
            ],
        )
        .unwrap()
        .added;
    let state = |storage: &SqliteStorage, id| storage.body_state(id).unwrap();
    assert_eq!(state(&storage, added[0].id), Some(BodyState::Missing));
    assert_eq!(state(&storage, added[2].id), Some(BodyState::Complete));
    assert_eq!(state(&storage, MessageId::new(9_999)), None);

    // Text without the whole message: partial. It updates the summary.
    let summary = storage
        .set_message_text(
            added[0].id,
            &MessageText {
                text: "Dear Ada, the quarterly numbers".to_owned(),
                preview: "Dear Ada".to_owned(),
                has_attachments: true,
                ..MessageText::default()
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(summary.preview.as_deref(), Some("Dear Ada"));
    assert_eq!(summary.has_attachments, Some(true));
    assert_eq!(state(&storage, added[0].id), Some(BodyState::Partial));
    assert_eq!(storage.message_body(added[0].id).unwrap(), None);
    assert!(
        storage
            .set_message_text(
                MessageId::new(9_999),
                &MessageText {
                    text: String::new(),
                    preview: String::new(),
                    has_attachments: false,
                    ..MessageText::default()
                }
            )
            .unwrap()
            .is_none()
    );

    // The raw message later: complete, and the text stays searchable.
    storage
        .set_message_body(added[0].id, b"raw".to_vec(), "Dear Ada".to_owned())
        .unwrap();
    assert_eq!(state(&storage, added[0].id), Some(BodyState::Complete));
    let found = storage
        .search(
            SearchScope::All,
            &SearchCriteria {
                body: Some("quarterly".to_owned()),
                ..SearchCriteria::default()
            },
            None,
            10,
        )
        .unwrap();
    assert_eq!(ids(&found), [added[0].id]);

    // Messages whose raw bytes are stored but whose text is not.
    assert_eq!(
        storage.unindexed_bodies(10).unwrap(),
        [added[2].id],
        "message 1 has its text; 2 has no body; 3 has raw bytes only"
    );
    storage
        .set_message_body(added[1].id, b"raw 2".to_vec(), String::new())
        .unwrap();
    assert_eq!(
        storage.unindexed_bodies(10).unwrap(),
        [added[1].id, added[2].id]
    );
    assert_eq!(storage.unindexed_bodies(1).unwrap(), [added[1].id]);
    storage
        .set_message_text(
            added[1].id,
            &MessageText {
                text: "indexed".to_owned(),
                preview: String::new(),
                has_attachments: false,
                ..MessageText::default()
            },
        )
        .unwrap();
    assert_eq!(storage.unindexed_bodies(10).unwrap(), [added[2].id]);
    assert!(storage.unindexed_bodies(0).unwrap().is_empty());
}

#[test]
fn unpreviewed_lists_light_messages_without_preview_or_body_newest_first_in_pages() {
    let (mut storage, _, inbox) = with_inbox();
    let added = storage
        .insert_messages(
            inbox,
            vec![
                message(1, 10),
                message(2, 30),
                message(3, 20),
                // Heavy: weighs more than the cap.
                NewMessage {
                    size: 50_000,
                    ..message(4, 40)
                },
                // The server gave its preview.
                NewMessage {
                    preview: Some("From the server".to_owned()),
                    ..message(5, 50)
                },
                // Its body is stored already.
                NewMessage {
                    raw: Some(b"Subject: x\r\n\r\nbody".to_vec()),
                    ..message(6, 60)
                },
            ],
        )
        .unwrap()
        .added;
    let id = |uid: usize| added[uid - 1].id;

    assert_eq!(
        storage.unpreviewed(inbox, None, 10_000, 10).unwrap(),
        [id(2), id(3), id(1)]
    );
    assert_eq!(
        storage.unpreviewed(inbox, None, 10_000, 2).unwrap(),
        [id(2), id(3)]
    );
    assert_eq!(
        storage.unpreviewed(inbox, Some(id(3)), 10_000, 2).unwrap(),
        [id(1)]
    );
    assert!(
        storage
            .unpreviewed(inbox, Some(MessageId::new(9_999)), 10_000, 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        storage
            .unpreviewed(inbox, None, 10_000, 0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage.unpreviewed(inbox, None, 51_000, 10).unwrap()[0],
        id(4),
        "a higher cap lets the heavy one in"
    );

    storage
        .set_message_text(
            id(2),
            &MessageText {
                preview: String::new(),
                ..MessageText::default()
            },
        )
        .unwrap();
    assert_eq!(
        storage.unpreviewed(inbox, None, 10_000, 10).unwrap(),
        [id(3), id(1)],
        "a message whose text was read has its preview, empty or not"
    );
}

#[test]
fn parts_and_structures_are_cached_per_message_and_pruned_oldest_first() {
    let (mut storage, _, inbox) = with_inbox();
    let added = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 20)])
        .unwrap()
        .added;
    let (one, two) = (added[0].id, added[1].id);
    let part = |name: &str| PartId(name.to_owned());

    assert_eq!(storage.message_structure(one).unwrap(), None);
    assert!(
        storage
            .set_message_structure(one, b"tree".to_vec())
            .unwrap()
    );
    assert!(
        !storage
            .set_message_structure(one, b"tree".to_vec())
            .unwrap()
    );
    assert!(
        storage
            .set_message_structure(one, b"tree 2".to_vec())
            .unwrap()
    );
    assert!(
        !storage
            .set_message_structure(MessageId::new(9_999), b"x".to_vec())
            .unwrap()
    );
    assert_eq!(
        storage.message_structure(one).unwrap().as_deref(),
        Some(&b"tree 2"[..])
    );
    assert_eq!(storage.message_structure(two).unwrap(), None);

    assert_eq!(storage.message_part(one, &part("1.2")).unwrap(), None);
    assert!(
        storage
            .set_message_part(one, &part("1.2"), vec![1; 100])
            .unwrap()
    );
    assert!(
        storage
            .set_message_part(one, &part("2"), vec![2; 100])
            .unwrap()
    );
    assert!(
        storage
            .set_message_part(two, &part("1.2"), vec![3; 100])
            .unwrap()
    );
    assert!(
        !storage
            .set_message_part(MessageId::new(9_999), &part("1"), vec![1])
            .unwrap()
    );
    assert_eq!(
        storage.message_part(one, &part("1.2")).unwrap(),
        Some(vec![1; 100])
    );
    assert_eq!(
        storage.message_part(two, &part("1.2")).unwrap(),
        Some(vec![3; 100])
    );
    // A part cached again replaces its earlier copy.
    assert!(
        storage
            .set_message_part(one, &part("2"), vec![9; 40])
            .unwrap()
    );
    assert_eq!(
        storage.message_part(one, &part("2")).unwrap(),
        Some(vec![9; 40])
    );

    // 240 bytes held; pruning to 150 frees the oldest part (100).
    assert_eq!(storage.prune_parts(1_000).unwrap(), 0);
    assert_eq!(storage.prune_parts(150).unwrap(), 100);
    assert_eq!(storage.message_part(one, &part("1.2")).unwrap(), None);
    assert!(storage.message_part(one, &part("2")).unwrap().is_some());
    assert_eq!(storage.prune_parts(0).unwrap(), 140);
    assert_eq!(storage.message_part(two, &part("1.2")).unwrap(), None);

    // What is cached goes with the message.
    storage
        .set_message_part(two, &part("1"), vec![1; 10])
        .unwrap();
    storage.set_message_structure(two, b"t".to_vec()).unwrap();
    storage.delete_messages(&[two]).unwrap();
    assert_eq!(storage.message_part(two, &part("1")).unwrap(), None);
    assert_eq!(storage.message_structure(two).unwrap(), None);
}

fn thread_ids(threads: &[fluxmail_proto::ThreadSummary]) -> Vec<ThreadId> {
    threads.iter().map(|thread| thread.id).collect()
}

#[test]
fn a_reply_joins_the_thread_of_the_message_it_answers_in_any_mailbox() {
    let (mut storage, account, inbox) = with_inbox();
    let sent = add_mailbox(&mut storage, account.id, "Sent", MailboxRole::Sent);
    let root = storage
        .insert_messages(inbox, vec![linked("a@x", 100, &[], &[])])
        .unwrap()
        .added
        .remove(0);

    let reply = storage
        .insert_messages(sent, vec![linked("b@x", 200, &["a@x"], &["a@x"])])
        .unwrap();
    let unrelated = storage
        .insert_messages(inbox, vec![linked("c@x", 150, &["nobody@x"], &[])])
        .unwrap();

    assert_eq!(reply.added[0].thread, root.thread);
    assert!(reply.rethreaded.is_empty());
    assert_ne!(unrelated.added[0].thread, root.thread);
    assert_eq!(unrelated.added[0].thread.get(), unrelated.added[0].id.get());
    let thread = storage.thread(root.thread).unwrap();
    assert_eq!(
        ids(&thread),
        [root.id, reply.added[0].id],
        "oldest first, across folders"
    );
    let page = storage.thread_page(root.thread, root.id, None, 10).unwrap();
    assert_eq!(ids(&page), [reply.added[0].id]);
    let mut tied = linked("d@x", 201, &["a@x"], &[]);
    tied.date = 200;
    let newer = storage
        .insert_messages(inbox, vec![tied])
        .unwrap()
        .added
        .remove(0);
    assert_eq!(
        ids(&storage.thread_page(root.thread, root.id, None, 1).unwrap()),
        [newer.id]
    );
    storage.delete_messages(&[newer.id]).unwrap();
    let rest = storage
        .thread_page(root.thread, root.id, Some((newer.date, newer.id)), 1)
        .unwrap();
    assert_eq!(ids(&rest), [reply.added[0].id]);
}

#[test]
fn a_message_arriving_before_its_parent_is_found_by_the_parent() {
    let (mut storage, _, inbox) = with_inbox();
    let child = storage
        .insert_messages(
            inbox,
            vec![linked(
                "child@x",
                200,
                &["parent@x"],
                &["root@x", "parent@x"],
            )],
        )
        .unwrap()
        .added
        .remove(0);

    // The parent names the child's references; so does the root.
    let parent = storage
        .insert_messages(inbox, vec![linked("parent@x", 100, &[], &[])])
        .unwrap()
        .added
        .remove(0);
    let root = storage
        .insert_messages(inbox, vec![linked("root@x", 50, &[], &[])])
        .unwrap()
        .added
        .remove(0);

    assert_eq!(parent.thread, child.thread, "the child names the parent");
    assert_eq!(root.thread, child.thread, "and its root");
    let thread = storage.thread(child.thread).unwrap();
    assert_eq!(thread.len(), 3);
    assert_eq!(ids(&thread), [root.id, parent.id, child.id]);
    assert!(thread.iter().all(|m| m.thread == thread[0].thread));
}

#[test]
fn a_message_linking_two_threads_merges_them_into_the_lowest() {
    let (mut storage, _, inbox) = with_inbox();
    let a = storage
        .insert_messages(
            inbox,
            vec![
                linked("a@x", 10, &[], &[]),
                linked("b@x", 20, &["a@x"], &[]),
            ],
        )
        .unwrap()
        .added;
    let c = storage
        .insert_messages(
            inbox,
            vec![
                linked("c@x", 30, &[], &[]),
                linked("d@x", 40, &["c@x"], &[]),
            ],
        )
        .unwrap()
        .added;
    assert_eq!(a[0].thread, a[1].thread);
    assert_eq!(c[0].thread, c[1].thread);
    assert_ne!(a[0].thread, c[0].thread);

    let merge = storage
        .insert_messages(inbox, vec![linked("e@x", 50, &["d@x"], &["b@x", "d@x"])])
        .unwrap();

    assert_eq!(merge.added[0].thread, a[0].thread);
    let mut moved = ids(&merge.rethreaded);
    moved.sort();
    assert_eq!(
        moved,
        [c[0].id, c[1].id],
        "the messages of the higher thread moved"
    );
    assert!(merge.rethreaded.iter().all(|m| m.thread == a[0].thread));
    assert_eq!(storage.thread(a[0].thread).unwrap().len(), 5);
    assert_eq!(
        storage
            .find_thread(
                storage.accounts().unwrap()[0].id,
                &ThreadLinks {
                    in_reply_to: strings(&["c@x"]),
                    ..ThreadLinks::default()
                }
            )
            .unwrap(),
        Some(a[0].thread)
    );
}

#[test]
fn a_batch_links_its_own_messages_to_each_other() {
    let (mut storage, _, inbox) = with_inbox();

    let inserted = storage
        .insert_messages(
            inbox,
            vec![
                linked("third@x", 30, &["second@x"], &["first@x", "second@x"]),
                linked("first@x", 10, &[], &[]),
                linked("second@x", 20, &["first@x"], &["first@x"]),
            ],
        )
        .unwrap();

    let threads: std::collections::HashSet<_> = inserted.added.iter().map(|m| m.thread).collect();
    assert_eq!(threads.len(), 1);
    assert_eq!(
        threads.into_iter().next().unwrap().get(),
        inserted.added.iter().map(|m| m.id.get()).min().unwrap()
    );
    assert!(
        inserted.rethreaded.is_empty(),
        "nothing stored before changed"
    );
    assert_eq!(
        storage
            .thread(inserted.added[0].thread)
            .unwrap()
            .iter()
            .map(|m| m.subject.clone())
            .collect::<Vec<_>>(),
        ["Subject first@x", "Subject second@x", "Subject third@x"]
    );
}

#[test]
fn the_servers_thread_id_links_messages_without_headers() {
    let (mut storage, account, inbox) = with_inbox();
    let server_thread = |id: &str, date| NewMessage {
        uid: u32::try_from(date).unwrap(),
        date,
        links: ThreadLinks {
            server_thread: Some(id.to_owned()),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    };

    let added = storage
        .insert_messages(
            inbox,
            vec![
                server_thread("T1", 10),
                server_thread("T2", 20),
                server_thread("T1", 30),
            ],
        )
        .unwrap()
        .added;

    assert_eq!(added[0].thread, added[2].thread);
    assert_ne!(added[0].thread, added[1].thread);
    // Another account's messages do not join, whatever they name.
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let bob_box = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    let theirs = storage
        .insert_messages(
            bob_box,
            vec![NewMessage {
                links: ThreadLinks {
                    message_id: Some("a@x".to_owned()),
                    server_thread: Some("T1".to_owned()),
                    ..ThreadLinks::default()
                },
                ..message(1, 40)
            }],
        )
        .unwrap()
        .added;
    assert_eq!(theirs[0].thread.get(), theirs[0].id.get());
    assert_eq!(
        storage
            .find_thread(
                account.id,
                &ThreadLinks {
                    server_thread: Some("T1".to_owned()),
                    ..ThreadLinks::default()
                }
            )
            .unwrap(),
        Some(added[0].thread)
    );
    assert_eq!(
        storage
            .find_thread(account.id, &ThreadLinks::default())
            .unwrap(),
        None
    );
    assert_eq!(
        storage
            .find_thread(
                account.id,
                &ThreadLinks {
                    message_id: Some("a@x".to_owned()),
                    ..ThreadLinks::default()
                }
            )
            .unwrap(),
        None,
        "Bob's message-id is not Ada's"
    );
}

#[test]
fn threads_list_by_latest_activity_within_the_scope_and_page_by_thread() {
    let (mut storage, account, inbox) = with_inbox();
    let sent = add_mailbox(&mut storage, account.id, "Sent", MailboxRole::Sent);
    let m1 = storage
        .insert_messages(inbox, vec![linked("a@x", 100, &[], &[])])
        .unwrap()
        .added
        .remove(0);
    let m2 = storage
        .insert_messages(sent, vec![linked("b@x", 200, &["a@x"], &[])])
        .unwrap()
        .added
        .remove(0);
    let m3 = storage
        .insert_messages(inbox, vec![linked("c@x", 150, &[], &[])])
        .unwrap()
        .added
        .remove(0);
    let s1 = storage
        .insert_messages(
            inbox,
            vec![
                NewMessage {
                    links: ThreadLinks {
                        server_thread: Some("S".to_owned()),
                        ..ThreadLinks::default()
                    },
                    ..message(50, 50)
                },
                NewMessage {
                    links: ThreadLinks {
                        server_thread: Some("S".to_owned()),
                        ..ThreadLinks::default()
                    },
                    ..message(60, 60)
                },
            ],
        )
        .unwrap()
        .added;
    storage.set_flags(&[(m1.id, read())], false).unwrap();
    storage
        .set_flags(
            &[(
                s1[1].id,
                MessageFlags {
                    flagged: true,
                    ..MessageFlags::default()
                },
            )],
            false,
        )
        .unwrap();

    // The inbox sees the part of each conversation that is in it.
    let in_inbox = storage
        .threads(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(thread_ids(&in_inbox), [m3.thread, m1.thread, s1[0].thread]);
    assert_eq!(in_inbox[0].latest.id, m3.id);
    assert_eq!(
        (in_inbox[0].count, in_inbox[0].unread, in_inbox[0].flagged),
        (1, 1, false)
    );
    assert_eq!(in_inbox[1].latest.id, m1.id, "the reply lives in Sent");
    assert_eq!(
        (in_inbox[1].count, in_inbox[1].unread, in_inbox[1].flagged),
        (1, 0, true)
    );
    assert_eq!(in_inbox[2].latest.id, s1[1].id);
    assert_eq!(
        (in_inbox[2].count, in_inbox[2].unread, in_inbox[2].flagged),
        (2, 2, true)
    );

    // The role scope spans the account's other mailboxes of that role only.
    let sent_threads = storage
        .threads(MessageScope::Role(MailboxRole::Sent), None, 10)
        .unwrap();
    assert_eq!(thread_ids(&sent_threads), [m1.thread]);
    assert_eq!(sent_threads[0].latest.id, m2.id);

    // Paging continues after the last conversation of the previous page.
    let first = storage
        .threads(MessageScope::Mailbox(inbox), None, 1)
        .unwrap();
    assert_eq!(thread_ids(&first), [m3.thread]);
    let second = storage
        .threads(MessageScope::Mailbox(inbox), Some(first[0].id), 1)
        .unwrap();
    assert_eq!(thread_ids(&second), [m1.thread]);
    let third = storage
        .threads(MessageScope::Mailbox(inbox), Some(second[0].id), 10)
        .unwrap();
    assert_eq!(thread_ids(&third), [s1[0].thread]);
    assert!(
        storage
            .threads(MessageScope::Mailbox(inbox), Some(third[0].id), 10)
            .unwrap()
            .is_empty()
    );
    // A thread without messages in the scope is no anchor.
    assert!(
        storage
            .threads(MessageScope::Mailbox(sent), Some(m3.thread), 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        storage
            .threads(MessageScope::Mailbox(inbox), None, 0)
            .unwrap()
            .is_empty()
    );

    // The whole conversation, every folder, oldest first.
    assert_eq!(ids(&storage.thread(m1.thread).unwrap()), [m1.id, m2.id]);
    assert!(storage.thread(ThreadId::new(9_999)).unwrap().is_empty());
}

#[test]
fn many_threads_page_without_skipping_or_repeating() {
    let (mut storage, _, inbox) = with_inbox();
    // Conversations of three messages; ties in date are broken by id.
    let mut batch = Vec::new();
    for n in 0..60_i64 {
        let root = format!("root{n}@x");
        batch.push(linked(&root, 1_000 + n / 2, &[], &[]));
        batch.push(linked(&format!("r1-{n}@x"), 2_000 + n / 3, &[&root], &[]));
        batch.push(linked(
            &format!("r2-{n}@x"),
            3_000 + n,
            &[&format!("r1-{n}@x")],
            &[&root],
        ));
    }
    for (index, message) in batch.iter_mut().enumerate() {
        message.uid = u32::try_from(index).unwrap() + 1;
    }
    storage.insert_messages(inbox, batch).unwrap();

    let mut seen = Vec::new();
    let mut before = None;
    loop {
        let page = storage
            .threads(MessageScope::Mailbox(inbox), before, 7)
            .unwrap();
        if page.is_empty() {
            break;
        }
        before = page.last().map(|thread| thread.id);
        seen.extend(page);
    }

    assert_eq!(seen.len(), 60);
    assert!(seen.iter().all(|thread| thread.count == 3));
    let mut distinct = thread_ids(&seen);
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 60);
    assert!(
        seen.windows(2)
            .all(|pair| pair[0].latest.date >= pair[1].latest.date)
    );
}

#[test]
fn deleting_the_message_that_linked_two_threads_leaves_them_as_they_are() {
    let (mut storage, _, inbox) = with_inbox();
    let a = storage
        .insert_messages(inbox, vec![linked("a@x", 10, &[], &[])])
        .unwrap()
        .added;
    let b = storage
        .insert_messages(inbox, vec![linked("b@x", 20, &[], &[])])
        .unwrap()
        .added;
    let link = storage
        .insert_messages(inbox, vec![linked("l@x", 30, &["a@x"], &["b@x"])])
        .unwrap()
        .added;
    assert_eq!(link[0].thread, a[0].thread);

    storage.delete_messages(&[link[0].id]).unwrap();

    // A conversation is not split again; its members are still together.
    let remaining = storage
        .threads(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        ids(&storage.thread(a[0].thread).unwrap()),
        [a[0].id, b[0].id]
    );
    // And the link is gone: a reply to the deleted message finds nothing.
    assert_eq!(
        storage
            .find_thread(
                storage.accounts().unwrap()[0].id,
                &ThreadLinks {
                    in_reply_to: strings(&["l@x"]),
                    ..ThreadLinks::default()
                }
            )
            .unwrap(),
        None
    );
}

fn named(name: &str, address: &str) -> Correspondent {
    Correspondent {
        name: Some(name.to_owned()),
        address: address.to_owned(),
    }
}

fn find(storage: &SqliteStorage, scope: SearchScope, criteria: SearchCriteria) -> Vec<MessageId> {
    ids(&storage.search(scope, &criteria, None, 100).unwrap())
}

fn text(needle: &str) -> SearchCriteria {
    SearchCriteria {
        text: Some(needle.to_owned()),
        ..SearchCriteria::default()
    }
}

/// Ada's inbox and sent folder and Bob's inbox, with messages to search.
struct Corpus {
    storage: SqliteStorage,
    ada: AccountId,
    inbox: MailboxId,
    sent: MailboxId,
    bob_inbox: MailboxId,
    /// m1..m5 of the module's table, by position 0..5.
    m: Vec<MessageId>,
}

fn corpus() -> Corpus {
    let (mut storage, account, inbox) = with_inbox();
    let sent = add_mailbox(&mut storage, account.id, "Sent", MailboxRole::Sent);
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let bob_inbox = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    let make = |uid: u32, date: i64, subject: &str, from: Correspondent| NewMessage {
        uid,
        date,
        subject: subject.to_owned(),
        from: Some(from),
        ..NewMessage::default()
    };
    let m1 = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                to: vec![
                    person("ada@example.com"),
                    named("Bob \"B\"", "bob@example.com"),
                ],
                cc: vec![person("carol@example.com")],
                bcc: vec![person("dave@example.com")],
                ..make(
                    1,
                    100,
                    "Quarterly report",
                    named("Grace", "grace@example.com"),
                )
            }],
        )
        .unwrap()
        .added;
    let m2 = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                has_attachments: Some(true),
                flags: MessageFlags {
                    seen: true,
                    ..MessageFlags::default()
                },
                ..make(
                    2,
                    200,
                    "Lunch tomorrow?",
                    named("Hélène Müller", "helene@example.org"),
                )
            }],
        )
        .unwrap()
        .added;
    let m3 = storage
        .insert_messages(
            sent,
            vec![NewMessage {
                to: vec![person("grace@example.com")],
                flags: MessageFlags {
                    flagged: true,
                    ..MessageFlags::default()
                },
                ..make(1, 300, "Re: Quarterly report", person("ada@example.com"))
            }],
        )
        .unwrap()
        .added;
    let m4 = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                keywords: strings(&["$work", "$Junk"]),
                ..make(
                    3,
                    400,
                    "季度报告 summary",
                    named("张伟", "zhang@example.cn"),
                )
            }],
        )
        .unwrap()
        .added;
    let m5 = storage
        .insert_messages(
            bob_inbox,
            vec![make(
                1,
                500,
                "Quarterly numbers",
                person("grace@example.com"),
            )],
        )
        .unwrap()
        .added;
    let body = |storage: &mut SqliteStorage, id, text: &str, has_attachments| {
        storage
            .set_message_text(
                id,
                &MessageText {
                    text: text.to_owned(),
                    preview: String::new(),
                    has_attachments,
                    ..MessageText::default()
                },
            )
            .unwrap();
    };
    body(&mut storage, m1[0].id, "Revenue grew by 12 percent", false);
    body(
        &mut storage,
        m2[0].id,
        "Let's meet at noon. 100% sure & \"quoted\" text with * and OR NEAR(a b)",
        true,
    );
    body(&mut storage, m4[0].id, "本季度收入增长百分之十二", false);
    Corpus {
        storage,
        ada: account.id,
        inbox,
        sent,
        bob_inbox,
        m: vec![m1[0].id, m2[0].id, m3[0].id, m4[0].id, m5[0].id],
    }
}

#[test]
fn text_search_matches_substrings_anywhere_and_ignores_case() {
    let c = corpus();
    let (m1, m2, m3, m4, m5) = (c.m[0], c.m[1], c.m[2], c.m[3], c.m[4]);
    let all = |criteria| find(&c.storage, SearchScope::All, criteria);

    // Subject, newest first.
    assert_eq!(all(text("quarterly")), [m5, m3, m1]);
    assert_eq!(all(text("QUARTERLY")), [m5, m3, m1]);
    assert_eq!(all(text("  quarterly  ")), [m5, m3, m1], "trimmed");
    assert_eq!(
        all(text("arterly rep")),
        [m3, m1],
        "any substring of three or more"
    );
    // Sender, recipients (Cc and Bcc included), body.
    assert_eq!(all(text("grace")), [m5, m3, m1]);
    assert_eq!(all(text("carol@example")), [m1]);
    assert_eq!(all(text("dave")), [m1]);
    assert_eq!(all(text("revenue")), [m1]);
    assert_eq!(all(text("helene")), [m2]);
    assert_eq!(all(text("MÜLLER")), [m2], "non-ASCII letters fold too");
    // Chinese needs no word boundaries.
    assert_eq!(all(text("季度报告")), [m4]);
    assert_eq!(all(text("收入增长")), [m4]);
    assert_eq!(all(text("张伟")), [m4], "two characters: a plain substring");
    assert_eq!(all(text("季度")), [m4]);
    assert!(all(text("unicorn")).is_empty());
    // Nothing given is no criterion.
    assert_eq!(all(SearchCriteria::default()).len(), 5);
    assert_eq!(all(text("   ")).len(), 5);
}

#[test]
fn short_needles_are_literal_text_not_patterns() {
    let c = corpus();
    let (m1, m2, m3) = (c.m[0], c.m[1], c.m[2]);
    let all = |criteria| find(&c.storage, SearchScope::All, criteria);
    let subject = |needle: &str| SearchCriteria {
        subject: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };

    assert_eq!(all(subject("re")), [m3, m1]);
    assert_eq!(all(subject("RE")), [m3, m1], "ASCII case folds");
    assert_eq!(all(text("%")), [m2], "not a wildcard");
    assert!(all(text("_")).is_empty(), "not a wildcard");
    assert!(all(text("\\")).is_empty());
    // FTS syntax inside a longer needle is plain text as well.
    assert_eq!(all(text("\"quoted\"")), [m2]);
    assert_eq!(all(text("with * and")), [m2]);
    assert_eq!(all(text("OR NEAR(a b)")), [m2]);
    assert_eq!(all(text("100% sure & ")), [m2]);
    assert!(all(text("quarterly OR lunch")).is_empty(), "no operators");
    assert!(all(text("'; DROP TABLE messages; --")).is_empty());
    assert_eq!(all(text("\"")), [m2, m1], "a lone quote is only a quote");
    assert_eq!(c.storage.accounts().unwrap().len(), 2);
}

#[test]
fn each_text_criterion_looks_in_its_own_fields() {
    let c = corpus();
    let (m1, m2, m3, m4) = (c.m[0], c.m[1], c.m[2], c.m[3]);
    let all = |criteria| find(&c.storage, SearchScope::All, criteria);
    let from = |needle: &str| SearchCriteria {
        from: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    let to = |needle: &str| SearchCriteria {
        to: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    let subject = |needle: &str| SearchCriteria {
        subject: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    let body = |needle: &str| SearchCriteria {
        body: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };

    assert_eq!(all(from("grace@example")), [c.m[4], m1]);
    assert_eq!(all(from("Grace")), [c.m[4], m1], "the name or the address");
    assert_eq!(all(from("ada@")), [m3]);
    assert!(all(from("carol")).is_empty(), "Cc is not the sender");
    assert_eq!(all(to("bob")), [m1], "the name of a To recipient");
    assert_eq!(all(to("bob@example.com")), [m1]);
    assert_eq!(all(to("carol")), [m1], "Cc");
    assert_eq!(all(to("dave")), [m1], "Bcc");
    assert_eq!(all(to("grace@example.com")), [m3]);
    assert!(all(to("helene")).is_empty());
    assert_eq!(all(subject("report")), [m3, m1]);
    assert!(
        all(subject("revenue")).is_empty(),
        "the body is not the subject"
    );
    assert_eq!(all(body("revenue")), [m1]);
    assert_eq!(all(body("noon")), [m2]);
    assert_eq!(all(body("12")), [m1], "two characters: a plain substring");
    assert_eq!(all(body("百分之十二")), [m4]);
    assert!(
        all(body("quarterly")).is_empty(),
        "the subject is not the body"
    );
    // A message whose body was never fetched has none to match.
    assert!(all(body("Lunch")).is_empty());
    // Every given criterion must hold.
    assert_eq!(
        all(SearchCriteria {
            text: Some("report".to_owned()),
            from: Some("grace".to_owned()),
            ..SearchCriteria::default()
        }),
        [m1]
    );
    assert!(
        all(SearchCriteria {
            subject: Some("report".to_owned()),
            body: Some("noon".to_owned()),
            ..SearchCriteria::default()
        })
        .is_empty()
    );
}

#[test]
fn column_filters_combine_with_text_and_scope() {
    let c = corpus();
    let (m1, m2, m3, m4, m5) = (c.m[0], c.m[1], c.m[2], c.m[3], c.m[4]);
    let all = |criteria| find(&c.storage, SearchScope::All, criteria);

    assert_eq!(
        all(SearchCriteria {
            since: Some(200),
            ..SearchCriteria::default()
        }),
        [m5, m4, m3, m2],
        "since is inclusive"
    );
    assert_eq!(
        all(SearchCriteria {
            since: Some(200),
            before: Some(400),
            ..SearchCriteria::default()
        }),
        [m3, m2],
        "before is exclusive"
    );
    assert_eq!(
        all(SearchCriteria {
            unread: Some(false),
            ..SearchCriteria::default()
        }),
        [m2]
    );
    assert_eq!(
        all(SearchCriteria {
            unread: Some(true),
            ..SearchCriteria::default()
        }),
        [m5, m4, m3, m1]
    );
    assert_eq!(
        all(SearchCriteria {
            flagged: Some(true),
            ..SearchCriteria::default()
        }),
        [m3]
    );
    assert_eq!(
        all(SearchCriteria {
            has_attachments: Some(true),
            ..SearchCriteria::default()
        }),
        [m2]
    );
    assert_eq!(
        all(SearchCriteria {
            keyword: Some("$work".to_owned()),
            ..SearchCriteria::default()
        }),
        [m4]
    );
    for alias in ["$junk", "$JUNK"] {
        assert_eq!(
            all(SearchCriteria {
                keyword: Some(alias.to_owned()),
                ..SearchCriteria::default()
            }),
            [m4]
        );
    }
    assert!(
        all(SearchCriteria {
            keyword: Some("$wor".to_owned()),
            ..SearchCriteria::default()
        })
        .is_empty(),
        "a keyword is matched whole"
    );
    assert_eq!(
        all(SearchCriteria {
            text: Some("quarterly".to_owned()),
            unread: Some(true),
            flagged: Some(true),
            ..SearchCriteria::default()
        }),
        [m3]
    );

    // Scope.
    assert_eq!(
        find(&c.storage, SearchScope::Account(c.ada), text("quarterly")),
        [m3, m1]
    );
    assert_eq!(
        find(&c.storage, SearchScope::Mailbox(c.inbox), text("quarterly")),
        [m1]
    );
    assert_eq!(
        find(&c.storage, SearchScope::Mailbox(c.sent), text("quarterly")),
        [m3]
    );
    assert_eq!(
        find(
            &c.storage,
            SearchScope::Mailbox(c.bob_inbox),
            text("quarterly")
        ),
        [m5]
    );
    assert!(
        find(
            &c.storage,
            SearchScope::Mailbox(MailboxId::new(99)),
            text("quarterly")
        )
        .is_empty()
    );
    assert!(
        find(
            &c.storage,
            SearchScope::Account(AccountId::new(99)),
            text("quarterly")
        )
        .is_empty()
    );

    // The limit cuts the newest first; ties in date go by id, newest first.
    let limited = c
        .storage
        .search(SearchScope::All, &text("quarterly"), None, 2)
        .unwrap();
    assert_eq!(ids(&limited), [m5, m3]);
    assert!(
        c.storage
            .search(SearchScope::All, &text("quarterly"), None, 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn search_follows_changes_to_the_messages() {
    let mut c = corpus();
    let (m1, m2, m3) = (c.m[0], c.m[1], c.m[2]);

    // A new body replaces the old one in the index.
    c.storage
        .set_message_text(
            m1,
            &MessageText {
                text: "Everything changed".to_owned(),
                preview: String::new(),
                has_attachments: false,
                ..MessageText::default()
            },
        )
        .unwrap();
    let body = |needle: &str| SearchCriteria {
        body: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    assert!(find(&c.storage, SearchScope::All, body("revenue")).is_empty());
    assert_eq!(find(&c.storage, SearchScope::All, body("changed")), [m1]);

    // A moved message is found in its new mailbox only.
    c.storage.move_messages(&[m1], c.sent, false).unwrap();
    assert!(find(&c.storage, SearchScope::Mailbox(c.inbox), text("quarterly")).is_empty());
    assert_eq!(
        find(&c.storage, SearchScope::Mailbox(c.sent), text("quarterly")),
        [m3, m1]
    );

    // A deleted one is not found, nor a mailbox's messages once it is gone.
    c.storage.delete_messages(&[m2]).unwrap();
    assert!(find(&c.storage, SearchScope::All, text("lunch")).is_empty());
    c.storage.delete_mailbox(c.sent).unwrap();
    assert_eq!(
        find(&c.storage, SearchScope::All, text("quarterly")),
        [c.m[4]]
    );
    // A message made later is found at once, with its subject and people.
    c.storage
        .insert_messages(
            c.inbox,
            vec![NewMessage {
                subject: "Fresh arrival".to_owned(),
                to: vec![named("Zoë", "zoe@example.net")],
                ..message(9, 900)
            }],
        )
        .unwrap();
    assert_eq!(find(&c.storage, SearchScope::All, text("arrival")).len(), 1);
    assert_eq!(find(&c.storage, SearchScope::All, text("zoe@")).len(), 1);
}

fn identity_fields(name: &str, address: &str, is_default: bool) -> IdentityFields {
    IdentityFields {
        name: name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default,
        signature_position: fluxmail_proto::SignaturePosition::default(),
    }
}

fn defaults(storage: &SqliteStorage, account: AccountId) -> Vec<String> {
    storage
        .identities(Some(account))
        .unwrap()
        .into_iter()
        .filter(|identity| identity.is_default)
        .map(|identity| identity.address.as_str().to_owned())
        .collect()
}

#[test]
fn an_account_has_exactly_one_default_identity() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();

    // The first identity is the default whatever its fields say.
    let first = storage
        .insert_identity(ada.id, &identity_fields("Ada", "ada@example.com", false))
        .unwrap();
    assert!(first.is_default);
    assert_eq!(first.account, ada.id);
    // A later one is an alias unless it asks, and then it takes over.
    let alias = storage
        .insert_identity(
            ada.id,
            &IdentityFields {
                reply_to: Some(EmailAddress::parse("lists@example.com").unwrap()),
                signature: "-- \nAda".to_owned(),
                ..identity_fields("Ada (lists)", "ada+lists@example.com", false)
            },
        )
        .unwrap();
    assert!(!alias.is_default);
    assert_eq!(
        alias.reply_to.as_ref().unwrap().as_str(),
        "lists@example.com"
    );
    assert_eq!(alias.signature, "-- \nAda");
    assert_eq!(defaults(&storage, ada.id), ["ada@example.com"]);
    let work = storage
        .insert_identity(ada.id, &identity_fields("Ada W", "ada@work.example", true))
        .unwrap();
    assert!(work.is_default);
    assert_eq!(defaults(&storage, ada.id), ["ada@work.example"]);

    // Another account's identities are its own.
    storage
        .insert_identity(bob.id, &identity_fields("Bob", "bob@example.com", false))
        .unwrap();
    assert_eq!(defaults(&storage, bob.id), ["bob@example.com"]);
    assert_eq!(defaults(&storage, ada.id), ["ada@work.example"]);

    // Listed by account, then in the order added.
    let listed: Vec<_> = storage
        .identities(None)
        .unwrap()
        .into_iter()
        .map(|identity| identity.address.as_str().to_owned())
        .collect();
    assert_eq!(
        listed,
        [
            "ada@example.com",
            "ada+lists@example.com",
            "ada@work.example",
            "bob@example.com"
        ]
    );
    assert_eq!(storage.identities(Some(bob.id)).unwrap().len(), 1);
    assert_eq!(
        storage.identity(alias.id).unwrap(),
        Some(storage.identities(Some(ada.id)).unwrap()[1].clone())
    );
    assert_eq!(storage.identity(IdentityId::new(99)).unwrap(), None);

    // An identity of an account that does not exist is refused.
    assert!(
        storage
            .insert_identity(
                AccountId::new(99),
                &identity_fields("Eve", "eve@example.com", false)
            )
            .is_err()
    );
}

fn dkim_setup(identity: IdentityId, selector: &str) -> engine::DkimSetup {
    engine::DkimSetup {
        identity,
        domain: "example.com".to_owned(),
        selector: selector.to_owned(),
        algorithm: fluxmail_proto::DkimAlgorithm::Ed25519,
        record: "v=DKIM1; k=ed25519; p=AAAA".to_owned(),
    }
}

#[test]
fn dkim_setups_are_replaced_listed_per_account_and_deleted_with_their_identity() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let ada_default = storage
        .insert_identity(ada.id, &identity_fields("Ada", "ada@example.com", true))
        .unwrap();
    let ada_alias = storage
        .insert_identity(ada.id, &identity_fields("Ada", "ada@example.org", false))
        .unwrap();
    let bob_default = storage
        .insert_identity(bob.id, &identity_fields("Bob", "bob@example.com", true))
        .unwrap();

    assert_eq!(storage.dkim_setup(ada_default.id).unwrap(), None);
    assert!(
        storage
            .put_dkim_setup(&dkim_setup(ada_alias.id, "one"))
            .unwrap()
    );
    assert!(
        storage
            .put_dkim_setup(&dkim_setup(ada_default.id, "one"))
            .unwrap()
    );
    assert!(
        storage
            .put_dkim_setup(&dkim_setup(bob_default.id, "one"))
            .unwrap()
    );
    // The selector rotates: a second put replaces the setup.
    let rotated = engine::DkimSetup {
        algorithm: fluxmail_proto::DkimAlgorithm::Rsa,
        ..dkim_setup(ada_default.id, "two")
    };
    assert!(storage.put_dkim_setup(&rotated).unwrap());
    assert_eq!(
        storage.dkim_setup(ada_default.id).unwrap(),
        Some(rotated.clone())
    );

    // An account's setups come by identity id and leave other accounts out.
    assert_eq!(
        storage.dkim_setups(ada.id).unwrap(),
        [rotated, dkim_setup(ada_alias.id, "one")]
    );
    assert_eq!(
        storage.dkim_setups(bob.id).unwrap(),
        [dkim_setup(bob_default.id, "one")]
    );

    // A setup for an identity that does not exist is refused, not stored.
    assert!(
        !storage
            .put_dkim_setup(&dkim_setup(IdentityId::new(999), "one"))
            .unwrap()
    );

    assert!(storage.delete_dkim_setup(ada_alias.id).unwrap());
    assert!(!storage.delete_dkim_setup(ada_alias.id).unwrap());

    // Deleting the identity deletes its setup with it.
    assert!(storage.delete_identity(ada_default.id).unwrap());
    assert_eq!(storage.dkim_setup(ada_default.id).unwrap(), None);
    assert_eq!(
        storage.dkim_setups(bob.id).unwrap(),
        [dkim_setup(bob_default.id, "one")]
    );
}

#[test]
fn updating_identities_keeps_one_default_and_deleting_promotes_the_oldest() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let a = storage
        .insert_identity(ada.id, &identity_fields("A", "a@example.com", true))
        .unwrap();
    let b = storage
        .insert_identity(ada.id, &identity_fields("B", "b@example.com", false))
        .unwrap();
    let c = storage
        .insert_identity(ada.id, &identity_fields("C", "c@example.com", false))
        .unwrap();

    // Fields change, the account and the default flag stay.
    let renamed = storage
        .update_identity(
            b.id,
            &IdentityFields {
                signature: "Best, B".to_owned(),
                ..identity_fields("Bee", "b@example.com", false)
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        (renamed.name.as_str(), renamed.signature.as_str()),
        ("Bee", "Best, B")
    );
    assert_eq!(renamed.account, ada.id);
    assert!(!renamed.is_default);

    // Making another the default demotes the previous one.
    let promoted = storage
        .update_identity(c.id, &identity_fields("C", "c@example.com", true))
        .unwrap()
        .unwrap();
    assert!(promoted.is_default);
    assert_eq!(defaults(&storage, ada.id), ["c@example.com"]);
    // An account always has a default: clearing the flag of it changes nothing.
    let kept = storage
        .update_identity(c.id, &identity_fields("C", "c@example.com", false))
        .unwrap()
        .unwrap();
    assert!(kept.is_default);
    assert_eq!(defaults(&storage, ada.id), ["c@example.com"]);
    assert_eq!(
        storage
            .update_identity(
                IdentityId::new(99),
                &identity_fields("X", "x@example.com", false)
            )
            .unwrap(),
        None
    );

    // Deleting a non-default leaves the default; deleting the default hands
    // it to the oldest remaining one.
    assert!(storage.delete_identity(b.id).unwrap());
    assert_eq!(defaults(&storage, ada.id), ["c@example.com"]);
    assert!(storage.delete_identity(c.id).unwrap());
    assert_eq!(defaults(&storage, ada.id), ["a@example.com"]);
    assert!(!storage.delete_identity(c.id).unwrap());
    assert!(storage.delete_identity(a.id).unwrap());
    assert!(storage.identities(Some(ada.id)).unwrap().is_empty());
    assert!(!storage.delete_identity(a.id).unwrap());
}

fn queued(account: AccountId, compose: u64, subject: &str, queued_at: i64) -> NewOutbox {
    NewOutbox {
        compose: ComposeId(compose),
        account,
        kind: OutboxKind::Send,
        raw: format!("Subject: {subject}\r\n\r\nbody\r\n").into_bytes(),
        envelope: Envelope::new("ada@example.com", strings(&["bob@example.org"])),
        subject: subject.to_owned(),
        to: vec![named("Bob", "bob@example.org")],
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at,
        phase: OutboxPhase::Ready,
        schedule: None,
    }
}

#[test]
fn merge_history_is_atomic_scoped_and_keeps_reports_separate_from_manual_confirmation() {
    use fluxmail_proto::MergeStatus;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("merge.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let (account, ids) = account_with_inbox(&mut storage, "ada@example.com", 2);
    let mailbox = storage
        .account(account)
        .unwrap()
        .unwrap()
        .mailbox_fingerprint();
    let entry = |first, message_id: &str| {
        Some(engine::NewMerge {
            first,
            mailbox: mailbox.clone(),
            sender: "ada@example.com".into(),
            identity: IdentityId::new(1),
            message_id: message_id.into(),
        })
    };
    let mut invalid = queued(account, 1, "Bad", 100);
    invalid.to.clear();
    assert!(
        storage
            .enqueue_recorded(
                invalid,
                vec![],
                None,
                None,
                None,
                entry(None, "invalid@local")
            )
            .is_err()
    );
    assert!(storage.outbox(None).unwrap().is_empty());
    let enqueue = |storage: &mut SqliteStorage, first, message_id| {
        storage
            .enqueue_recorded(
                queued(account, 1, "Training", 100),
                vec![],
                None,
                None,
                None,
                entry(first, message_id),
            )
            .unwrap()
            .item
            .id
    };
    let first = enqueue(&mut storage, None, "one@example.com");
    let second = enqueue(&mut storage, Some(first), "two@example.com");
    let last = enqueue(&mut storage, None, "three@example.com");
    storage.finish_outbox(first, MergeStatus::Sent).unwrap();
    storage.delete_outbox(second).unwrap();
    storage.finish_outbox(last, MergeStatus::Canceled).unwrap();
    assert!(
        !storage
            .confirm_merge(account, "another mailbox", first, None, Some(123))
            .unwrap()
    );
    assert!(
        storage
            .confirm_merge(account, &mailbox, first, None, Some(123))
            .unwrap()
    );
    assert!(
        !storage
            .confirm_merge(account, &mailbox, first, None, Some(124))
            .unwrap()
    );
    let mdn = |recipient: &str| {
        format!(
            concat!(
                "Content-Type: multipart/report; boundary=x\r\n\r\n--x\r\n",
                "Content-Type: message/disposition-notification\r\n\r\n",
                "Original-Message-ID: <two@example.com>\r\nFinal-Recipient: rfc822; {}\r\n",
                "Disposition: manual-action/MDN-sent-manually; displayed\r\n\r\n--x--\r\n",
            ),
            recipient
        )
        .into_bytes()
    };
    storage
        .set_message_body(ids[0], mdn("elsewhere@example.org"), String::new())
        .unwrap();
    assert!(
        !storage
            .merge_history(account, &mailbox, Some(last))
            .unwrap()
            .unwrap()
            .rows[1]
            .receipt
    );
    storage
        .set_message_body(ids[1], mdn("bob@example.org"), String::new())
        .unwrap();
    let mut bounce = message(3, 145);
    bounce.raw=Some(concat!(
        "Content-Type: multipart/report; boundary=x\r\n\r\n--x\r\n",
        "Content-Type: message/delivery-status\r\n\r\nReporting-MTA: dns; mx.example\r\n\r\n",
        "Final-Recipient: rfc822; bob@example.org\r\nAction: failed\r\nStatus: 5.1.1\r\n\r\n",
        "--x\r\nContent-Type: text/rfc822-headers\r\n\r\nMessage-ID: <one@example.com>\r\n\r\n--x--\r\n"
    ).as_bytes().to_vec());
    let inbox = storage
        .mailboxes(Some(account))
        .unwrap()
        .first()
        .unwrap()
        .mailbox
        .id;
    storage.insert_messages(inbox, vec![bounce]).unwrap();
    drop(storage);
    let mut storage = SqliteStorage::open(&path).unwrap();
    assert!(
        storage
            .merge_history(account, "other", None)
            .unwrap()
            .is_none()
    );
    let newest = storage
        .merge_history(account, &mailbox, None)
        .unwrap()
        .unwrap();
    assert!(newest.has_older);
    assert_eq!(newest.rows[0].status, MergeStatus::Canceled);
    let prior = storage
        .merge_history(account, &mailbox, Some(newest.batch))
        .unwrap()
        .unwrap();
    assert!(!prior.has_older);
    assert_eq!(prior.batch, first);
    assert_eq!(prior.rows.len(), 2);
    assert_eq!(prior.rows[0].status, MergeStatus::Sent);
    assert_eq!(prior.rows[0].confirmed_at, Some(123));
    assert!(prior.rows[0].bounced && !prior.rows[0].receipt);
    assert_eq!(prior.rows[1].status, MergeStatus::Unknown);
    assert_eq!(prior.rows[1].confirmed_at, None);
    assert!(prior.rows[1].receipt && !prior.rows[1].bounced);
    storage.delete_account(account).unwrap();
    assert!(
        storage
            .merge_history(account, &mailbox, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_outbox_keeps_everything_needed_to_send_or_save_in_order() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();

    let mut dsn = Envelope::new(
        "ada@example.com",
        strings(&["bob@example.org", "carol@example.net"]),
    )
    .with_dsn(DsnRequest {
        notify: DsnNotify::On {
            success: true,
            failure: true,
            delay: false,
        },
        ret: Some(DsnReturn::Headers),
        envelope_id: Some("env-1".to_owned()),
    })
    .with_require_tls();
    dsn.stored_parts = vec![
        StoredPart {
            message: MessageId::new(8),
            part: PartId("2".to_owned()),
            start: 120,
            end: 5_000,
        },
        StoredPart {
            message: MessageId::new(8),
            part: PartId("3".to_owned()),
            start: 5_100,
            end: 9_000,
        },
    ];
    let late = storage
        .enqueue_outbox(NewOutbox {
            kind: OutboxKind::SaveDraft,
            envelope: dsn.clone(),
            replaces: Some(MessageId::new(5)),
            reply_of: Some(MessageId::new(6)),
            forward_of: Some(MessageId::new(7)),
            ..queued(ada.id, 1, "Draft", 200)
        })
        .unwrap();
    assert_eq!(late.item.state, OutboxState::Queued);
    assert_eq!(late.item.compose, ComposeId(1));
    assert_eq!(late.item.account, ada.id);
    assert_eq!(late.item.kind, OutboxKind::SaveDraft);
    assert_eq!(late.item.subject, "Draft");
    assert_eq!(late.item.to, vec![named("Bob", "bob@example.org")]);
    assert_eq!(late.item.queued_at, 200);
    assert_eq!(late.envelope, dsn);
    let reopened = storage.outbox_entry(late.item.id).unwrap().unwrap();
    assert_eq!(reopened.envelope.stored_parts, dsn.stored_parts);
    assert_eq!(
        (late.replaces, late.reply_of, late.forward_of),
        (
            Some(MessageId::new(5)),
            Some(MessageId::new(6)),
            Some(MessageId::new(7))
        )
    );
    assert_eq!(late.attempts, 0);

    // The mark stays, whatever phase the entry goes through afterwards.
    assert!(!late.uncertain);
    storage.set_outbox_uncertain(late.item.id).unwrap();
    storage.set_outbox_uncertain(OutboxId::new(99)).unwrap();
    storage
        .set_outbox_progress(late.item.id, None, Some(&OutboxPhase::Submitting))
        .unwrap();
    let late = storage
        .set_outbox_progress(late.item.id, None, Some(&late.phase))
        .unwrap()
        .unwrap();
    assert!(late.uncertain);
    assert_eq!(late.envelope, dsn);

    let early = storage
        .enqueue_outbox(queued(ada.id, 2, "Earlier", 100))
        .unwrap();
    let tie = storage
        .enqueue_outbox(queued(ada.id, 3, "Tied", 100))
        .unwrap();
    let theirs = storage
        .enqueue_outbox(queued(bob.id, 4, "Bob's", 150))
        .unwrap();
    assert!(early.item.id != late.item.id && tie.item.id != early.item.id);

    // Oldest first, ties by id, whatever the order of insertion.
    fn order(storage: &SqliteStorage, account: Option<AccountId>) -> Vec<OutboxId> {
        storage
            .outbox(account)
            .unwrap()
            .into_iter()
            .map(|entry| entry.item.id)
            .collect()
    }
    assert_eq!(
        order(&storage, None),
        [early.item.id, tie.item.id, theirs.item.id, late.item.id]
    );
    assert_eq!(
        order(&storage, Some(ada.id)),
        [early.item.id, tie.item.id, late.item.id]
    );
    assert_eq!(order(&storage, Some(bob.id)), [theirs.item.id]);

    assert_eq!(
        storage.outbox_entry(late.item.id).unwrap(),
        Some(late.clone())
    );
    assert_eq!(storage.outbox_entry(OutboxId::new(99)).unwrap(), None);
    assert_eq!(
        storage.outbox_raw(late.item.id).unwrap().unwrap(),
        b"Subject: Draft\r\n\r\nbody\r\n"
    );
    assert_eq!(storage.outbox_raw(OutboxId::new(99)).unwrap(), None);

    // A message for an account that does not exist is refused.
    assert!(
        storage
            .enqueue_outbox(queued(AccountId::new(99), 5, "Nobody's", 1))
            .is_err()
    );

    assert!(storage.delete_outbox(early.item.id).unwrap());
    assert!(!storage.delete_outbox(early.item.id).unwrap());
    assert_eq!(
        order(&storage, None),
        [tie.item.id, theirs.item.id, late.item.id]
    );
    assert_eq!(storage.outbox_raw(early.item.id).unwrap(), None);
}

#[test]
fn an_outbox_entry_keeps_what_becomes_of_the_message_it_forwards() {
    use fluxmail_engine::Filing;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let entry = storage
        .enqueue_outbox(queued(ada.id, 1, "Forwarded", 10))
        .unwrap();
    assert_eq!(entry.filing, None);
    let filing = Filing {
        message: MessageId::new(5),
        from: MailboxId::new(1),
        to: None,
    };
    assert!(
        storage
            .set_outbox_filing(entry.item.id, Some(filing))
            .unwrap()
    );
    storage
        .set_outbox_progress(
            entry.item.id,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitting),
        )
        .unwrap();
    drop(storage);

    let mut storage = SqliteStorage::open(&path).unwrap();
    let kept = storage.outbox_entry(entry.item.id).unwrap().unwrap();
    assert_eq!(kept.filing, Some(filing));
    assert_eq!(kept.phase, OutboxPhase::Submitting);
    assert!(storage.set_outbox_filing(entry.item.id, None).unwrap());
    let cleared = storage.outbox_entry(entry.item.id).unwrap().unwrap();
    assert_eq!(cleared.filing, None);
    assert_eq!(cleared.phase, OutboxPhase::Submitting);
    assert!(!storage.set_outbox_filing(OutboxId::new(99), None).unwrap());
}

#[test]
fn an_outbox_entry_that_reached_some_recipients_says_so_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let entry = storage.enqueue_outbox(queued(ada.id, 1, "Hi", 10)).unwrap();
    assert!(!entry.item.accepted && !entry.item.partial);
    storage
        .set_outbox_recipients(entry.item.id, &["later@example.org".to_owned()])
        .unwrap();
    drop(storage);

    let mut storage = SqliteStorage::open(&path).unwrap();
    let kept = storage.outbox_entry(entry.item.id).unwrap().unwrap();
    assert_eq!(kept.envelope.recipients, ["later@example.org"]);
    assert!(kept.item.accepted && kept.item.partial);
    let sent = storage
        .set_outbox_progress(entry.item.id, None, Some(&OutboxPhase::Submitted))
        .unwrap()
        .unwrap();
    assert!(sent.item.accepted && !sent.item.partial);
}

#[test]
fn outbox_copies_keep_their_text_and_state_and_go_with_the_entry() {
    use fluxmail_engine::{CopyState, NewCopy};
    use fluxmail_proto::{BlindCopy, BlindCopyState};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let copy = |who: &str| NewCopy {
        recipient: who.to_owned(),
        raw: format!("for {who}").into_bytes(),
    };
    let entry = storage
        .enqueue_outbox_copies(
            queued(ada.id, 1, "Hi", 10),
            vec![copy("dave@example.net"), copy("carol@example.net")],
        )
        .unwrap();
    let id = entry.item.id;
    let other = storage.enqueue_outbox(queued(ada.id, 2, "Yo", 20)).unwrap();
    assert!(other.copies.is_empty() && other.item.undelivered.is_empty());

    let refusal = Failure::new(FailureKind::Unavailable, "no such user").with_status("5.1.1");
    storage
        .set_outbox_copy(id, "dave@example.net", &CopyState::Refused(refusal.clone()))
        .unwrap();
    storage
        .set_outbox_copy(id, "carol@example.net", &CopyState::Submitting)
        .unwrap();
    // While the entry is worked on, an answer is awaited; after that, it is
    // lost.
    let shown = |storage: &SqliteStorage| -> Vec<BlindCopy> {
        let listed = storage.outbox(None).unwrap();
        assert_eq!(listed.first(), storage.outbox_entry(id).unwrap().as_ref());
        listed.first().unwrap().item.undelivered.clone()
    };
    let expected = |carol| {
        [
            BlindCopy {
                address: "dave@example.net".to_owned(),
                state: BlindCopyState::Refused(refusal.clone()),
            },
            BlindCopy {
                address: "carol@example.net".to_owned(),
                state: carol,
            },
        ]
    };
    storage.set_outbox_state(id, &OutboxState::Working).unwrap();
    assert_eq!(shown(&storage), expected(BlindCopyState::Waiting));
    storage.set_outbox_state(id, &OutboxState::Queued).unwrap();
    drop(storage);

    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(shown(&storage), expected(BlindCopyState::Unconfirmed));
    assert_eq!(
        storage.outbox_copy_raw(id, "dave@example.net").unwrap(),
        Some(b"for dave@example.net".to_vec())
    );
    assert_eq!(
        storage.outbox_copy_raw(id, "bob@example.org").unwrap(),
        None
    );

    let held = CopyState::Held {
        until: 1_800_000_000,
        limited: 2,
    };
    let entry = storage
        .set_outbox_copy(id, "carol@example.net", &held)
        .unwrap()
        .unwrap();
    assert!(entry.copies.iter().any(|copy| copy.state == held));
    assert_eq!(shown(&storage), expected(BlindCopyState::Waiting));
    // The server has the message as soon as one copy arrived.
    assert!(!entry.item.accepted);
    let entry = storage
        .set_outbox_copy(id, "carol@example.net", &CopyState::Delivered)
        .unwrap()
        .unwrap();
    assert!(entry.item.accepted);

    for (who, state) in [
        ("dave@example.net", CopyState::Discarded),
        ("carol@example.net", CopyState::Delivered),
    ] {
        storage.set_outbox_copy(id, who, &state).unwrap();
    }
    assert!(shown(&storage).is_empty());
    assert!(storage.delete_outbox(id).unwrap());
    assert_eq!(
        storage.outbox_copy_raw(id, "dave@example.net").unwrap(),
        None
    );
    assert_eq!(
        storage
            .set_outbox_copy(id, "dave@example.net", &CopyState::Waiting)
            .unwrap(),
        None
    );
}

#[test]
fn outbox_states_count_attempts_and_keep_the_failure() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let entry = storage.enqueue_outbox(queued(ada.id, 1, "Hi", 10)).unwrap();
    let id = entry.item.id;

    let working = storage
        .set_outbox_state(id, &OutboxState::Working)
        .unwrap()
        .unwrap();
    assert_eq!(working.item.state, OutboxState::Working);
    assert_eq!(working.attempts, 1);
    // The state it has already is no write and no attempt.
    let same = storage
        .set_outbox_state(id, &OutboxState::Working)
        .unwrap()
        .unwrap();
    assert_eq!(same.attempts, 1);

    let failure = Failure::new(FailureKind::Unavailable, "connection refused");
    let failed = storage
        .set_outbox_state(id, &OutboxState::Failed(failure.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(failed.item.state, OutboxState::Failed(failure.clone()));
    assert_eq!(failed.attempts, 1);
    assert_eq!(
        storage.outbox_entry(id).unwrap().unwrap().item.state,
        OutboxState::Failed(failure)
    );

    // Each time it is tried again counts.
    storage.set_outbox_state(id, &OutboxState::Queued).unwrap();
    let again = storage
        .set_outbox_state(id, &OutboxState::Working)
        .unwrap()
        .unwrap();
    assert_eq!(again.attempts, 2);
    // Failing with another text is a change.
    storage
        .set_outbox_state(
            id,
            &OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "no")),
        )
        .unwrap();
    assert_eq!(
        storage.outbox_entry(id).unwrap().unwrap().item.state,
        OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "no"))
    );
    assert_eq!(
        storage
            .set_outbox_state(OutboxId::new(99), &OutboxState::Working)
            .unwrap(),
        None
    );
    // The raw bytes are never rewritten by state changes.
    assert_eq!(
        storage.outbox_raw(id).unwrap().unwrap(),
        b"Subject: Hi\r\n\r\nbody\r\n"
    );
}

#[test]
fn outbox_acceptance_and_receipt_origin_survive_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let original = MessageId::new(11);
    let id = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let id = storage
            .enqueue_outbox(NewOutbox {
                receipt_for: Some(original),
                ..queued(account.id, 1, "receipt", 0)
            })
            .unwrap()
            .item
            .id;
        storage
            .set_outbox_progress(
                id,
                Some(&OutboxState::Working),
                Some(&engine::OutboxPhase::Submitting),
            )
            .unwrap();
        storage
            .set_outbox_progress(id, None, Some(&engine::OutboxPhase::Submitted))
            .unwrap();
        id
    };
    let storage = SqliteStorage::open(&path).unwrap();
    let entry = storage.outbox_entry(id).unwrap().unwrap();
    assert_eq!(entry.phase, engine::OutboxPhase::Submitted);
    assert_eq!(entry.receipt_for, Some(original));
    assert_eq!(entry.item.state, OutboxState::Working);
    assert_eq!(entry.attempts, 1);
}

#[test]
fn a_staged_submission_copy_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let phase = engine::OutboxPhase::Staged {
        copy: engine::OutboxCopy::Imap {
            mailbox: MailboxId::new(3),
            validity: 7,
            first: 40,
            uid: Some(42),
        },
        submitting: true,
    };
    let id = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let id = storage
            .enqueue_outbox(queued(account.id, 1, "staged", 0))
            .unwrap()
            .item
            .id;
        storage
            .set_outbox_progress(id, Some(&OutboxState::Working), Some(&phase))
            .unwrap();
        id
    };
    let storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.outbox_entry(id).unwrap().unwrap().phase, phase);
}

#[test]
fn a_returned_message_keeps_the_local_copy_without_an_active_hold_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (id, raw) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let draft = queued(account.id, 1, "Returned", 10);
        let raw = draft.raw.clone();
        let id = storage.enqueue_outbox(draft).unwrap().item.id;
        storage
            .set_outbox_progress(id, Some(&OutboxState::Returned), Some(&OutboxPhase::Ready))
            .unwrap();
        (id, raw)
    };
    let storage = SqliteStorage::open(&path).unwrap();
    let item = storage.outbox_entry(id).unwrap().unwrap().item;
    assert_eq!(item.state, OutboxState::Returned);
    assert!(item.undo.is_none() && item.scheduled.is_none());
    assert!(!item.accepted);
    assert_eq!(storage.outbox_raw(id).unwrap().unwrap(), raw);
}

#[test]
fn outbox_undo_deadlines_and_cancellation_survive_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let expected = [
        (
            OutboxPhase::UndoWindow { until: 20 },
            SendUndo {
                until: 20,
                on_server: false,
                cancellation_requested: false,
            },
        ),
        (
            OutboxPhase::LocalHold {
                until: 21,
                limited: 0,
            },
            SendUndo {
                until: 21,
                on_server: false,
                cancellation_requested: false,
            },
        ),
        (
            OutboxPhase::ServerPending {
                submission: "remote-5".to_owned(),
                until: 22,
                cancel: true,
                return_to_editor: true,
            },
            SendUndo {
                until: 22,
                on_server: true,
                cancellation_requested: true,
            },
        ),
    ];
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        for (compose, (phase, undo)) in (1..).zip(&expected) {
            let initial = OutboxPhase::UndoWindow { until: undo.until };
            let entry = storage
                .enqueue_outbox(NewOutbox {
                    phase: initial.clone(),
                    ..queued(account.id, compose, "Delayed", 10)
                })
                .unwrap();
            assert_eq!(entry.phase, initial);
            assert_eq!(entry.item.state, OutboxState::Queued);
            if entry.phase != *phase {
                storage
                    .set_outbox_progress(entry.item.id, None, Some(phase))
                    .unwrap();
            }
        }
    }

    let storage = SqliteStorage::open(&path).unwrap();
    let actual: Vec<_> = storage
        .outbox(None)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.phase, entry.item.undo))
        .collect();
    assert_eq!(actual, expected.map(|(phase, undo)| (phase, Some(undo))));
}

#[test]
fn a_scheduled_send_keeps_its_time_through_its_phases_and_a_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let schedule = Schedule {
        at: 500,
        server_hold: true,
    };
    let shown = |on_server, cancelable| Scheduled {
        at: 500,
        on_server,
        cancelable,
        cancellation_requested: false,
    };
    let (held, pending, plain) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let first = storage
            .enqueue_outbox(NewOutbox {
                phase: OutboxPhase::UndoWindow { until: 500 },
                schedule: Some(schedule),
                ..queued(account.id, 1, "Later", 10)
            })
            .unwrap();
        // Held at first as an undo window is: on this device, and cancelable.
        assert_eq!(first.schedule, Some(schedule));
        assert_eq!(first.item.scheduled, Some(shown(false, true)));
        assert_eq!(first.item.undo, None);

        let held = first.item.id;
        storage
            .set_outbox_progress(held, None, Some(&OutboxPhase::ServerHeld { until: 500 }))
            .unwrap();
        let pending = storage
            .enqueue_outbox(NewOutbox {
                phase: OutboxPhase::UndoWindow { until: 500 },
                schedule: Some(schedule),
                ..queued(account.id, 2, "Later", 11)
            })
            .unwrap()
            .item
            .id;
        storage
            .set_outbox_progress(
                pending,
                None,
                Some(&OutboxPhase::ServerPending {
                    submission: "remote-1".to_owned(),
                    until: 500,
                    cancel: true,
                    return_to_editor: false,
                }),
            )
            .unwrap();
        let plain = storage
            .enqueue_outbox(NewOutbox {
                phase: OutboxPhase::UndoWindow { until: 30 },
                ..queued(account.id, 3, "Undo", 12)
            })
            .unwrap();
        assert_eq!(plain.schedule, None);
        assert_eq!(plain.item.scheduled, None);
        (held, pending, plain.item.id)
    };

    let storage = SqliteStorage::open(&path).unwrap();
    let held = storage.outbox_entry(held).unwrap().unwrap();
    assert_eq!(held.schedule, Some(schedule));
    assert_eq!(held.phase, OutboxPhase::ServerHeld { until: 500 });
    assert_eq!(held.item.scheduled, Some(shown(true, false)));
    assert_eq!(held.item.undo, None);
    let pending = storage.outbox_entry(pending).unwrap().unwrap();
    assert_eq!(
        pending.item.scheduled,
        Some(Scheduled {
            cancellation_requested: true,
            ..shown(true, true)
        })
    );
    let plain = storage.outbox_entry(plain).unwrap().unwrap();
    assert_eq!(
        plain.item.undo,
        Some(SendUndo {
            until: 30,
            on_server: false,
            cancellation_requested: false,
        })
    );
    assert_eq!(plain.item.scheduled, None);
}

#[test]
fn marking_a_mailbox_read_changes_only_its_unread_messages_and_marks_none_dirty() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, account, inbox) = with_inbox_on_disk(&dir);
    let archive = upsert(
        &mut storage,
        account.id,
        &record("Archive", MailboxRole::Archive),
    )
    .mailbox
    .id;
    let stored = storage
        .insert_messages(inbox, (1..=3).map(|uid| message(uid, 10)).collect())
        .unwrap()
        .added;
    let elsewhere = storage
        .insert_messages(archive, vec![message(1, 10)])
        .unwrap()
        .added;
    // One is already read here, and that is still to reach the server.
    let flagged = MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    };
    storage.set_flags(&[(stored[0].id, flagged)], true).unwrap();

    let changed = storage.mark_mailbox_read(inbox).unwrap();

    let mut expected = [stored[1].id, stored[2].id];
    expected.sort();
    let mut got = ids(&changed);
    got.sort();
    assert_eq!(got, expected);
    assert!(changed.iter().all(|summary| summary.flags.seen));
    // The mark is the server's to learn from a queued operation, not a dirty flag.
    let dirty = storage.dirty_messages(account.id).unwrap();
    assert_eq!(
        dirty.iter().map(|d| d.id).collect::<Vec<_>>(),
        [stored[0].id]
    );
    let refs = storage.newest_refs(inbox, 10).unwrap();
    assert!(refs.iter().all(|r| r.flags.seen));
    assert_eq!(
        refs.iter().find(|r| r.id == stored[0].id).unwrap().flags,
        flagged
    );
    let other = storage.newest_refs(archive, 10).unwrap();
    assert_eq!(ids_of_refs(&other), [elsewhere[0].id]);
    assert!(!other[0].flags.seen);

    // Nothing left unread: nothing is answered or written.
    let before = observer.version();
    assert!(storage.mark_mailbox_read(inbox).unwrap().is_empty());
    assert_eq!(observer.version(), before);
}

#[test]
fn unread_messages_lists_the_unread_of_a_folder_a_role_and_a_view() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, _observer, account, inbox) = with_inbox_on_disk(&dir);
    let archive = upsert(
        &mut storage,
        account.id,
        &record("Archive", MailboxRole::Archive),
    )
    .mailbox
    .id;
    let stored = storage
        .insert_messages(inbox, (1..=3).map(|uid| message(uid, 10)).collect())
        .unwrap()
        .added;
    let filed = storage
        .insert_messages(archive, vec![message(1, 10)])
        .unwrap()
        .added;
    let read = MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    };
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    storage
        .set_flags(
            &[
                (stored[0].id, read),
                (stored[1].id, starred),
                (filed[0].id, starred),
            ],
            false,
        )
        .unwrap();

    let unread_inbox = [stored[1].id, stored[2].id];
    assert_eq!(
        storage
            .unread_messages(MessageScope::Mailbox(inbox))
            .unwrap(),
        unread_inbox
    );
    assert_eq!(
        storage
            .unread_messages(MessageScope::Role(MailboxRole::Inbox))
            .unwrap(),
        unread_inbox
    );
    // Starred and read is left out; starred and unread in any folder is in.
    assert_eq!(
        storage
            .unread_messages(MessageScope::View(MailView::Starred))
            .unwrap(),
        [stored[1].id, filed[0].id]
    );
}

fn ids_of_refs(refs: &[engine::MessageRef]) -> Vec<MessageId> {
    refs.iter().map(|r| r.id).collect()
}

#[test]
fn outbox_reopens_rows_written_before_undo_send() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (ready, submitted) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let ready = storage
            .enqueue_outbox(queued(account.id, 1, "Ready", 10))
            .unwrap();
        let submitted = storage
            .enqueue_outbox(queued(account.id, 2, "Submitted", 11))
            .unwrap();
        (ready.item.id, submitted.item.id)
    };
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "UPDATE outbox SET envelope = json_remove(envelope, '$.phase') WHERE id = ?1",
                [ready.get()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE outbox SET envelope = json_set(envelope, '$.phase', 'submitted') WHERE id = ?1",
                [submitted.get()],
            )
            .unwrap();
    }

    let storage = SqliteStorage::open(&path).unwrap();
    let ready = storage.outbox_entry(ready).unwrap().unwrap();
    let submitted = storage.outbox_entry(submitted).unwrap().unwrap();
    assert_eq!(ready.phase, OutboxPhase::Ready);
    assert_eq!(submitted.phase, OutboxPhase::Submitted);
    assert_eq!(ready.item.undo, None);
    assert_eq!(submitted.item.undo, None);
}

fn new_key(scheme: CryptoScheme, fingerprint: &str, addresses: &[&str]) -> NewKey {
    NewKey {
        scheme,
        fingerprint: fingerprint.to_owned(),
        addresses: strings(addresses),
        names: strings(&["Grace Hopper <grace@example.com>"]),
        secret: false,
        account: None,
        created: 1_000,
        expires: Some(9_000),
        origin: KeyOrigin::Imported,
        protected: false,
        pending: false,
        revoked: false,
        public: vec![1, 2, 3],
    }
}

#[test]
fn keys_keep_public_material_and_are_found_by_fingerprint_and_address() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();

    let theirs = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "abcd 1234".replace(' ', "").as_str(),
            &["Grace@Example.com"],
        ))
        .unwrap();
    // Fingerprints are kept uppercase, addresses lowercase.
    assert_eq!(theirs.info.fingerprint, "ABCD1234");
    assert_eq!(theirs.info.addresses, ["grace@example.com"]);
    assert_eq!(theirs.public, [1, 2, 3]);
    assert_eq!(theirs.info.names, ["Grace Hopper <grace@example.com>"]);
    assert!(!theirs.info.secret);
    assert_eq!(
        (theirs.info.created, theirs.info.expires),
        (1_000, Some(9_000))
    );
    assert_eq!(theirs.info.origin, KeyOrigin::Imported);
    assert_eq!(theirs.info.account, None);

    let own = storage
        .put_key(NewKey {
            secret: true,
            account: Some(ada.id),
            origin: KeyOrigin::Generated,
            expires: None,
            public: vec![9, 9],
            ..new_key(
                CryptoScheme::OpenPgp,
                "FFFF0000",
                &["ada@example.com", "ada@work.example"],
            )
        })
        .unwrap();
    assert!(own.info.secret);
    assert_eq!(own.info.account, Some(ada.id));
    assert_eq!(own.info.expires, None);
    let cert = storage
        .put_key(new_key(
            CryptoScheme::Smime,
            "ABCD1234",
            &["grace@example.com"],
        ))
        .unwrap();
    assert!(
        cert.info.id != theirs.info.id,
        "the scheme is part of the identity"
    );

    // Listed in the order added, public material left out.
    let listed = storage.keys().unwrap();
    assert_eq!(
        listed.iter().map(|key| key.id).collect::<Vec<_>>(),
        [theirs.info.id, own.info.id, cert.info.id]
    );
    assert_eq!(storage.key(own.info.id).unwrap(), Some(own.clone()));
    assert_eq!(storage.key(KeyId::new(99)).unwrap(), None);

    // By fingerprint, case-insensitively, within a scheme.
    assert_eq!(
        storage
            .key_by_fingerprint(CryptoScheme::OpenPgp, "abcd1234")
            .unwrap(),
        Some(theirs.clone())
    );
    assert_eq!(
        storage
            .key_by_fingerprint(CryptoScheme::Smime, "AbCd1234")
            .unwrap(),
        Some(cert.clone())
    );
    assert_eq!(
        storage
            .key_by_fingerprint(CryptoScheme::OpenPgp, "nope")
            .unwrap(),
        None
    );

    // By address, case-insensitively; secret keys first, then in the order added.
    fn for_address(
        storage: &SqliteStorage,
        address: &str,
        scheme: Option<CryptoScheme>,
    ) -> Vec<KeyId> {
        storage
            .keys_for_address(address, scheme)
            .unwrap()
            .into_iter()
            .map(|key| key.info.id)
            .collect()
    }
    assert_eq!(
        for_address(&storage, "GRACE@example.com", None),
        [theirs.info.id, cert.info.id]
    );
    assert_eq!(
        for_address(&storage, "grace@example.com", Some(CryptoScheme::Smime)),
        [cert.info.id]
    );
    assert_eq!(
        for_address(&storage, "ada@work.example", None),
        [own.info.id]
    );
    assert!(for_address(&storage, "nobody@example.com", None).is_empty());
    // A secret key sorts ahead of public ones for the same address.
    let public_ada = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "1111AAAA",
            &["ada@example.com"],
        ))
        .unwrap();
    assert_eq!(
        for_address(&storage, "ada@example.com", None),
        [own.info.id, public_ada.info.id]
    );
}

#[test]
fn putting_a_key_again_updates_it_in_place() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let first = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "AAAA",
            &["grace@example.com"],
        ))
        .unwrap();
    let other = storage
        .put_key(new_key(CryptoScheme::OpenPgp, "BBBB", &["bob@example.com"]))
        .unwrap();

    let again = storage
        .put_key(NewKey {
            addresses: strings(&["grace@example.com", "g@example.org"]),
            secret: true,
            account: Some(ada.id),
            expires: None,
            public: vec![7],
            ..new_key(CryptoScheme::OpenPgp, "aaaa", &[])
        })
        .unwrap();
    assert_eq!(again.info.id, first.info.id, "the same key keeps its id");
    assert_eq!(again.info.addresses, ["grace@example.com", "g@example.org"]);
    assert!(again.info.secret);
    assert_eq!(again.info.account, Some(ada.id));
    assert_eq!(again.info.expires, None);
    assert_eq!(again.public, [7]);
    assert_eq!(storage.keys().unwrap().len(), 2);
    assert_eq!(storage.key(first.info.id).unwrap(), Some(again));
    assert_eq!(storage.key(other.info.id).unwrap(), Some(other));
    // A key of an account that does not exist is refused.
    assert!(
        storage
            .put_key(NewKey {
                account: Some(AccountId::new(99)),
                ..new_key(CryptoScheme::OpenPgp, "CCCC", &[])
            })
            .is_err()
    );
}

#[test]
fn replacing_a_pending_key_pair_with_its_certificate_keeps_its_id_and_flags() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let pending = storage
        .put_key(NewKey {
            secret: true,
            account: Some(ada.id),
            origin: KeyOrigin::Generated,
            protected: true,
            pending: true,
            public: vec![1],
            ..new_key(CryptoScheme::Smime, "5151", &[])
        })
        .unwrap();
    assert!(pending.info.pending && pending.info.protected);
    let other = storage
        .put_key(new_key(CryptoScheme::Smime, "7777", &["bob@example.com"]))
        .unwrap();

    let issued = storage
        .replace_key(
            pending.info.id,
            NewKey {
                secret: true,
                account: Some(ada.id),
                origin: KeyOrigin::Generated,
                protected: true,
                pending: false,
                public: vec![2, 2],
                ..new_key(CryptoScheme::Smime, "c3c3", &["ada@example.com"])
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(issued.info.id, pending.info.id);
    assert_eq!(issued.info.fingerprint, "C3C3");
    assert_eq!(issued.info.addresses, ["ada@example.com"]);
    assert!(issued.info.protected && !issued.info.pending);
    assert_eq!(storage.key(pending.info.id).unwrap(), Some(issued));
    assert_eq!(storage.keys().unwrap().len(), 2);
    assert!(
        storage
            .key_by_fingerprint(CryptoScheme::Smime, "5151")
            .unwrap()
            .is_none()
    );

    // Another key of the scheme already has that fingerprint.
    let taken = storage.replace_key(
        pending.info.id,
        new_key(CryptoScheme::Smime, "7777", &["ada@example.com"]),
    );
    assert!(matches!(taken, Err(StorageError::Duplicate)));
    assert_eq!(storage.key(other.info.id).unwrap(), Some(other));
    // No key has that id.
    assert_eq!(
        storage
            .replace_key(KeyId::new(99), new_key(CryptoScheme::Smime, "9999", &[]))
            .unwrap(),
        None
    );
}

#[test]
fn a_key_revoked_in_place_stays_revoked_with_its_id_and_the_persons_verdict() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let own = NewKey {
        secret: true,
        account: Some(ada.id),
        origin: KeyOrigin::Generated,
        public: vec![1],
        ..new_key(CryptoScheme::OpenPgp, "ADA1", &["ada@example.com"])
    };
    let held = storage.put_key(own.clone()).unwrap();
    assert!(!held.info.revoked);
    storage.set_key_verified(held.info.id, Some(5)).unwrap();

    let revoked = storage
        .replace_key(
            held.info.id,
            NewKey {
                revoked: true,
                public: vec![1, 2],
                ..own.clone()
            },
        )
        .unwrap()
        .unwrap();
    assert!(revoked.info.revoked);
    assert_eq!(revoked.info.id, held.info.id);
    assert_eq!(
        revoked.info.verification,
        KeyVerification::Verified { at: 5 }
    );
    // What a reader gets is what was stored, not what the writer answered.
    assert_eq!(storage.key(held.info.id).unwrap(), Some(revoked));
    assert!(storage.keys().unwrap()[0].revoked);
    assert!(
        storage
            .keys_for_address("ada@example.com", Some(CryptoScheme::OpenPgp))
            .unwrap()[0]
            .info
            .revoked
    );
}

fn peer(account: AccountId, address: &str, key: Option<KeyId>, seen: i64) -> AutocryptPeer {
    AutocryptPeer {
        account,
        address: address.to_owned(),
        key,
        last_seen: seen,
        autocrypt_timestamp: seen - 5,
        prefer_encrypt: true,
        gossip_key: None,
        gossip_timestamp: 0,
    }
}

#[test]
fn autocrypt_peers_are_per_account_and_address_and_let_go_of_deleted_keys() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let key = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "AAAA",
            &["grace@example.com"],
        ))
        .unwrap();

    assert_eq!(
        storage.autocrypt_peer(ada.id, "grace@example.com").unwrap(),
        None
    );
    let stored = peer(ada.id, "Grace@Example.com", Some(key.info.id), 100);
    storage.put_autocrypt_peer(&stored).unwrap();
    // The address is compared case-insensitively; it is kept lowercase.
    let found = storage
        .autocrypt_peer(ada.id, "GRACE@example.com")
        .unwrap()
        .unwrap();
    assert_eq!(found.address, "grace@example.com");
    assert_eq!(found.key, Some(key.info.id));
    assert_eq!((found.last_seen, found.autocrypt_timestamp), (100, 95));
    assert!(found.prefer_encrypt);
    // Another account has learned nothing.
    assert_eq!(
        storage.autocrypt_peer(bob.id, "grace@example.com").unwrap(),
        None
    );

    // A later state replaces the earlier one.
    storage
        .put_autocrypt_peer(&AutocryptPeer {
            prefer_encrypt: false,
            ..peer(ada.id, "grace@example.com", Some(key.info.id), 200)
        })
        .unwrap();
    let found = storage
        .autocrypt_peer(ada.id, "grace@example.com")
        .unwrap()
        .unwrap();
    assert_eq!((found.last_seen, found.prefer_encrypt), (200, false));

    // The account and the key must exist.
    assert!(
        storage
            .put_autocrypt_peer(&peer(AccountId::new(99), "x@example.com", None, 1))
            .is_err()
    );
    assert!(
        storage
            .put_autocrypt_peer(&peer(ada.id, "x@example.com", Some(KeyId::new(99)), 1))
            .is_err()
    );
    assert_eq!(
        storage.autocrypt_peer(ada.id, "x@example.com").unwrap(),
        None
    );

    // Deleting the key leaves the peer, without a key.
    assert!(storage.delete_key(key.info.id).unwrap());
    assert!(!storage.delete_key(key.info.id).unwrap());
    let found = storage
        .autocrypt_peer(ada.id, "grace@example.com")
        .unwrap()
        .unwrap();
    assert_eq!(found.key, None);
    assert_eq!(found.last_seen, 200);
    assert!(storage.keys().unwrap().is_empty());
}

#[test]
fn deleting_an_account_deletes_its_identities_outbox_operations_peers_and_secret_keys() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    for account in [ada.id, bob.id] {
        storage
            .insert_identity(account, &identity_fields("Me", "me@example.com", true))
            .unwrap();
        storage
            .enqueue_outbox(queued(account, 1, "Hi", 10))
            .unwrap();
        storage
            .enqueue_op(account, OpKind::Expunge, vec![1], 10)
            .unwrap();
        storage
            .mark_downloaded(account, &strings(&["u1"]), 10)
            .unwrap();
        storage
            .put_autocrypt_peer(&peer(account, "grace@example.com", None, 5))
            .unwrap();
    }
    let own = storage
        .put_key(NewKey {
            secret: true,
            account: Some(ada.id),
            ..new_key(CryptoScheme::OpenPgp, "AAAA", &["ada@example.com"])
        })
        .unwrap();
    let theirs = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "BBBB",
            &["grace@example.com"],
        ))
        .unwrap();

    assert!(storage.delete_account(ada.id).unwrap());
    assert!(storage.identities(Some(ada.id)).unwrap().is_empty());
    assert!(storage.outbox(Some(ada.id)).unwrap().is_empty());
    assert!(storage.queued_ops(ada.id).unwrap().is_empty());
    assert!(storage.downloaded_uidls(ada.id).unwrap().is_empty());
    assert_eq!(
        storage.autocrypt_peer(ada.id, "grace@example.com").unwrap(),
        None
    );
    // The account's own key goes with it; a correspondent's stays.
    assert_eq!(storage.key(own.info.id).unwrap(), None);
    assert!(storage.key(theirs.info.id).unwrap().is_some());
    // Bob's are untouched.
    assert_eq!(storage.identities(Some(bob.id)).unwrap().len(), 1);
    assert_eq!(storage.outbox(Some(bob.id)).unwrap().len(), 1);
    assert_eq!(storage.queued_ops(bob.id).unwrap().len(), 1);
    assert_eq!(storage.downloaded_uidls(bob.id).unwrap().len(), 1);
    assert!(
        storage
            .autocrypt_peer(bob.id, "grace@example.com")
            .unwrap()
            .is_some()
    );
}

fn authority(name: &str, sha256: &str) -> engine::Authority {
    engine::Authority {
        der: name.as_bytes().to_vec(),
        info: CertificateInfo {
            sha256: sha256.to_owned(),
            subject: format!("CN={name}"),
            issuer: "CN=Root".to_owned(),
            not_before: 1_000,
            not_after: 2_000,
            names: vec![format!("{name}.example.com")],
            public_key_sha256: None,
        },
    }
}

fn pin(host: &str, port: u16, sha256: &str) -> CertificatePin {
    CertificatePin {
        host: host.to_owned(),
        port,
        kind: fluxmail_proto::PinKind::Certificate,
        sha256: sha256.to_owned(),
    }
}

#[test]
fn a_new_database_has_no_proxy_authorities_or_pins() {
    let storage = SqliteStorage::open_in_memory().unwrap();

    assert_eq!(storage.network().unwrap(), engine::StoredNetwork::default());
}

#[test]
fn the_proxy_is_replaced_in_place_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let socks = Proxy {
        kind: ProxyKind::Socks5,
        host: "proxy.example.com".to_owned(),
        port: 1080,
        username: Some("ada".to_owned()),
    };
    let tunnel = Proxy {
        kind: ProxyKind::HttpConnect,
        host: "10.0.0.2".to_owned(),
        port: 8080,
        username: None,
    };
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        storage.set_proxy(Some(&socks)).unwrap();
        assert_eq!(storage.network().unwrap().proxy, Some(socks.clone()));
        storage.set_proxy(Some(&tunnel)).unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.network().unwrap().proxy, Some(tunnel));

    // Removing it twice is not an error: there is nothing left to remove.
    storage.set_proxy(None).unwrap();
    storage.set_proxy(None).unwrap();
    assert_eq!(storage.network().unwrap().proxy, None);
    storage.set_proxy(Some(&socks)).unwrap();
    assert_eq!(storage.network().unwrap().proxy, Some(socks));
}

#[test]
fn authorities_keep_the_order_they_were_added_in_and_are_updated_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let first_digest = "AA".repeat(32);
    let second_digest = "BB".repeat(32);
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        storage
            .put_authority(&authority("first", &first_digest))
            .unwrap();
        storage
            .put_authority(&authority("second", &second_digest))
            .unwrap();
        // The same fingerprint (in any case) is the same authority: its
        // details are replaced and its place stays.
        let mut again = authority("first again", &first_digest.to_lowercase());
        again.info.not_after = 3_000;
        storage.put_authority(&again).unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    let held = storage.network().unwrap().authorities;
    assert_eq!(held.len(), 2);
    assert_eq!(held[0].der, b"first again");
    assert_eq!(held[0].info.sha256, first_digest);
    assert_eq!(held[0].info.subject, "CN=first again");
    assert_eq!(held[0].info.not_after, 3_000);
    assert_eq!(held[0].info.names, ["first again.example.com"]);
    assert_eq!(held[1], authority("second", &second_digest));

    assert!(
        storage
            .delete_authority(&first_digest.to_lowercase())
            .unwrap()
    );
    assert!(!storage.delete_authority(&first_digest).unwrap());
    assert_eq!(
        storage.network().unwrap().authorities,
        [authority("second", &second_digest)]
    );
}

#[test]
fn a_server_keeps_several_pins_and_each_can_go_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let old = "11".repeat(32);
    let new = "22".repeat(32);
    let key = CertificatePin {
        kind: fluxmail_proto::PinKind::PublicKey,
        ..pin("mail.example.com", 993, &old)
    };
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        storage
            .put_pin(&pin("mail.example.com", 993, &old))
            .unwrap();
        storage
            .put_pin(&pin("mail.example.com", 465, &old))
            .unwrap();
        storage
            .put_pin(&pin("mail.example.com", 993, &new.to_lowercase()))
            .unwrap();
        // The same pin again changes nothing; the same digest as a key is another pin.
        storage
            .put_pin(&pin("mail.example.com", 993, &old))
            .unwrap();
        storage.put_pin(&key).unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(
        storage.network().unwrap().pins,
        [
            pin("mail.example.com", 993, &old),
            pin("mail.example.com", 465, &old),
            pin("mail.example.com", 993, &new),
            key.clone(),
        ]
    );

    assert!(
        storage
            .delete_pin_digest("mail.example.com", 993, &old.to_lowercase())
            .unwrap()
    );
    assert!(
        !storage
            .delete_pin_digest("mail.example.com", 993, &"99".repeat(32))
            .unwrap()
    );
    assert_eq!(storage.network().unwrap().pins.len(), 2);

    assert!(storage.delete_pin("mail.example.com", 993).unwrap());
    assert!(!storage.delete_pin("mail.example.com", 993).unwrap());
    assert!(!storage.delete_pin("other.example.com", 465).unwrap());
    assert_eq!(
        storage.network().unwrap().pins,
        [pin("mail.example.com", 465, &old)]
    );
}

#[test]
fn network_options_and_account_proxies_are_kept_and_follow_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let options = engine::NetworkOptions {
        mode: fluxmail_proto::ProxyMode::System,
        bypass: vec![".example.com".to_owned(), "10.0.0.0/8".to_owned()],
        revocation: fluxmail_proto::RevocationPolicy::Off,
    };
    let route = fluxmail_proto::ProxyRoute::Proxy(Proxy {
        kind: ProxyKind::Socks4,
        host: "proxy.example.com".to_owned(),
        port: 1080,
        username: Some("ada".to_owned()),
    });
    let ada;
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        ada = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        storage.set_network_options(&options).unwrap();
        storage.set_account_proxy(ada.id, Some(&route)).unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    let held = storage.network().unwrap();
    assert_eq!(held.options, options);
    assert_eq!(
        held.account_proxies,
        [fluxmail_proto::AccountProxy {
            account: ada.id,
            route: route.clone(),
        }]
    );

    storage
        .set_account_proxy(ada.id, Some(&fluxmail_proto::ProxyRoute::Direct))
        .unwrap();
    assert_eq!(
        storage.network().unwrap().account_proxies[0].route,
        fluxmail_proto::ProxyRoute::Direct
    );
    storage.set_account_proxy(ada.id, Some(&route)).unwrap();
    assert!(storage.delete_account(ada.id).unwrap());
    assert!(storage.network().unwrap().account_proxies.is_empty());
    assert_eq!(storage.network().unwrap().options, options);
}

#[test]
fn smime_trust_keeps_authorities_in_order_and_one_trust_per_certificate_and_address() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let first = "AA".repeat(32);
    let second = "BB".repeat(32);
    let trust = |fingerprint: &str, address: &str| TrustedCertificate {
        fingerprint: fingerprint.to_owned(),
        address: address.to_owned(),
    };
    {
        let mut storage = SqliteStorage::open(&path).unwrap();
        assert_eq!(
            storage.smime_trust().unwrap(),
            engine::StoredSmimeTrust::default()
        );
        storage
            .put_smime_authority(&authority("first", &first))
            .unwrap();
        storage
            .put_smime_authority(&authority("second", &second))
            .unwrap();
        // The same authority again keeps its place and takes the new details.
        let mut again = authority("first again", &first.to_lowercase());
        again.info.not_after = 3_000;
        storage.put_smime_authority(&again).unwrap();

        storage
            .put_smime_trust(&trust(&first, "bob@example.com"))
            .unwrap();
        storage
            .put_smime_trust(&trust(&first, "carol@example.com"))
            .unwrap();
        // The same pair twice is one trust.
        storage
            .put_smime_trust(&trust(&first, "bob@example.com"))
            .unwrap();
    }

    let mut storage = SqliteStorage::open(&path).unwrap();
    let held = storage.smime_trust().unwrap();
    assert_eq!(held.authorities.len(), 2);
    assert_eq!(held.authorities[0].der, b"first again");
    assert_eq!(held.authorities[0].info.sha256, first);
    assert_eq!(held.authorities[0].info.not_after, 3_000);
    assert_eq!(held.authorities[1], authority("second", &second));
    assert_eq!(
        held.certificates,
        [
            trust(&first, "bob@example.com"),
            trust(&first, "carol@example.com")
        ]
    );
    // The TLS authorities of the network settings are another set.
    assert!(storage.network().unwrap().authorities.is_empty());

    assert!(
        !storage
            .delete_smime_trust(&second, "bob@example.com")
            .unwrap()
    );
    assert!(
        storage
            .delete_smime_trust(&first, "bob@example.com")
            .unwrap()
    );
    assert!(
        storage
            .delete_smime_authority(&first.to_lowercase())
            .unwrap()
    );
    assert!(!storage.delete_smime_authority(&first).unwrap());
    let held = storage.smime_trust().unwrap();
    assert_eq!(held.authorities, [authority("second", &second)]);
    assert_eq!(held.certificates, [trust(&first, "carol@example.com")]);
}

#[test]
fn directories_get_ids_in_order_and_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let fields = |host: &str, bind_dn: Option<&str>| engine::DirectoryFields {
        name: format!("Directory at {host}"),
        host: host.to_owned(),
        port: 636,
        security: Security::Tls,
        base_dn: "dc=example,dc=com".to_owned(),
        bind_dn: bind_dn.map(str::to_owned),
        client_certificate: None,
        search: fluxmail_proto::DirectorySearch::default(),
    };
    let (one, two) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        assert!(storage.directories().unwrap().is_empty());
        let one = storage
            .insert_directory(&fields(
                "one.example.com",
                Some("cn=reader,dc=example,dc=com"),
            ))
            .unwrap();
        let two = storage
            .insert_directory(&fields("two.example.com", None))
            .unwrap();
        assert_ne!(one.id, two.id);
        (one, two)
    };

    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.directories().unwrap(), [one.clone(), two.clone()]);
    assert_eq!(storage.directory(two.id).unwrap(), Some(two.clone()));
    assert_eq!(one.security, Security::Tls);
    assert_eq!(one.bind_dn.as_deref(), Some("cn=reader,dc=example,dc=com"));
    assert_eq!(two.bind_dn, None);

    assert!(storage.delete_directory(one.id).unwrap());
    assert!(!storage.delete_directory(one.id).unwrap());
    assert_eq!(storage.directory(one.id).unwrap(), None);
    assert_eq!(storage.directories().unwrap(), [two]);
    // An id is not handed out again.
    let three = storage
        .insert_directory(&fields("three.example.com", None))
        .unwrap();
    assert!(three.id > one.id);
}

#[test]
fn a_directorys_search_settings_and_certificate_survive_a_reopen_and_old_rows_have_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let search = fluxmail_proto::DirectorySearch {
        result_limit: Some(300),
        filter: Some("(|(cn=*%s*)(proxyAddresses=smtp:%s))".to_owned()),
        attributes: vec![
            "proxyAddresses".to_owned(),
            "userCertificate;binary".to_owned(),
        ],
    };
    let kept = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        storage
            .insert_directory(&engine::DirectoryFields {
                name: "Corp".to_owned(),
                host: "ldap.example.com".to_owned(),
                port: 636,
                security: Security::Tls,
                base_dn: "dc=example,dc=com".to_owned(),
                bind_dn: None,
                client_certificate: Some(fluxmail_proto::KeyId::new(7)),
                search: search.clone(),
            })
            .unwrap()
    };
    assert_eq!(kept.search, search);
    assert_eq!(kept.client_certificate, Some(fluxmail_proto::KeyId::new(7)));

    // A row written before the settings existed has only the old columns.
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO directories (name, host, port, security, base_dn, bind_dn)
             VALUES ('Old', 'old.example.com', 389, '\"start_tls\"', 'dc=old', NULL)",
            [],
        )
        .unwrap();
    let storage = SqliteStorage::open(&path).unwrap();
    let all = storage.directories().unwrap();
    assert_eq!(all[0], kept);
    assert_eq!(all[1].security, Security::StartTls);
    assert_eq!(all[1].search, fluxmail_proto::DirectorySearch::default());
    assert_eq!(all[1].client_certificate, None);
}

#[test]
fn network_settings_survive_deleting_every_account() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    storage
        .put_pin(&pin("mail.example.com", 993, &"33".repeat(32)))
        .unwrap();

    assert!(storage.delete_account(ada.id).unwrap());

    assert_eq!(storage.network().unwrap().pins.len(), 1);
}

#[test]
fn an_html_signature_is_kept_replaced_and_cleared() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let first = storage
        .insert_identity(
            ada.id,
            &IdentityFields {
                signature: "Ada\nhttps://ada.example".to_owned(),
                signature_html: Some(
                    "<b>Ada</b><br><a href=\"https://ada.example\">site</a>".to_owned(),
                ),
                ..identity_fields("Ada", "ada@example.com", true)
            },
        )
        .unwrap();
    let stored = storage.identities(Some(ada.id)).unwrap();
    assert_eq!(stored, std::slice::from_ref(&first));
    assert_eq!(
        stored[0].signature_html.as_deref(),
        Some("<b>Ada</b><br><a href=\"https://ada.example\">site</a>")
    );

    let replaced = storage
        .update_identity(
            first.id,
            &IdentityFields {
                signature: "Best".to_owned(),
                signature_html: Some("<i>Best</i>".to_owned()),
                ..identity_fields("Ada", "ada@example.com", true)
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(replaced.signature_html.as_deref(), Some("<i>Best</i>"));
    assert_eq!(storage.identity(first.id).unwrap().unwrap(), replaced);

    let cleared = storage
        .update_identity(
            first.id,
            &IdentityFields {
                signature: "Best".to_owned(),
                ..identity_fields("Ada", "ada@example.com", true)
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(cleared.signature_html, None);
    assert_eq!(
        storage.identity(first.id).unwrap().unwrap().signature_html,
        None
    );
}

#[test]
fn object_ids_find_the_accounts_settled_messages_in_any_mailbox() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let spam = add_mailbox(&mut storage, account.id, "Spam", MailboxRole::Junk);
    let other = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let other_inbox = upsert(&mut storage, other.id, &record("INBOX", MailboxRole::Inbox))
        .mailbox
        .id;
    let with_id = |uid: u32, email_id: &str| NewMessage {
        email_id: Some(email_id.to_owned()),
        ..message(uid, i64::from(uid))
    };
    let in_inbox = storage
        .insert_messages(
            inbox,
            vec![with_id(1, "E1"), message(2, 2), with_id(3, "E3")],
        )
        .unwrap()
        .added;
    storage
        .insert_messages(archive, vec![with_id(1, "E1")])
        .unwrap();
    storage
        .insert_messages(other_inbox, vec![with_id(1, "E1")])
        .unwrap();

    let found = storage
        .refs_by_email_id(account.id, &strings(&["E1", "E3", "E9"]))
        .unwrap();
    let homes = |found: &[fluxmail_engine::ObjectRef], email_id: &str| {
        let mut homes: Vec<MailboxId> = found
            .iter()
            .filter(|found| found.email_id == email_id)
            .map(|found| found.mailbox)
            .collect();
        homes.sort_by_key(|home| home.get());
        homes
    };
    // The other account's copy of E1 and the message without an id are not
    // found, nor is an id nothing holds.
    assert_eq!(found.len(), 3);
    assert_eq!(homes(&found, "E1"), [inbox, archive]);
    assert_eq!(homes(&found, "E3"), [inbox]);
    assert!(
        storage
            .refs_by_email_id(account.id, &[])
            .unwrap()
            .is_empty()
    );

    // A copy not settled yet has no uid on the server to be found by; a
    // settled one keeps the object id.
    storage
        .copy_messages(&[in_inbox[0].id], spam, true)
        .unwrap();
    let found = storage
        .refs_by_email_id(account.id, &strings(&["E1"]))
        .unwrap();
    assert_eq!(homes(&found, "E1"), [inbox, archive]);
    let copies = storage
        .copy_messages(&[in_inbox[0].id], spam, false)
        .unwrap();
    let found = storage
        .refs_by_email_id(account.id, &strings(&["E1"]))
        .unwrap();
    assert_eq!(homes(&found, "E1"), [inbox, archive, spam]);
    assert!(found.iter().any(|found| found.id == copies[0].0));
}

#[test]
fn object_id_lookups_answer_batches_larger_than_one_statement() {
    let (mut storage, account, inbox) = with_inbox();
    let batch: Vec<NewMessage> = (0..1_000)
        .map(|n| NewMessage {
            email_id: Some(format!("id-{n}")),
            ..message(n + 1, i64::from(n))
        })
        .collect();
    let ids: Vec<String> = (0..1_000).map(|n| format!("id-{n}")).collect();
    storage.insert_messages(inbox, batch).unwrap();

    let found = storage.refs_by_email_id(account.id, &ids).unwrap();

    assert_eq!(found.len(), 1_000);
}

#[test]
fn shared_mailboxes_and_their_rights_are_recorded_and_forgotten() {
    let (mut storage, account, _inbox) = with_inbox();
    add_mailbox(&mut storage, account.id, "Shared/Team", MailboxRole::Other);
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    add_mailbox(&mut storage, bob.id, "Shared/Team", MailboxRole::Other);
    let rights = MailboxRights {
        read: true,
        insert: true,
        ..MailboxRights::default()
    };
    let access = vec![
        MailboxAccess {
            remote: "Shared/Team".to_owned(),
            shared: true,
            rights: Some(rights),
        },
        // A mailbox the account no longer has is not an error.
        MailboxAccess {
            remote: "Gone".to_owned(),
            shared: true,
            rights: None,
        },
    ];
    let team = |storage: &SqliteStorage, account: AccountId| {
        storage
            .mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .find(|stored| stored.remote == "Shared/Team")
            .unwrap()
            .mailbox
    };

    assert!(storage.set_mailbox_access(account.id, &access).unwrap());

    let shared = team(&storage, account.id);
    assert!(shared.shared);
    assert_eq!(shared.rights, Some(rights));
    let inbox = storage
        .mailboxes(Some(account.id))
        .unwrap()
        .into_iter()
        .find(|stored| stored.remote == "INBOX")
        .unwrap()
        .mailbox;
    assert!(!inbox.shared);
    assert_eq!(inbox.rights, None);
    // Another account's mailbox of the same name is its own.
    assert!(!team(&storage, bob.id).shared);

    // The same again changes nothing; so does a listing that stays as it
    // was, while one that renames the role keeps what the account may do.
    assert!(!storage.set_mailbox_access(account.id, &access).unwrap());
    upsert(
        &mut storage,
        account.id,
        &record("Shared/Team", MailboxRole::Archive),
    );
    assert_eq!(team(&storage, account.id).rights, Some(rights));

    // A listing that does not name it any more makes it the account's own.
    assert!(storage.set_mailbox_access(account.id, &[]).unwrap());
    let own = team(&storage, account.id);
    assert!(!own.shared);
    assert_eq!(own.rights, None);
    assert!(!storage.set_mailbox_access(account.id, &[]).unwrap());
}

#[test]
fn a_snippet_marks_the_match_and_escapes_the_rest_as_html() {
    let mut c = corpus();
    let (m1, m2, m5) = (c.m[0], c.m[1], c.m[4]);
    c.storage
        .set_message_text(
            m5,
            &MessageText {
                text: "<script>alert(1)</script> pay the invoice & oblige".to_owned(),
                preview: String::new(),
                has_attachments: false,
                ..MessageText::default()
            },
        )
        .unwrap();
    let snippets = |criteria: SearchCriteria, ids: &[MessageId]| {
        c.storage.search_snippets(&criteria, ids).unwrap()
    };

    // The body, escaped: nothing of the message becomes markup but the mark.
    assert_eq!(
        snippets(text("invoice"), &[m5]),
        [(
            m5,
            "&lt;script&gt;alert(1)&lt;/script&gt; pay the <mark>invoice</mark> &amp; oblige"
                .to_owned()
        )]
    );
    // The subject when that is where it matches; case as stored.
    let [(id, excerpt)] = snippets(text("QUARTERLY"), &[m1]).try_into().unwrap();
    assert_eq!(id, m1);
    assert!(excerpt.contains("<mark>Quarterly</mark>"), "{excerpt}");
    // A criterion for one field looks only there.
    let [(_, excerpt)] = snippets(
        SearchCriteria {
            body: Some("revenue".to_owned()),
            ..SearchCriteria::default()
        },
        &[m1],
    )
    .try_into()
    .unwrap();
    assert!(excerpt.contains("<mark>Revenue</mark>"), "{excerpt}");
    // Characters FTS cares about in the text are plain text.
    let [(_, excerpt)] = snippets(text("100% sure & "), &[m2]).try_into().unwrap();
    assert!(excerpt.contains("<mark>"), "{excerpt}");
    assert!(excerpt.contains("&amp;"), "{excerpt}");
    assert!(!excerpt.contains(" & "), "{excerpt}");
    // Chinese, with no word boundaries to mark by.
    let m4 = c.m[3];
    let [(_, excerpt)] = snippets(text("收入增长"), &[m4]).try_into().unwrap();
    assert!(excerpt.contains("<mark>"), "{excerpt}");

    // Only the ids asked for; none without a match.
    assert!(snippets(text("invoice"), &[m1, m2]).is_empty());
    assert_eq!(snippets(text("grace"), &[m1, m5, m2]).len(), 2);
    assert!(snippets(text("invoice"), &[]).is_empty());
    // Under three characters the trigram index cannot mark; no text, no mark.
    assert!(snippets(text("in"), &[m5]).is_empty());
    assert!(snippets(SearchCriteria::default(), &[m5]).is_empty());
    assert!(snippets(text("   "), &[m5]).is_empty());
}

/// An account with an inbox of `count` messages; their ids.
fn account_with_inbox(
    storage: &mut SqliteStorage,
    address: &str,
    count: u32,
) -> (AccountId, Vec<MessageId>) {
    let account = storage.insert_account(&new_account("", address)).unwrap();
    let inbox = upsert(storage, account.id, &record("INBOX", MailboxRole::Inbox));
    let messages = storage
        .insert_messages(
            inbox.mailbox.id,
            (1..=count)
                .map(|uid| message(uid, 10 * i64::from(uid)))
                .collect(),
        )
        .unwrap()
        .added;
    (account.id, ids(&messages))
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn the_junk_filter_counts_each_message_once_and_moves_the_counts_when_it_is_learned_again() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let (ada, ada_messages) = account_with_inbox(&mut storage, "ada@example.com", 3);
    let (bob, bob_messages) = account_with_inbox(&mut storage, "bob@example.com", 1);
    let asked = words(&["prize", "agenda", "never"]);
    let counts = |storage: &SqliteStorage, account| {
        let model = storage.junk_filter(account, &asked).unwrap();
        let held = |token: &str| model.tokens.get(token).copied();
        (
            (model.junk_messages, model.ham_messages),
            held("prize"),
            held("agenda"),
            held("never"),
        )
    };
    assert_eq!(counts(&storage, ada), ((0, 0), None, None, None));

    assert!(
        storage
            .train_junk(ada, ada_messages[0], true, &words(&["prize", "agenda"]))
            .unwrap()
    );
    assert!(
        storage
            .train_junk(ada, ada_messages[1], true, &words(&["prize"]))
            .unwrap()
    );
    assert!(
        storage
            .train_junk(ada, ada_messages[2], false, &words(&["agenda"]))
            .unwrap()
    );
    assert_eq!(
        counts(&storage, ada),
        (
            (2, 1),
            Some(engine::TokenCounts { junk: 2, ham: 0 }),
            Some(engine::TokenCounts { junk: 1, ham: 1 }),
            None
        )
    );

    // The same learning again counts nothing twice.
    storage
        .train_junk(ada, ada_messages[0], true, &words(&["prize", "agenda"]))
        .unwrap();
    assert_eq!(counts(&storage, ada).0, (2, 1));
    assert_eq!(
        counts(&storage, ada).1,
        Some(engine::TokenCounts { junk: 2, ham: 0 })
    );

    // Learned as the other kind, and from other tokens, the first message
    // takes back what it counted. A token no message holds any more is gone.
    storage
        .train_junk(ada, ada_messages[1], false, &words(&["never"]))
        .unwrap();
    assert_eq!(
        counts(&storage, ada),
        (
            (1, 2),
            Some(engine::TokenCounts { junk: 1, ham: 0 }),
            Some(engine::TokenCounts { junk: 1, ham: 1 }),
            Some(engine::TokenCounts { junk: 0, ham: 1 })
        )
    );
    storage
        .train_junk(ada, ada_messages[0], false, &words(&["agenda"]))
        .unwrap();
    assert_eq!(
        counts(&storage, ada),
        (
            (0, 3),
            None,
            Some(engine::TokenCounts { junk: 0, ham: 2 }),
            Some(engine::TokenCounts { junk: 0, ham: 1 })
        )
    );
    assert_eq!(
        storage.junk_training(ada_messages[0]).unwrap(),
        Some(engine::JunkTraining {
            junk: false,
            tokens: words(&["agenda"]),
        })
    );

    // Another account's filter is its own, and so are its messages: one
    // that does not belong to the account is not learned at all.
    assert_eq!(counts(&storage, bob), ((0, 0), None, None, None));
    assert!(
        !storage
            .train_junk(bob, ada_messages[0], true, &words(&["prize"]))
            .unwrap()
    );
    assert!(
        !storage
            .train_junk(ada, bob_messages[0], true, &words(&["prize"]))
            .unwrap()
    );
    assert_eq!(storage.junk_training(bob_messages[0]).unwrap(), None);
    assert_eq!(counts(&storage, bob), ((0, 0), None, None, None));
    assert_eq!(counts(&storage, ada).0, (0, 3));
}

#[test]
fn a_restored_junk_training_counts_as_it_did_before_the_last_one() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let (ada, messages) = account_with_inbox(&mut storage, "ada@example.com", 1);
    let asked = words(&["prize", "agenda"]);
    let counts = |storage: &SqliteStorage| {
        let model = storage.junk_filter(ada, &asked).unwrap();
        (
            (model.junk_messages, model.ham_messages),
            model.tokens.get("prize").copied(),
            model.tokens.get("agenda").copied(),
        )
    };
    // Nothing was learned, so there is nothing to put back.
    assert!(
        !storage
            .restore_junk_training(ada, messages[0], None)
            .unwrap()
    );

    let earlier = engine::JunkTraining {
        junk: false,
        tokens: words(&["agenda"]),
    };
    storage
        .train_junk(ada, messages[0], true, &words(&["prize"]))
        .unwrap();
    assert!(
        storage
            .restore_junk_training(ada, messages[0], Some(&earlier))
            .unwrap()
    );
    assert_eq!(
        counts(&storage),
        ((0, 1), None, Some(engine::TokenCounts { junk: 0, ham: 1 }))
    );
    assert_eq!(storage.junk_training(messages[0]).unwrap(), Some(earlier));

    assert!(
        storage
            .restore_junk_training(ada, messages[0], None)
            .unwrap()
    );
    assert_eq!(counts(&storage), ((0, 0), None, None));
    assert_eq!(storage.junk_training(messages[0]).unwrap(), None);
}

#[test]
fn a_message_with_more_tokens_than_one_statement_holds_is_learned_and_taken_back_whole() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let (ada, messages) = account_with_inbox(&mut storage, "ada@example.com", 1);
    let tokens: Vec<String> = (0..1_000).map(|n| format!("token{n}")).collect();

    storage.train_junk(ada, messages[0], true, &tokens).unwrap();
    let model = storage.junk_filter(ada, &tokens).unwrap();
    assert_eq!(model.tokens.len(), 1_000);
    assert!(
        model
            .tokens
            .values()
            .all(|held| *held == engine::TokenCounts { junk: 1, ham: 0 })
    );

    storage
        .train_junk(ada, messages[0], false, &tokens)
        .unwrap();
    let model = storage.junk_filter(ada, &tokens).unwrap();
    assert_eq!(model.tokens.len(), 1_000);
    assert!(
        model
            .tokens
            .values()
            .all(|held| *held == engine::TokenCounts { junk: 0, ham: 1 })
    );
    assert_eq!((model.junk_messages, model.ham_messages), (0, 1));
}

#[test]
fn the_junk_filter_switch_is_kept_per_account_and_survives_learning() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let (ada, messages) = account_with_inbox(&mut storage, "ada@example.com", 1);
    let (bob, _) = account_with_inbox(&mut storage, "bob@example.com", 1);

    assert!(!storage.junk_filter(ada, &[]).unwrap().enabled);
    assert!(storage.set_junk_filter(ada, true).unwrap());
    assert!(!storage.set_junk_filter(ada, true).unwrap());
    assert!(storage.junk_filter(ada, &[]).unwrap().enabled);
    assert!(!storage.junk_filter(bob, &[]).unwrap().enabled);

    storage
        .train_junk(ada, messages[0], true, &words(&["prize"]))
        .unwrap();
    assert!(storage.junk_filter(ada, &[]).unwrap().enabled);

    assert!(storage.set_junk_filter(ada, false).unwrap());
    let model = storage.junk_filter(ada, &[]).unwrap();
    assert!(!model.enabled);
    assert_eq!(model.junk_messages, 1);

    // An account that is gone has no filter to switch.
    assert!(!storage.set_junk_filter(AccountId::new(999), true).unwrap());
}

#[test]
fn deleting_a_message_drops_how_it_was_learned_and_deleting_the_account_drops_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let (ada, ada_messages) = account_with_inbox(&mut storage, "ada@example.com", 2);
    let (bob, bob_messages) = account_with_inbox(&mut storage, "bob@example.com", 1);
    for (account, id) in [
        (ada, ada_messages[0]),
        (ada, ada_messages[1]),
        (bob, bob_messages[0]),
    ] {
        storage
            .train_junk(account, id, true, &words(&["prize", "winner"]))
            .unwrap();
    }
    storage.set_junk_filter(ada, true).unwrap();
    assert_eq!(count(&path, "junk_trainings"), 3);
    assert_eq!(count(&path, "junk_tokens"), 4);

    // The record goes with the message; what it counted stays.
    storage.delete_messages(&[ada_messages[0]]).unwrap();
    assert_eq!(storage.junk_training(ada_messages[0]).unwrap(), None);
    assert_eq!(count(&path, "junk_trainings"), 2);
    assert_eq!(storage.junk_filter(ada, &[]).unwrap().junk_messages, 2);

    assert!(storage.delete_account(ada).unwrap());
    assert_eq!(count(&path, "junk_filters"), 1);
    assert_eq!(count(&path, "junk_tokens"), 2);
    assert_eq!(count(&path, "junk_trainings"), 1);
    let model = storage
        .junk_filter(bob, &words(&["prize", "winner"]))
        .unwrap();
    assert_eq!(model.junk_messages, 1);
    assert_eq!(model.tokens.len(), 2);
}

#[test]
fn a_keys_verdict_survives_storing_it_again_and_gossip_lets_go_of_deleted_keys() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let key = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "BBBB",
            &["grace@example.com"],
        ))
        .unwrap();
    assert_eq!(key.info.verification, KeyVerification::Unverified);
    assert!(
        storage
            .set_key_verified(KeyId::new(999), Some(5))
            .unwrap()
            .is_none()
    );
    let verified = storage
        .set_key_verified(key.info.id, Some(1_700_000_000))
        .unwrap()
        .unwrap();
    assert_eq!(
        verified.info.verification,
        KeyVerification::Verified { at: 1_700_000_000 }
    );
    // The same key stored again is still verified, here and on reading.
    let again = storage
        .put_key(new_key(
            CryptoScheme::OpenPgp,
            "BBBB",
            &["grace@example.com", "g@example.com"],
        ))
        .unwrap();
    assert!(again.info.verification.is_verified());
    assert_eq!(
        storage.key(key.info.id).unwrap().unwrap().info.verification,
        KeyVerification::Verified { at: 1_700_000_000 }
    );
    storage.set_key_verified(key.info.id, None).unwrap();
    assert_eq!(
        storage.keys().unwrap()[0].verification,
        KeyVerification::Unverified
    );

    let gossiped = AutocryptPeer {
        gossip_key: Some(key.info.id),
        gossip_timestamp: 77,
        ..peer(ada.id, "grace@example.com", None, 100)
    };
    storage.put_autocrypt_peer(&gossiped).unwrap();
    assert_eq!(
        storage
            .autocrypt_peer(ada.id, "grace@example.com")
            .unwrap()
            .unwrap(),
        gossiped
    );
    storage.delete_key(key.info.id).unwrap();
    let found = storage
        .autocrypt_peer(ada.id, "grace@example.com")
        .unwrap()
        .unwrap();
    assert_eq!((found.gossip_key, found.gossip_timestamp), (None, 77));
    assert!(
        storage
            .put_autocrypt_peer(&AutocryptPeer {
                gossip_key: Some(KeyId::new(12_345)),
                ..gossiped
            })
            .is_err()
    );
}

#[test]
fn an_accounts_autocrypt_preference_is_kept_and_unknown_accounts_have_none() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    assert!(!storage.autocrypt_prefer_encrypt(ada.id).unwrap());
    assert!(storage.set_autocrypt_prefer_encrypt(ada.id, true).unwrap());
    assert!(storage.autocrypt_prefer_encrypt(ada.id).unwrap());
    assert!(storage.set_autocrypt_prefer_encrypt(ada.id, false).unwrap());
    assert!(!storage.autocrypt_prefer_encrypt(ada.id).unwrap());
    let unknown = AccountId::new(4_242);
    assert!(!storage.set_autocrypt_prefer_encrypt(unknown, true).unwrap());
    assert!(!storage.autocrypt_prefer_encrypt(unknown).unwrap());
}

#[test]
fn a_decrypted_subject_replaces_the_stored_one_and_is_searchable() {
    let (mut storage, _account, inbox) = with_inbox();
    let message = storage
        .insert_messages(inbox, vec![remote_message("outer", 10)])
        .unwrap()
        .added
        .remove(0);
    let changed = storage
        .set_message_subject(message.id, "Quarterly plans")
        .unwrap()
        .unwrap();
    assert_eq!(changed.subject, "Quarterly plans");
    assert!(
        storage
            .set_message_subject(message.id, "Quarterly plans")
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .set_message_subject(MessageId::new(9_999), "x")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        storage.thread(message.thread).unwrap()[0].subject,
        "Quarterly plans"
    );
}

fn invitation_record(account: AccountId, instance: &str) -> InvitationRecord {
    InvitationRecord {
        account,
        uid: "event-1@example.org".to_owned(),
        instance: instance.to_owned(),
        sequence: 2,
        cancelled: false,
        organizer: Some("grace@example.org".to_owned()),
        sent_by: Some("assistant@example.org".to_owned()),
        sender: Some("calendar@example.net".to_owned()),
        stamp: Some(1_764_547_000),
        response: Some(InvitationResponse::Tentative),
        attendees: vec![InvitationAttendee {
            participant: Participant {
                address: "ada@example.com".to_owned(),
                name: Some("Ada \"Countess\", FRS".to_owned()),
                role: ParticipantRole::Optional,
                status: ParticipationStatus::Tentative,
                rsvp: true,
            },
            stamp: 1_764_547_200,
        }],
    }
}

#[test]
fn outbox_replaces_only_an_unsent_reply_to_the_same_invitation_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let (account, identity) = storage
        .insert_account_with_identity(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let record = invitation_record(account.id, "");
    let original = MessageId::new(40);
    let reply = engine::InvitationDispatch {
        choice: fluxmail_proto::InvitationReply {
            message: original,
            uid: record.uid.clone(),
            sequence: record.sequence,
            recurrence_id: None,
            response: InvitationResponse::Tentative,
        },
        identity: identity.id,
        attendee: record.attendees.first().unwrap().participant.clone(),
        request: Box::new(fluxmail_proto::Invitation {
            transparent: None,
            method: fluxmail_proto::InvitationMethod::Request,
            uid: record.uid.clone(),
            sequence: record.sequence,
            recurrence_id: None,
            stamp: record.stamp,
            summary: None,
            location: None,
            description: None,
            start: None,
            end: None,
            recurrence: None,
            exdates: Vec::new(),
            status: None,
            comment: None,
            organizer: Some(Participant {
                address: "bob@example.org".to_owned(),
                ..record.attendees.first().unwrap().participant.clone()
            }),
            sent_by: None,
            attendees: Vec::new(),
            exceptions: Vec::new(),
            state: Default::default(),
        }),
        attendance_only: true,
        version: Some((record.sequence, record.stamp)),
        series: None,
        previous: None,
        participant: record.attendees.first().cloned(),
    };
    let mail = || NewOutbox {
        reply_of: Some(original),
        ..queued(account.id, 0, "Invitation", 10)
    };
    let original = storage
        .enqueue_outbox_work(mail(), vec![], Some(reply.clone()), None, None)
        .unwrap();
    let id = original.item.id;
    drop(storage);
    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.outbox_entry(id).unwrap().as_ref(), Some(&original));
    assert_eq!(original.item.invitation_reply, Some(reply.choice.clone()));
    let mut wrong = reply.clone();
    wrong.choice.recurrence_id = Some(fluxmail_proto::EventTime {
        zone: fluxmail_proto::EventZone::Utc,
        seconds: 1_764_547_200,
        all_day: false,
    });
    assert!(
        storage
            .enqueue_outbox_work(mail(), vec![], Some(wrong), Some(id), None)
            .is_err()
    );
    assert_eq!(storage.outbox(None).unwrap(), [original]);
    let mut changed = reply.clone();
    changed.choice.response = InvitationResponse::Declined;
    changed.attendee.status = ParticipationStatus::Declined;
    let updated = storage
        .enqueue_outbox_work(mail(), vec![], Some(changed.clone()), Some(id), None)
        .unwrap();
    assert_ne!(updated.item.id, id);
    assert!(!storage.delete_outbox(id).unwrap());
    let next = updated.item.id;
    storage
        .set_outbox_progress(next, None, Some(&OutboxPhase::Submitting))
        .unwrap();
    assert!(
        storage
            .enqueue_outbox_work(mail(), vec![], Some(reply.clone()), Some(next), None)
            .is_err()
    );
    storage
        .set_outbox_progress(next, None, Some(&OutboxPhase::Submitted))
        .unwrap();
    assert!(
        storage
            .enqueue_outbox_work(mail(), vec![], Some(reply), Some(next), None)
            .is_err()
    );
    drop(storage);
    let storage = SqliteStorage::open(&path).unwrap();
    let all = storage.outbox(None).unwrap();
    assert_eq!(all.len(), 1);
    let remaining = all.first().unwrap();
    assert!(remaining.item.accepted);
    assert_eq!(remaining.dispatch.as_ref(), Some(&changed));
    assert_eq!(remaining.meeting, None);
}

#[test]
fn invitation_proofs_survive_restart_but_never_move_between_accounts_versions_or_instances() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let (ada, identity) = storage
        .insert_account_with_identity(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.org"))
        .unwrap();
    let proof = engine::InvitationProof {
        identity: identity.id,
        digest: [7; 32],
        origin: None,
        revision: None,
    };
    let legacy = serde_json::to_string(&proof).unwrap();
    assert!(!legacy.contains("origin") && !legacy.contains("revision"));
    assert_eq!(
        serde_json::from_str::<engine::InvitationProof>(&legacy).unwrap(),
        proof
    );
    let proof = engine::InvitationProof {
        origin: Some([3; 32]),
        revision: Some(engine::InvitationRevision {
            event: fluxmail_proto::CalendarEventId::new(4),
            instance: 90,
            version: [2; 32],
            prior_stamp: Some(80),
            start: 100,
            cancel: true,
        }),
        ..proof
    };
    let event = invitation_record(ada.id, "");
    let theirs = invitation_record(bob.id, "");
    let other = invitation_record(ada.id, "20261215T090000Z");
    assert!(!storage.confirm_invitation(&event, proof).unwrap());
    for record in [&event, &theirs, &other] {
        assert!(storage.put_invitation(record).unwrap());
    }
    let mail = storage
        .enqueue_outbox_work(
            queued(ada.id, 0, "Meeting", 10),
            vec![],
            None,
            None,
            Some(proof),
        )
        .unwrap();
    drop(storage);
    let mut storage = SqliteStorage::open(&path).unwrap();
    let reopened = storage.outbox_entry(mail.item.id).unwrap().unwrap();
    assert_eq!(reopened.meeting, Some(proof));
    assert_eq!(
        reopened.item.meeting_notice,
        Some(fluxmail_proto::MeetingNotice::Cancel)
    );
    assert_eq!(
        storage.invitation_proof(ada.id, &event.uid, "").unwrap(),
        None
    );
    let confirmed = engine::InvitationProof {
        revision: None,
        digest: [8; 32],
        ..proof
    };
    assert!(storage.confirm_invitation(&event, confirmed).unwrap());
    assert!(storage.delete_outbox(mail.item.id).unwrap());
    drop(storage);
    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(
        storage.invitation_proof(ada.id, &event.uid, "").unwrap(),
        Some(confirmed)
    );
    assert_eq!(
        storage
            .invitation_proof(ada.id, &other.uid, &other.instance)
            .unwrap(),
        None
    );
    assert_eq!(
        storage.invitation_proof(bob.id, &theirs.uid, "").unwrap(),
        None
    );

    storage.forget_invitation_proof(bob.id, &event.uid).unwrap();
    assert_eq!(
        storage.invitation_proof(ada.id, &event.uid, "").unwrap(),
        Some(confirmed)
    );
    storage.forget_invitation_proof(ada.id, &event.uid).unwrap();
    assert_eq!(
        storage.invitation_proof(ada.id, &event.uid, "").unwrap(),
        None
    );
    assert!(storage.confirm_invitation(&event, confirmed).unwrap());

    let mut updated = event.clone();
    updated.attendees.first_mut().unwrap().participant.status = ParticipationStatus::Accepted;
    assert!(storage.put_invitation(&updated).unwrap());
    assert_eq!(
        storage.invitation_proof(ada.id, &updated.uid, "").unwrap(),
        Some(confirmed)
    );
    updated.sequence += 1;
    assert!(storage.put_invitation(&updated).unwrap());
    assert_eq!(
        storage.invitation_proof(ada.id, &updated.uid, "").unwrap(),
        None
    );
    assert!(!storage.confirm_invitation(&event, confirmed).unwrap());
    assert!(storage.confirm_invitation(&updated, confirmed).unwrap());
    updated.cancelled = true;
    assert!(storage.put_invitation(&updated).unwrap());
    assert_eq!(
        storage.invitation_proof(ada.id, &updated.uid, "").unwrap(),
        None
    );
    assert!(!storage.confirm_invitation(&updated, confirmed).unwrap());
    assert!(storage.confirm_invitation(&other, confirmed).unwrap());
    assert!(storage.delete_account(ada.id).unwrap());
    assert_eq!(
        storage
            .invitation_proof(ada.id, &other.uid, &other.instance)
            .unwrap(),
        None
    );
}

#[test]
fn what_an_account_remembers_of_an_event_is_kept_per_instance_and_goes_with_the_account() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap()
        .id;
    assert_eq!(
        storage.invitation(ada, "event-1@example.org", "").unwrap(),
        None
    );

    let event = invitation_record(ada, "");
    assert!(storage.put_invitation(&event).unwrap());
    assert_eq!(
        storage.invitation(ada, "event-1@example.org", "").unwrap(),
        Some(event.clone())
    );

    // Putting again replaces; an instance and another account's event are
    // kept apart.
    let mut changed = event.clone();
    changed.sequence = 3;
    changed.cancelled = true;
    changed.response = None;
    changed.organizer = None;
    changed.sent_by = None;
    changed.sender = None;
    changed.stamp = None;
    assert!(storage.put_invitation(&changed).unwrap());
    let instance = invitation_record(ada, "20261215T090000Z");
    assert!(storage.put_invitation(&instance).unwrap());
    let theirs = invitation_record(bob, "");
    assert!(storage.put_invitation(&theirs).unwrap());
    assert_eq!(
        storage.invitation(ada, "event-1@example.org", "").unwrap(),
        Some(changed)
    );
    assert_eq!(
        storage
            .invitation(ada, "event-1@example.org", "20261215T090000Z")
            .unwrap(),
        Some(instance)
    );
    assert_eq!(
        storage.invitation(bob, "event-1@example.org", "").unwrap(),
        Some(theirs.clone())
    );

    assert!(storage.delete_account(ada).unwrap());
    assert_eq!(
        storage.invitation(ada, "event-1@example.org", "").unwrap(),
        None
    );
    assert_eq!(
        storage.invitation(bob, "event-1@example.org", "").unwrap(),
        Some(theirs)
    );
    // An account that is gone keeps nothing.
    assert!(!storage.put_invitation(&invitation_record(ada, "")).unwrap());
}

fn local_rules_of(name: &str) -> engine::LocalRules {
    engine::LocalRules {
        rules: vec![fluxmail_proto::Rule {
            id: None,
            name: name.to_owned(),
            enabled: true,
            all: false,
            conditions: vec![
                fluxmail_proto::RuleCondition::Subject(fluxmail_proto::TextMatch {
                    how: fluxmail_proto::MatchKind::Contains,
                    value: "invoice".to_owned(),
                    negated: true,
                }),
                fluxmail_proto::RuleCondition::SpamScore {
                    at_least: 5,
                    negated: false,
                },
                fluxmail_proto::RuleCondition::Duplicate {
                    header: None,
                    seconds: Some(60),
                    negated: true,
                },
            ],
            actions: vec![
                fluxmail_proto::RuleAction::AddKeyword("Bills".to_owned()),
                fluxmail_proto::RuleAction::MarkRead,
                fluxmail_proto::RuleAction::Reject("No thanks".to_owned()),
            ],
            stop: true,
        }],
        vacation: fluxmail_proto::Vacation {
            enabled: true,
            subject: Some("Away".to_owned()),
            text: "Back on Monday.".to_owned(),
            html: Some("<p>Back on Monday.</p>".to_owned()),
            from: Some(1_764_547_200),
            until: Some(1_765_152_000),
            days: Some(3),
            identity: Some(IdentityId::new(7)),
            seconds: Some(120),
            fcc: Some(fluxmail_proto::MailboxId::new(9)),
        },
    }
}

#[test]
fn local_rules_round_trip_per_account_and_are_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    assert_eq!(
        storage.local_rules(ada.id).unwrap(),
        engine::LocalRules::default()
    );

    let first = local_rules_of("First");
    assert!(storage.set_local_rules(ada.id, &first).unwrap());
    assert_eq!(storage.local_rules(ada.id).unwrap(), first);
    assert_eq!(
        storage.local_rules(bob.id).unwrap(),
        engine::LocalRules::default(),
        "another account's rules are its own"
    );

    let second = local_rules_of("Second");
    assert!(storage.set_local_rules(ada.id, &second).unwrap());
    assert_eq!(storage.local_rules(ada.id).unwrap(), second);
    assert_eq!(count(&path, "local_rules"), 1, "replaced, not added");
    drop(storage);

    let storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.local_rules(ada.id).unwrap(), second, "kept on disk");
}

#[test]
fn local_rules_of_an_account_that_does_not_exist_are_refused_without_a_trace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let gone = AccountId::new(99);

    assert!(!storage.set_local_rules(gone, &local_rules_of("x")).unwrap());
    assert!(
        !storage
            .set_receipt_policy(gone, fluxmail_proto::ReceiptPolicy::Always)
            .unwrap()
    );
    assert_eq!(count(&path, "local_rules"), 0);
    assert_eq!(count(&path, "receipt_policies"), 0);
    assert_eq!(
        storage.local_rules(gone).unwrap(),
        engine::LocalRules::default()
    );
    assert_eq!(
        storage.receipt_policy(gone).unwrap(),
        fluxmail_proto::ReceiptPolicy::Ask
    );
}

#[test]
fn vacation_replies_are_kept_per_account_and_sender_without_regard_to_case() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "x@example.org")
            .unwrap(),
        None
    );

    storage
        .record_vacation_reply(ada.id, "X@Example.org", 1_000)
        .unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "x@EXAMPLE.org")
            .unwrap(),
        Some(1_000)
    );
    assert_eq!(
        storage
            .vacation_reply_sent(bob.id, "x@example.org")
            .unwrap(),
        None,
        "the other account never answered them"
    );

    storage
        .record_vacation_reply(ada.id, "x@example.org", 2_000)
        .unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "x@example.org")
            .unwrap(),
        Some(2_000),
        "the later time replaces the earlier one"
    );

    storage
        .record_vacation_reply(bob.id, "x@example.org", 3_000)
        .unwrap();
    storage.clear_vacation_replies(ada.id).unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "x@example.org")
            .unwrap(),
        None
    );
    assert_eq!(
        storage
            .vacation_reply_sent(bob.id, "x@example.org")
            .unwrap(),
        Some(3_000),
        "clearing one account's replies leaves the others"
    );
}

#[test]
fn vacation_replies_older_than_a_year_are_forgotten_when_a_new_one_is_recorded() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let year = 31_536_000;
    storage
        .record_vacation_reply(ada.id, "old@example.org", 1_000)
        .unwrap();
    storage
        .record_vacation_reply(ada.id, "recent@example.org", 1_000 + year)
        .unwrap();
    // Exactly a year old is kept; older is not.
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "old@example.org")
            .unwrap(),
        Some(1_000)
    );
    storage
        .record_vacation_reply(ada.id, "new@example.org", 1_001 + year)
        .unwrap();
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "old@example.org")
            .unwrap(),
        None
    );
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "recent@example.org")
            .unwrap(),
        Some(1_000 + year)
    );
}

#[test]
fn duplicate_ids_are_kept_per_account_replaced_and_gone_with_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    assert_eq!(
        storage.duplicate_seen(ada.id, "<1@example.org>").unwrap(),
        None
    );

    storage
        .record_duplicate(ada.id, "<1@example.org>", 1_000)
        .unwrap();
    assert_eq!(
        storage.duplicate_seen(ada.id, "<1@example.org>").unwrap(),
        Some(1_000)
    );
    // An id is the text as it was: case counts, and so does the account.
    assert_eq!(
        storage.duplicate_seen(ada.id, "<1@EXAMPLE.org>").unwrap(),
        None
    );
    assert_eq!(
        storage.duplicate_seen(bob.id, "<1@example.org>").unwrap(),
        None
    );

    storage
        .record_duplicate(ada.id, "<1@example.org>", 2_000)
        .unwrap();
    assert_eq!(
        storage.duplicate_seen(ada.id, "<1@example.org>").unwrap(),
        Some(2_000),
        "the later time replaces the earlier one"
    );
    assert_eq!(count(&path, "duplicate_ids"), 1);

    storage
        .record_duplicate(bob.id, "<1@example.org>", 3_000)
        .unwrap();
    assert!(storage.delete_account(ada.id).unwrap());
    assert_eq!(count(&path, "duplicate_ids"), 1, "only Ada's went");
    assert_eq!(
        storage.duplicate_seen(bob.id, "<1@example.org>").unwrap(),
        Some(3_000)
    );
}

#[test]
fn duplicate_ids_older_than_thirty_days_are_forgotten_when_a_new_one_is_recorded() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    let month = 2_592_000;
    storage.record_duplicate(ada.id, "old", 1_000).unwrap();
    storage.record_duplicate(bob.id, "old", 1_000).unwrap();
    storage
        .record_duplicate(ada.id, "edge", 1_000 + month)
        .unwrap();
    // Exactly thirty days old is kept; older is not, and only in the account
    // that records.
    assert_eq!(storage.duplicate_seen(ada.id, "old").unwrap(), Some(1_000));
    storage
        .record_duplicate(ada.id, "new", 1_001 + month)
        .unwrap();
    assert_eq!(storage.duplicate_seen(ada.id, "old").unwrap(), None);
    assert_eq!(storage.duplicate_seen(bob.id, "old").unwrap(), Some(1_000));
    assert_eq!(
        storage.duplicate_seen(ada.id, "edge").unwrap(),
        Some(1_000 + month)
    );
}

#[test]
fn receipt_policies_default_to_ask_and_round_trip_per_account() {
    use fluxmail_proto::ReceiptPolicy;
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    let bob = storage
        .insert_account(&new_account("", "bob@example.com"))
        .unwrap();
    assert_eq!(storage.receipt_policy(ada.id).unwrap(), ReceiptPolicy::Ask);

    for policy in [
        ReceiptPolicy::Always,
        ReceiptPolicy::Never,
        ReceiptPolicy::Ask,
    ] {
        assert!(storage.set_receipt_policy(ada.id, policy).unwrap());
        assert_eq!(storage.receipt_policy(ada.id).unwrap(), policy);
        assert_eq!(storage.receipt_policy(bob.id).unwrap(), ReceiptPolicy::Ask);
    }
}

#[test]
fn an_unreadable_receipt_policy_surfaces_as_a_storage_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let ada = storage
        .insert_account(&new_account("", "ada@example.com"))
        .unwrap();
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO receipt_policies (account_id, policy) VALUES (?, 'sometimes')",
            [ada.id.get()],
        )
        .unwrap();
    assert!(storage.receipt_policy(ada.id).is_err());
}

#[test]
fn deleting_an_account_deletes_its_local_rules_vacation_replies_and_receipt_policy() {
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
        storage
            .set_local_rules(account.id, &local_rules_of("Rule"))
            .unwrap();
        storage
            .record_vacation_reply(account.id, "x@example.org", 1_000)
            .unwrap();
        storage
            .set_receipt_policy(account.id, fluxmail_proto::ReceiptPolicy::Always)
            .unwrap();
    }
    for table in ["local_rules", "vacation_replies", "receipt_policies"] {
        assert_eq!(count(&path, table), 2, "{table}");
    }

    assert!(storage.delete_account(ada.id).unwrap());

    for table in ["local_rules", "vacation_replies", "receipt_policies"] {
        assert_eq!(count(&path, table), 1, "{table}");
    }
    assert_eq!(
        storage.local_rules(ada.id).unwrap(),
        engine::LocalRules::default()
    );
    assert_eq!(
        storage
            .vacation_reply_sent(ada.id, "x@example.org")
            .unwrap(),
        None
    );
    assert_eq!(
        storage.receipt_policy(ada.id).unwrap(),
        fluxmail_proto::ReceiptPolicy::Ask
    );
    assert_eq!(storage.local_rules(bob.id).unwrap(), local_rules_of("Rule"));
}

fn stored_contact(name: &str, address: &str) -> StoredContact {
    StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name: name.to_owned(),
                emails: vec![ContactEmail {
                    address: address.to_owned(),
                    label: Some("work".to_owned()),
                }],
                ..ContactFields::default()
            },
            uid: format!("uid-{address}"),
            collected: false,
            uses: 0,
            last_used: None,
            source: None,
        },
        link: None,
        vcard: None,
        members: None,
        state: ContactState::Clean,
    }
}

fn synced_contact(account: AccountId, name: &str, address: &str, href: &str) -> StoredContact {
    let mut stored = stored_contact(name, address);
    stored.contact.source = Some(ContactSource {
        account,
        addressbook: "Old name".to_owned(),
    });
    stored.link = Some(ContactLink {
        book: "/dav/book/".to_owned(),
        href: href.to_owned(),
        etag: Some("\"1\"".to_owned()),
    });
    stored.vcard = Some("BEGIN:VCARD\r\nEND:VCARD\r\n".to_owned());
    stored
}

fn names(contacts: Vec<StoredContact>) -> Vec<String> {
    let mut names: Vec<String> = contacts
        .into_iter()
        .map(|stored| stored.contact.fields.name)
        .collect();
    names.sort();
    names
}

#[test]
fn contact_roster_rolls_back_an_insert_on_late_failure_then_retries_without_losing_details() {
    use fluxmail_proto::{Bytes, ContactPhoto, ContactRosterAction, ContactRosterRow};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let mut existing = stored_contact("Bea", "bea@example.org");
    existing.contact.fields.notes = "Private notes".into();
    existing.contact.fields.photo = Some(ContactPhoto {
        media_type: "image/png".into(),
        data: Bytes(vec![1, 2, 3, 4]),
    });
    existing.vcard = Some(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Bea\r\nEMAIL:bea@example.org\r\nX-ORG-CODE:123\r\nEND:VCARD\r\n".into(),
    );
    let id = storage.insert_contact(&existing).unwrap();
    let engine = engine_with_storage(storage);
    let rows = ["Ada", "Bea"].map(|name| ContactRosterRow {
        name: name.into(),
        address: format!("{}@example.org", name.to_lowercase()),
        organization: "Acme".into(),
        department: "Research".into(),
        title: "Analyst".into(),
    });
    let review = || {
        let Response::ContactRosterReview(review) = engine
            .query(Query::ContactRosterReview {
                rows: rows.to_vec(),
            })
            .unwrap()
        else {
            panic!("expected a roster review");
        };
        review
    };
    let first = review();
    assert_eq!(
        first.outcomes,
        [ContactRosterAction::Add, ContactRosterAction::Fill]
    );
    let apply = || {
        engine.execute(Command::ImportContactRoster {
            rows: rows.to_vec(),
            expected: first.version.clone(),
            fill_empty: true,
            replace_rows: Vec::new(),
        })
    };
    let failure = Connection::open(&path).unwrap();
    failure
        .execute_batch(
            "CREATE TRIGGER reject_roster BEFORE UPDATE ON contacts
             BEGIN SELECT RAISE(ABORT, 'roster write failed'); END;",
        )
        .unwrap();
    assert!(apply().is_err());
    assert_eq!(review(), first);
    failure
        .execute_batch("DROP TRIGGER reject_roster;")
        .unwrap();
    apply().unwrap();
    assert_eq!(review().outcomes, [ContactRosterAction::Unchanged; 2]);
    assert!(apply().is_err());
    drop(failure);
    drop(engine);
    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    assert_eq!(storage.contacts(&[]).unwrap().len(), 2);
    let saved = storage.contact(id).unwrap().unwrap();
    assert_eq!(saved.contact.fields.notes, existing.contact.fields.notes);
    assert_eq!(saved.contact.fields.photo, existing.contact.fields.photo);
    assert_eq!(saved.contact.fields.department.as_deref(), Some("Research"));
    assert_eq!(saved.contact.uid, existing.contact.uid);
    let vcard = saved.vcard.unwrap();
    assert!(vcard.contains("X-ORG-CODE:123"));
    assert!(vcard.contains("ORG:Acme;Research"));
}

#[test]
fn contact_projection_and_exact_address_lookup_preserve_visible_duplicates() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let account = storage
        .insert_account(&new_account("Ada", "mail@example.org"))
        .unwrap()
        .id;
    storage
        .put_address_book(&StoredAddressBook {
            account,
            href: "/dav/book/".to_owned(),
            name: "Current name".to_owned(),
            state: BookState::default(),
        })
        .unwrap();
    let mut saved = synced_contact(account, "Ada", "ada@example.org", "/dav/book/ada.vcf");
    saved.contact.fields.nickname = "Countess".to_owned();
    saved.contact.fields.department = Some("Research".to_owned());
    saved.contact.fields.title = "Analyst".to_owned();
    saved.contact.fields.photo = Some(fluxmail_proto::ContactPhoto {
        media_type: "image/png".to_owned(),
        data: fluxmail_proto::Bytes(vec![1, 2, 3]),
    });
    let saved_id = storage.insert_contact(&saved).unwrap();
    let mut collected = stored_contact("Collected", "ADA@example.org");
    collected.contact.collected = true;
    let collected_id = storage.insert_contact(&collected).unwrap();
    let mut group = stored_contact("Group", "ada@example.org");
    group.members = Some(vec![saved.contact.uid.clone()]);
    storage.insert_contact(&group).unwrap();
    let mut removed = stored_contact("Gone", "ada@example.org");
    removed.state = ContactState::Deleted;
    storage.insert_contact(&removed).unwrap();
    storage
        .insert_contact(&stored_contact("Near Match", "notada@example.org"))
        .unwrap();

    let candidates = storage.contact_candidates(true).unwrap();
    assert_eq!(candidates.len(), 3);
    let row = candidates
        .iter()
        .find(|row| row.summary.id == saved_id)
        .unwrap();
    assert_eq!(
        row.summary.source.as_ref().unwrap().addressbook,
        "Current name"
    );
    assert!(row.search.contains("countess"));
    assert!(row.search.contains("research"));
    assert_eq!(row.summary.department, "Research");
    assert_eq!(row.summary.title, "Analyst");
    assert!(
        row.summary
            .book
            .as_ref()
            .is_some_and(|book| !book.contains("/dav/"))
    );
    let mut exact = storage.contacts_by_email("ADA@Example.Org").unwrap();
    exact.sort_by_key(|row| row.contact.id);
    assert_eq!(
        exact.iter().map(|row| row.contact.id).collect::<Vec<_>>(),
        [saved_id, collected_id],
    );
    assert_eq!(
        exact.first().unwrap().contact.fields.photo,
        saved.contact.fields.photo
    );
    assert!(storage.contacts_by_email("ada@example").unwrap().is_empty());
}

#[test]
fn contacts_are_kept_found_by_literal_text_and_hidden_once_deleted() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = stored_contact("Ada Lovelace", "ada@example.com");
    let id = storage.insert_contact(&ada).unwrap();
    storage
        .insert_contact(&stored_contact("50% Off Shop", "deals@example.com"))
        .unwrap();
    let mut collected = stored_contact("", "grace@example.com");
    collected.contact.collected = true;
    collected.contact.uses = 3;
    collected.contact.last_used = Some(1_764_000_000);
    storage.insert_contact(&collected).unwrap();

    let read = storage.contact(id).unwrap().unwrap();
    assert_eq!(read.contact.id, id);
    assert_eq!(read.contact.fields, ada.contact.fields);
    assert_eq!(read.contact.uid, "uid-ada@example.com");
    assert_eq!(read.link, None);
    assert_eq!(names(storage.contacts(&[]).unwrap()).len(), 3);
    assert_eq!(
        names(storage.contacts(&["lovelace".to_owned()]).unwrap()),
        ["Ada Lovelace"]
    );
    assert_eq!(
        names(storage.contacts(&["grace@".to_owned()]).unwrap()),
        [""]
    );
    assert_eq!(
        names(
            storage
                .contacts(&["ada".to_owned(), "example.com".to_owned()])
                .unwrap()
        ),
        ["Ada Lovelace"]
    );
    // `%` and `_` are what the person typed, not wildcards.
    assert_eq!(
        names(storage.contacts(&["50%".to_owned()]).unwrap()),
        ["50% Off Shop"]
    );
    assert!(
        storage
            .contacts(&["%".to_owned(), "zzz".to_owned()])
            .unwrap()
            .is_empty()
    );
    assert!(storage.contacts(&["a_a".to_owned()]).unwrap().is_empty());
    let found = storage.contacts(&["grace@".to_owned()]).unwrap().remove(0);
    assert!(found.contact.collected);
    assert_eq!(found.contact.uses, 3);
    assert_eq!(found.contact.last_used, Some(1_764_000_000));

    let mut edited = read.clone();
    edited.contact.fields.name = "Augusta Ada".to_owned();
    edited.state = ContactState::Modified;
    assert!(storage.update_contact(&edited).unwrap());
    assert_eq!(
        storage.contacts(&["lovelace".to_owned()]).unwrap().len(),
        0,
        "the search text follows the fields"
    );
    assert_eq!(storage.contact(id).unwrap().unwrap(), edited);

    edited.state = ContactState::Deleted;
    assert!(storage.update_contact(&edited).unwrap());
    assert!(
        storage
            .contacts(&["augusta".to_owned()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage.contact(id).unwrap().unwrap().state,
        ContactState::Deleted,
        "a deleted contact is still there for the sync"
    );
    assert!(storage.delete_contact(id).unwrap());
    assert!(!storage.delete_contact(id).unwrap());
    assert!(storage.contact(id).unwrap().is_none());
    let mut missing = edited;
    missing.contact.id = ContactId::new(9_999);
    assert!(!storage.update_contact(&missing).unwrap());
}

#[test]
fn contact_details_and_groups_survive_sqlite_round_trip() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let mut ada = stored_contact("Ada", "ada@example.com");
    ada.contact.fields.nickname = "Enchantress".to_owned();
    ada.contact.fields.birthday = Some(fluxmail_proto::ContactDate {
        year: None,
        month: 12,
        day: 10,
    });
    ada.contact.fields.photo = Some(fluxmail_proto::ContactPhoto {
        media_type: "image/png".to_owned(),
        data: fluxmail_proto::Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
    });
    let id = storage.insert_contact(&ada).unwrap();
    assert_eq!(
        storage.contact(id).unwrap().unwrap().contact.fields,
        ada.contact.fields
    );
    assert_eq!(
        names(storage.contacts(&["enchantress".to_owned()]).unwrap()),
        ["Ada"]
    );

    let mut group = stored_contact("Friends", "group@example.com");
    group.contact.fields.emails.clear();
    group.members = Some(vec![ada.contact.uid]);
    group.contact.id = storage.insert_contact(&group).unwrap();
    assert_eq!(storage.contact_groups().unwrap(), [group.clone()]);
    assert_eq!(names(storage.contacts(&[]).unwrap()), ["Ada"]);
    group.members = Some(Vec::new());
    storage.update_contact(&group).unwrap();
    assert_eq!(storage.contact_groups().unwrap(), [group]);
}

#[test]
fn a_recovery_copy_and_its_server_version_are_written_together() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let account = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let mut latest = synced_contact(account, "Ada Local", "a@example.com", "/dav/book/a.vcf");
    latest.state = ContactState::Modified;
    latest.contact.id = storage.insert_contact(&latest).unwrap();
    let mut server = latest.clone();
    server.state = ContactState::Clean;
    server.contact.fields.name = "Ada Server".to_owned();

    let mut recovery = stored_contact("Sync conflict: Ada Local", "a@example.com");
    recovery.contact.uid = "recovery-ada".to_owned();
    recovery.contact.source = Some(ContactSource {
        account: AccountId::new(i64::MAX),
        addressbook: "Missing".to_owned(),
    });
    assert!(
        storage
            .replace_contact_with_recovery(&server, &recovery)
            .is_err()
    );
    assert_eq!(storage.contacts(&[]).unwrap(), [latest]);

    recovery.contact.source = None;
    storage
        .replace_contact_with_recovery(&server, &recovery)
        .unwrap();
    assert_eq!(
        names(storage.contacts(&[]).unwrap()),
        ["Ada Server", "Sync conflict: Ada Local"]
    );
    assert_eq!(storage.contact(server.contact.id).unwrap(), Some(server));
}

#[test]
fn a_synced_contact_keeps_its_link_and_follows_its_books_name() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let book = StoredAddressBook {
        account: ada,
        href: "/dav/book/".to_owned(),
        name: "Friends".to_owned(),
        state: BookState {
            ctag: Some("c1".to_owned()),
            sync_token: None,
        },
    };
    storage.put_address_book(&book).unwrap();
    let id = storage
        .insert_contact(&synced_contact(
            ada,
            "Bob",
            "bob@example.com",
            "/dav/book/bob.vcf",
        ))
        .unwrap();
    storage
        .insert_contact(&stored_contact("Local", "local@example.com"))
        .unwrap();

    let read = storage.contact(id).unwrap().unwrap();
    assert_eq!(
        read.contact.source,
        Some(ContactSource {
            account: ada,
            addressbook: "Friends".to_owned()
        }),
        "the book's name as it is now"
    );
    assert_eq!(
        read.link,
        Some(ContactLink {
            book: "/dav/book/".to_owned(),
            href: "/dav/book/bob.vcf".to_owned(),
            etag: Some("\"1\"".to_owned()),
        })
    );
    assert_eq!(read.vcard.as_deref(), Some("BEGIN:VCARD\r\nEND:VCARD\r\n"));
    assert_eq!(
        names(storage.book_contacts(ada, "/dav/book/").unwrap()),
        ["Bob"]
    );

    let renamed = StoredAddressBook {
        name: "Family".to_owned(),
        state: BookState {
            ctag: Some("c2".to_owned()),
            sync_token: Some("t2".to_owned()),
        },
        ..book
    };
    storage.put_address_book(&renamed).unwrap();
    assert_eq!(storage.address_books(ada).unwrap(), [renamed]);
    assert_eq!(
        storage
            .contact(id)
            .unwrap()
            .unwrap()
            .contact
            .source
            .unwrap()
            .addressbook,
        "Family"
    );

    storage.delete_address_book(ada, "/dav/book/").unwrap();
    assert!(storage.address_books(ada).unwrap().is_empty());
    assert!(storage.contact(id).unwrap().is_none());
    assert_eq!(names(storage.contacts(&[]).unwrap()), ["Local"]);
}

#[test]
fn a_card_dav_server_goes_with_its_books_and_contacts_and_with_its_account() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap()
        .id;
    assert_eq!(storage.card_dav(ada).unwrap(), None);
    let settings = CardDavSettings {
        url: "https://dav.example.com".to_owned(),
        username: Some("ada".to_owned()),
    };
    storage.set_card_dav(ada, Some(&settings)).unwrap();
    let changed = CardDavSettings {
        url: "https://dav.example.net/".to_owned(),
        username: None,
    };
    storage.set_card_dav(ada, Some(&changed)).unwrap();
    storage.set_card_dav(bob, Some(&settings)).unwrap();
    assert_eq!(storage.card_dav(ada).unwrap(), Some(changed));
    for account in [ada, bob] {
        storage
            .put_address_book(&StoredAddressBook {
                account,
                href: "/dav/book/".to_owned(),
                name: "Book".to_owned(),
                state: BookState::default(),
            })
            .unwrap();
        storage
            .insert_contact(&synced_contact(
                account,
                &format!("Friend {account}"),
                &format!("friend{account}@example.com"),
                "/dav/book/f.vcf",
            ))
            .unwrap();
    }

    storage.set_card_dav(ada, None).unwrap();
    assert_eq!(storage.card_dav(ada).unwrap(), None);
    assert!(storage.address_books(ada).unwrap().is_empty());
    assert!(storage.book_contacts(ada, "/dav/book/").unwrap().is_empty());
    assert_eq!(storage.book_contacts(bob, "/dav/book/").unwrap().len(), 1);

    assert!(storage.delete_account(bob).unwrap());
    assert_eq!(storage.card_dav(bob).unwrap(), None);
    assert!(storage.address_books(bob).unwrap().is_empty());
    assert!(storage.contacts(&[]).unwrap().is_empty());
}

#[test]
fn search_by_save_date_goes_by_the_date_for_a_message_that_has_none() {
    let (mut storage, _account, inbox) = with_inbox();
    // Written at 100, filed in the mailbox at 500; written at 300 with no
    // save date known.
    let moved = NewMessage {
        saved: Some(500),
        ..message(1, 100)
    };
    let undated = message(2, 300);
    let inserted = storage
        .insert_messages(inbox, vec![moved, undated])
        .unwrap();
    let ids: Vec<MessageId> = inserted.added.iter().map(|summary| summary.id).collect();
    let (moved, undated) = (ids[0], ids[1]);
    let saved = |since, before| {
        find(
            &storage,
            SearchScope::All,
            SearchCriteria {
                saved_since: since,
                saved_before: before,
                ..SearchCriteria::default()
            },
        )
    };
    assert_eq!(saved(Some(400), None), [moved]);
    assert_eq!(saved(Some(300), Some(400)), [undated]);
    assert_eq!(saved(None, Some(300)), Vec::<MessageId>::new());
    // The date criteria still see the date the message was written.
    let dated = find(
        &storage,
        SearchScope::All,
        SearchCriteria {
            before: Some(200),
            ..SearchCriteria::default()
        },
    );
    assert_eq!(dated, [moved]);
}

#[test]
fn a_moved_message_keeps_the_time_it_got_there_when_sync_found_its_copy_first() {
    let (mut storage, _account, inbox, archive, added) = with_three_messages();
    let saved_before = |storage: &SqliteStorage, mailbox, before| {
        find(
            storage,
            SearchScope::Mailbox(mailbox),
            SearchCriteria {
                saved_before: Some(before),
                ..SearchCriteria::default()
            },
        )
    };
    let id = added[0].id;
    storage.move_messages(&[id], archive, true).unwrap();
    storage.set_saved(&[id], Some(500)).unwrap();
    assert_eq!(saved_before(&storage, archive, 500), []);
    assert_eq!(saved_before(&storage, archive, 501), [id]);
    assert_eq!(saved_before(&storage, inbox, 100).len(), 2);

    // The server gives the copy the date of the original.
    let copy = storage
        .insert_messages(archive, vec![message(7, 10)])
        .unwrap()
        .added[0]
        .id;
    let relocated = storage
        .relocate_messages(&[Relocation {
            id,
            mailbox: archive,
            uid: Some(7),
            remote_id: None,
        }])
        .unwrap();
    assert_eq!(relocated.dropped, [id]);
    assert_eq!(saved_before(&storage, archive, 500), []);
    assert_eq!(saved_before(&storage, archive, 501), [copy]);
}

#[test]
fn a_message_keeps_its_arrival_when_it_moves_and_gives_it_to_its_copy() {
    let (mut storage, _account, inbox, archive, _added) = with_three_messages();
    let told = NewMessage {
        saved: Some(500),
        arrived: Some(400),
        ..message(9, 100)
    };
    let id = storage.insert_messages(inbox, vec![told]).unwrap().added[0].id;
    storage.move_messages(&[id], archive, true).unwrap();
    storage.set_saved(&[id], Some(900)).unwrap();
    let copy = storage.copy_messages(&[id], inbox, true).unwrap()[0].1.id;
    for id in [id, copy] {
        let location = storage.message_location(id).unwrap().unwrap();
        assert_eq!((location.saved, location.arrived), (Some(900), Some(400)));
    }
}

#[test]
fn a_message_keeps_the_time_it_came_back_from_a_snooze_when_it_moves() {
    let (mut storage, _account, _inbox, archive, added) = with_three_messages();
    let (id, other) = (added[0].id, added[1].id);
    storage.set_snoozed(&[id], Some(600)).unwrap();
    let back = storage.end_snoozes(&[id, other], 700).unwrap();
    assert_eq!(
        back.iter()
            .map(|message| (message.id, message.snoozed_until, message.returned_at))
            .collect::<Vec<_>>(),
        [(id, None, Some(700)), (other, None, None)]
    );

    // Sync found the moved message before the server said where it went.
    storage.move_messages(&[id], archive, true).unwrap();
    let copy = storage
        .insert_messages(archive, vec![message(7, 10)])
        .unwrap()
        .added[0]
        .id;
    let relocated = storage
        .relocate_messages(&[Relocation {
            id,
            mailbox: archive,
            uid: Some(7),
            remote_id: None,
        }])
        .unwrap();
    assert_eq!(relocated.dropped, [id]);
    assert_eq!(
        storage.summaries(&[copy]).unwrap()[0].returned_at,
        Some(700)
    );
}

#[test]
fn an_import_is_stored_with_its_operation_or_not_at_all() {
    let (mut storage, account, inbox) = with_inbox();
    let import = |storage: &mut SqliteStorage, queue: QueueImport| {
        storage.import_messages(
            inbox,
            vec![NewMessage {
                pending: true,
                raw: Some(b"Subject: Hi\r\n\r\nHi\r\n".to_vec()),
                ..message(0, 10)
            }],
            vec![MessageText {
                text: "Hi".to_owned(),
                preview: "Hi".to_owned(),
                ..MessageText::default()
            }],
            Some(queue),
        )
    };

    let refused = import(
        &mut storage,
        Box::new(|_| Err(StorageError::Backend("no".into()))),
    );
    assert!(refused.is_err());
    let everything = SearchCriteria::default();
    assert_eq!(
        find(&storage, SearchScope::Mailbox(inbox), everything.clone()),
        []
    );
    assert_eq!(storage.queued_ops(account.id).unwrap(), []);

    let id = account.id;
    let added = import(
        &mut storage,
        Box::new(move |ids| {
            assert_eq!(ids.len(), 1);
            Ok(NewOp {
                account: id,
                kind: OpKind::Append,
                payload: b"append".to_vec(),
                queued_at: 5,
            })
        }),
    )
    .unwrap()
    .added;
    assert_eq!(added[0].preview.as_deref(), Some("Hi"));
    assert_eq!(
        find(&storage, SearchScope::Mailbox(inbox), everything),
        [added[0].id]
    );
    let queued = storage.queued_ops(account.id).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].payload, b"append");
}

/// A message with a subject and the links its headers give; `message_id`
/// empty for one that has no `Message-ID`.
fn subjected(message_id: &str, subject: &str, date: i64, references: &[&str]) -> NewMessage {
    NewMessage {
        subject: subject.to_owned(),
        links: ThreadLinks {
            message_id: (!message_id.is_empty()).then(|| message_id.to_owned()),
            references: strings(references),
            ..linked(message_id, date, &[], references).links
        },
        ..linked(message_id, date, &[], references)
    }
}

#[test]
fn details_read_later_fill_what_a_message_lacks_and_file_it() {
    let (mut storage, _, inbox) = with_inbox();
    let add = |storage: &mut SqliteStorage, new: NewMessage| {
        storage
            .insert_messages(inbox, vec![new])
            .unwrap()
            .added
            .remove(0)
    };
    let root = add(&mut storage, subjected("root@x", "Plans", 10, &[]));
    let bare = add(
        &mut storage,
        NewMessage {
            size: 0,
            ..subjected("bare@x", "Re: Unrelated", 20, &[])
        },
    );
    let child = add(&mut storage, subjected("child@x", "Child", 30, &["bare@x"]));
    assert_eq!(child.thread, bare.thread);
    assert_ne!(bare.thread, root.thread);

    let read = NewMessage {
        size: 42,
        list_id: Some("list.example.com".to_owned()),
        unsubscribe_hint: Some(fluxmail_proto::UnsubscribeHint::Web),
        links: ThreadLinks {
            in_reply_to: strings(&["root@x"]),
            references: strings(&["root@x"]),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    };
    let changed = storage.fill_details(&[(bare.id, read.clone())]).unwrap();

    // The one that was filled, and the one that moved with it.
    assert_eq!(ids(&changed), [bare.id, child.id]);
    assert!(changed.iter().all(|row| row.thread == root.thread));
    assert_eq!(changed[0].size, 42);
    assert_eq!(changed[0].list_id.as_deref(), Some("list.example.com"));
    assert_eq!(
        changed[0].unsubscribe_hint,
        Some(fluxmail_proto::UnsubscribeHint::Web)
    );
    assert_eq!(changed[0].subject, "Re: Unrelated");
    let links = storage.message_links(bare.id).unwrap().unwrap();
    assert_eq!(links.message_id.as_deref(), Some("bare@x"));
    assert_eq!(links.in_reply_to, strings(&["root@x"]));
    assert_eq!(links.references, strings(&["root@x"]));

    // What a message has stays.
    let other = NewMessage {
        size: 7,
        list_id: Some("other.example.com".to_owned()),
        links: ThreadLinks {
            in_reply_to: strings(&["child@x"]),
            ..ThreadLinks::default()
        },
        ..read
    };
    assert!(
        storage
            .fill_details(&[(bare.id, other)])
            .unwrap()
            .is_empty()
    );
    let links = storage.message_links(bare.id).unwrap().unwrap();
    assert_eq!(links.in_reply_to, strings(&["root@x"]));
}

#[test]
fn a_message_stored_bare_is_filed_by_its_subject_once_its_details_are_read() {
    let (mut storage, _, inbox) = with_inbox();
    let add = |storage: &mut SqliteStorage, new: NewMessage| {
        storage
            .insert_messages(inbox, vec![new])
            .unwrap()
            .added
            .remove(0)
    };
    let bare = |id: &str, date: i64| NewMessage {
        size: 0,
        bare: true,
        ..subjected(id, "Re: Plans", date, &[])
    };
    let real = add(&mut storage, subjected("real@x", "Order", 5, &[]));
    let plans = add(&mut storage, subjected("plans@x", "Plans", 10, &[]));
    let naming = add(&mut storage, bare("naming@x", 20));
    let lost = add(&mut storage, bare("lost@x", 30));
    assert_eq!(naming.thread.get(), naming.id.get());
    assert_eq!(lost.thread.get(), lost.id.get());

    let details = |named: &[&str]| NewMessage {
        size: 42,
        links: ThreadLinks {
            in_reply_to: strings(named),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    };
    let read = [(naming.id, details(&["real@x"])), (lost.id, details(&[]))];
    let changed = storage.fill_details(&read).unwrap();

    assert_eq!(ids(&changed), [naming.id, lost.id]);
    assert_eq!(changed[0].thread, real.thread);
    assert_eq!(changed[1].thread, plans.thread);
    assert!(storage.fill_details(&read).unwrap().is_empty());
}

#[test]
fn a_reply_that_lost_its_headers_joins_the_conversation_of_its_subject() {
    let (mut storage, _, inbox) = with_inbox();
    let first = storage
        .insert_messages(inbox, vec![subjected("a@x", "Lunch plans", 10, &[])])
        .unwrap()
        .added
        .remove(0);

    let reply = storage
        .insert_messages(
            inbox,
            vec![subjected("b@x", "AW: Re: Lunch plans", 20, &[])],
        )
        .unwrap()
        .added
        .remove(0);
    // Not a reply: it merely has the same subject.
    let unrelated = storage
        .insert_messages(inbox, vec![subjected("c@x", "Lunch plans", 30, &[])])
        .unwrap()
        .added
        .remove(0);
    let other = storage
        .insert_messages(inbox, vec![subjected("d@x", "Re: Dinner plans", 40, &[])])
        .unwrap()
        .added
        .remove(0);

    assert_eq!(reply.thread, first.thread);
    assert_ne!(unrelated.thread, first.thread);
    assert_ne!(other.thread, first.thread);
    assert_eq!(storage.thread(first.thread).unwrap().len(), 2);
}

#[test]
fn the_subject_rule_has_a_time_window_and_yields_to_references() {
    const WINDOW: i64 = 30 * 24 * 60 * 60;
    let (mut storage, _, inbox) = with_inbox();
    let first = storage
        .insert_messages(inbox, vec![subjected("a@x", "Lunch plans", 100, &[])])
        .unwrap()
        .added
        .remove(0);

    let in_window = storage
        .insert_messages(
            inbox,
            vec![subjected("b@x", "Re: Lunch plans", 100 + WINDOW, &[])],
        )
        .unwrap()
        .added
        .remove(0);
    let standup = storage
        .insert_messages(inbox, vec![subjected("s@x", "Standup", 101, &[])])
        .unwrap()
        .added
        .remove(0);
    let too_late = storage
        .insert_messages(
            inbox,
            vec![subjected("c@x", "Re: Standup", 101 + WINDOW + 1, &[])],
        )
        .unwrap()
        .added
        .remove(0);
    // A reply that names a parent the store never saw is not guessed.
    let named = storage
        .insert_messages(
            inbox,
            vec![subjected("d@x", "Re: Lunch plans", 200, &["gone@x"])],
        )
        .unwrap()
        .added
        .remove(0);

    assert_eq!(in_window.thread, first.thread);
    assert_ne!(too_late.thread, standup.thread);
    assert_ne!(named.thread, first.thread);
}

#[test]
fn a_reply_without_a_message_id_still_joins_by_subject() {
    let (mut storage, _, inbox) = with_inbox();
    let first = storage
        .insert_messages(inbox, vec![subjected("", "Plans", 10, &[])])
        .unwrap()
        .added
        .remove(0);

    let reply = storage
        .insert_messages(inbox, vec![subjected("", "Re: Plans", 20, &[])])
        .unwrap()
        .added
        .remove(0);

    assert_eq!(reply.thread, first.thread);
}

#[test]
fn what_a_message_says_about_its_urgency_privacy_and_list_survives_storage() {
    let (mut storage, _, inbox) = with_inbox();

    let added = storage
        .insert_messages(
            inbox,
            vec![NewMessage {
                priority: Some(fluxmail_proto::Priority::High),
                sensitivity: Some(fluxmail_proto::Sensitivity::CompanyConfidential),
                list_id: Some("dev.lists.example.org".to_owned()),
                unsubscribe_hint: Some(fluxmail_proto::UnsubscribeHint::OneClick),
                ..message(1, 10)
            }],
        )
        .unwrap()
        .added;
    let plain = storage
        .insert_messages(inbox, vec![message(2, 20)])
        .unwrap()
        .added;

    let [read] = storage
        .summaries(&[added[0].id])
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(read.priority, Some(fluxmail_proto::Priority::High));
    assert_eq!(
        read.sensitivity,
        Some(fluxmail_proto::Sensitivity::CompanyConfidential)
    );
    assert_eq!(read.list_id.as_deref(), Some("dev.lists.example.org"));
    assert_eq!(
        read.unsubscribe_hint,
        Some(fluxmail_proto::UnsubscribeHint::OneClick)
    );
    let [read] = storage
        .summaries(&[plain[0].id])
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        (
            read.priority,
            read.sensitivity,
            read.list_id,
            read.unsubscribe_hint
        ),
        (None, None, None, None)
    );
}

/// Every page of a search, by the position of the last message of the page
/// before it.
fn paged(
    storage: &SqliteStorage,
    scope: SearchScope,
    criteria: &SearchCriteria,
    size: u32,
) -> Vec<Vec<MessageId>> {
    let mut pages: Vec<Vec<MessageId>> = Vec::new();
    let mut after = None;
    loop {
        let page = storage.search(scope, criteria, after, size).unwrap();
        let Some(last) = page.last() else {
            return pages;
        };
        after = Some((last.date, last.id));
        let full = page.len() == usize::try_from(size).unwrap();
        pages.push(ids(&page));
        if !full {
            return pages;
        }
        assert!(pages.len() < 100, "the pages never end: {pages:?}");
    }
}

#[test]
fn correspondence_matches_only_complete_header_addresses_before_paging() {
    use fluxmail_proto::{Correspondence, CorrespondenceCursor, CorrespondenceDirection};

    let (mut storage, _, inbox) = with_inbox();
    let person = |address: &str| Correspondent {
        name: None,
        address: address.into(),
    };
    let exact = "grace@example.com";
    let alias = "alias@example.com";
    let rows = vec![
        NewMessage {
            uid: 1,
            date: 300,
            subject: "From address".into(),
            from: Some(person("GRACE@example.com")),
            ..NewMessage::default()
        },
        NewMessage {
            uid: 2,
            date: 300,
            subject: "To and Cc".into(),
            to: vec![person("someone@example.com"), person(exact)],
            cc: vec![person(alias)],
            ..NewMessage::default()
        },
        NewMessage {
            uid: 3,
            date: 200,
            subject: "Cc alias only".into(),
            cc: vec![person(alias)],
            ..NewMessage::default()
        },
        NewMessage {
            uid: 4,
            date: 500,
            subject: "Address substring".into(),
            from: Some(person("not-grace@example.com")),
            to: vec![person("grace@example.com.invalid")],
            ..NewMessage::default()
        },
        NewMessage {
            uid: 5,
            date: 500,
            subject: exact.into(),
            to: vec![Correspondent {
                name: Some(exact.into()),
                address: "someone@example.com".into(),
            }],
            ..NewMessage::default()
        },
        NewMessage {
            uid: 6,
            date: 400,
            subject: "Unsent draft".into(),
            to: vec![person(exact)],
            flags: MessageFlags {
                draft: true,
                ..MessageFlags::default()
            },
            ..NewMessage::default()
        },
    ];
    let added = storage.insert_messages(inbox, rows).unwrap().added;
    let mut messages = added.iter();
    let from = messages.next().unwrap();
    let to = messages.next().unwrap();
    let cc = messages.next().unwrap();
    let mut request = Correspondence {
        addresses: vec![format!(" {exact} "), alias.into(), exact.into()],
        direction: CorrespondenceDirection::All,
        account: None,
        exclude_thread: None,
        after: None,
        limit: 1,
    };
    let first = storage.correspondence(&request, 1).unwrap();
    assert_eq!(ids(&first), [to.id]);

    request.after = Some(CorrespondenceCursor {
        date: to.date,
        id: to.id,
    });
    assert_eq!(
        ids(&storage.correspondence(&request, 2).unwrap()),
        [from.id, cc.id]
    );

    request.after = None;
    request.direction = CorrespondenceDirection::From;
    assert_eq!(
        ids(&storage.correspondence(&request, 10).unwrap()),
        [from.id]
    );

    request.direction = CorrespondenceDirection::To;
    assert_eq!(
        ids(&storage.correspondence(&request, 10).unwrap()),
        [to.id, cc.id]
    );

    request.addresses = vec![" ".into()];
    assert!(storage.correspondence(&request, 10).unwrap().is_empty());
}

#[test]
fn correspondence_lists_and_counts_each_server_message_once() {
    use fluxmail_proto::{Correspondence, CorrespondenceDirection, CorrespondenceStats};

    let (mut storage, ada, inbox) = with_inbox();
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let all = add_mailbox(&mut storage, ada.id, "all", MailboxRole::All);
    let sent = add_mailbox(&mut storage, ada.id, "Sent", MailboxRole::Sent);
    let archive = add_mailbox(&mut storage, ada.id, "Archive", MailboxRole::Archive);
    let bob_inbox = add_mailbox(&mut storage, bob.id, "INBOX", MailboxRole::Inbox);
    let grace = "grace@example.com";
    let thread = ThreadLinks {
        server_thread: Some("conversation".to_owned()),
        ..ThreadLinks::default()
    };
    let to_grace = |remote: &str, date| NewMessage {
        to: vec![person(grace)],
        links: thread.clone(),
        ..remote_message(remote, date)
    };
    let from_grace = |uid, email: &str, date| NewMessage {
        uid,
        email_id: Some(email.to_owned()),
        date,
        from: Some(person("Grace@Example.com")),
        ..NewMessage::default()
    };
    let mut insert = |mailbox, message| {
        storage
            .insert_messages(mailbox, vec![message])
            .unwrap()
            .added
            .remove(0)
    };
    // The All Mail copy comes first; the Sent copy stands for the message.
    let all_copy = insert(all, to_grace("sent", 300));
    let sent_copy = insert(sent, to_grace("sent", 300));
    let reply = insert(all, to_grace("reply", 400));
    let inbox_copy = insert(inbox, from_grace(1, "email", 200));
    insert(archive, from_grace(1, "email", 200));
    let other_account = insert(
        bob_inbox,
        NewMessage {
            to: vec![person(grace)],
            ..remote_message("sent", 100)
        },
    );
    let plain = insert(
        inbox,
        NewMessage {
            uid: 2,
            date: 50,
            cc: vec![person(grace)],
            ..NewMessage::default()
        },
    );
    assert_eq!(all_copy.thread, sent_copy.thread);
    assert_eq!(reply.thread, sent_copy.thread);

    let request = Correspondence {
        addresses: vec![grace.into()],
        direction: CorrespondenceDirection::All,
        account: None,
        exclude_thread: None,
        after: None,
        limit: 10,
    };
    assert_eq!(
        ids(&storage.correspondence(&request, 10).unwrap()),
        [
            reply.id,
            sent_copy.id,
            inbox_copy.id,
            other_account.id,
            plain.id
        ]
    );

    let people = vec![
        vec![" GRACE@example.com ".to_owned()],
        vec![" ".to_owned()],
        vec!["nobody@example.com".to_owned(), grace.to_owned()],
        vec!["nobody@example.com".to_owned()],
    ];
    let everything = CorrespondenceStats {
        messages: 5,
        last: Some(400),
    };
    assert_eq!(
        storage.correspondence_stats(&people).unwrap(),
        [
            everything,
            CorrespondenceStats::default(),
            everything,
            CorrespondenceStats::default(),
        ]
    );

    // Neither copy of the open message is another message of its thread.
    for open in [all_copy.id, sent_copy.id] {
        assert_eq!(
            ids(&storage
                .thread_page(sent_copy.thread, open, None, 10)
                .unwrap()),
            [reply.id]
        );
    }
}

#[test]
fn a_search_across_folders_lists_one_copy_of_a_message_on_every_page() {
    let (mut storage, ada, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, ada.id, "All Mail", MailboxRole::All);
    let rows = || {
        [("g1", 900), ("g2", 800), ("g3", 700)]
            .map(|(id, date)| remote_message(id, date))
            .to_vec()
    };
    // The copies in All Mail come first, so their ids are the lower ones.
    let archived = ids(&storage.insert_messages(all, rows()).unwrap().added);
    let received = ids(&storage.insert_messages(inbox, rows()).unwrap().added);
    let wanted = text("remote");

    for scope in [SearchScope::All, SearchScope::Account(ada.id)] {
        assert_eq!(find(&storage, scope, wanted.clone()), received);
        assert_eq!(storage.search_ids(scope, &wanted).unwrap(), received);
        for size in 1..=4 {
            assert_eq!(paged(&storage, scope, &wanted, size).concat(), received);
        }
    }
    assert_eq!(
        find(&storage, SearchScope::Mailbox(all), wanted),
        archived,
        "one folder lists its own copies"
    );
}

#[test]
fn search_checks_originals_before_selecting_a_copy_and_applying_page_limits() {
    let (mut db, ada, inbox) = with_inbox();
    let archived = add_mailbox(&mut db, ada.id, "All Mail", MailboxRole::All);
    let rows = || {
        [("g1", 400), ("g2", 300), ("g3", 200)]
            .map(|(id, date)| NewMessage {
                raw: None,
                ..remote_message(id, date)
            })
            .to_vec()
    };
    let old = ids(&db.insert_messages(archived, rows()).unwrap().added);
    let new = ids(&db.insert_messages(inbox, rows()).unwrap().added);
    for id in old.iter().take(2).chain(new.iter().skip(1).take(1)) {
        db.set_message_body(*id, b"Subject: Remote\r\n\r\nTrip".to_vec(), String::new())
            .unwrap();
    }
    let by = |present| SearchCriteria {
        local_original: Some(present),
        ..SearchCriteria::default()
    };
    let first_saved = old.first().unwrap();
    let [first, second, third]: &[MessageId; 3] = new.as_slice().try_into().unwrap();
    for size in 1..=3 {
        assert_eq!(
            paged(&db, SearchScope::All, &by(true), size).concat(),
            [*first_saved, *second]
        );
        assert_eq!(
            paged(&db, SearchScope::All, &by(false), size).concat(),
            [*first, *third]
        );
    }
    assert_eq!(find(&db, SearchScope::Mailbox(inbox), by(true)), [*second]);
    db.set_message_body(*first, b"Subject: Trip".to_vec(), String::new())
        .unwrap();
    assert_eq!(find(&db, SearchScope::All, by(false)), [*third]);
}

#[test]
fn search_pages_follow_each_other_without_repeating_or_skipping_among_equal_dates() {
    let (mut storage, _account, inbox) = with_inbox();
    // Seven messages of one date, two of another, one newer than all.
    let rows = (1..=10)
        .map(|uid| NewMessage {
            uid,
            date: match uid {
                1..=7 => 500,
                8 | 9 => 400,
                _ => 900,
            },
            subject: format!("Invoice {uid}"),
            ..NewMessage::default()
        })
        .collect();
    storage.insert_messages(inbox, rows).unwrap();
    let invoices = text("invoice");
    let whole = find(&storage, SearchScope::All, invoices.clone());
    assert_eq!(whole.len(), 10);
    assert_eq!(
        storage.search_ids(SearchScope::All, &invoices).unwrap(),
        whole
    );
    // Newest first, and the greater id first among messages of one date.
    let dated: Vec<i64> = storage
        .search(SearchScope::All, &invoices, None, 100)
        .unwrap()
        .iter()
        .map(|message| message.date)
        .collect();
    assert_eq!(dated, [900, 500, 500, 500, 500, 500, 500, 500, 400, 400]);

    for size in 1..=11 {
        let pages = paged(&storage, SearchScope::All, &invoices, size);
        let flat: Vec<MessageId> = pages.iter().flatten().copied().collect();
        assert_eq!(flat, whole, "pages of {size}: {pages:?}");
    }
    // A page cut inside the messages of one date goes on from the next id.
    let first = storage
        .search(SearchScope::All, &invoices, None, 3)
        .unwrap();
    let last = first.last().unwrap();
    let rest = storage
        .search(SearchScope::All, &invoices, Some((last.date, last.id)), 100)
        .unwrap();
    assert_eq!([ids(&first), ids(&rest)].concat(), whole);
    // A position after everything, and one before everything.
    let oldest = storage
        .search(SearchScope::All, &invoices, None, 100)
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        storage
            .search(
                SearchScope::All,
                &invoices,
                Some((oldest.date, oldest.id)),
                10
            )
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage
            .search(
                SearchScope::All,
                &invoices,
                Some((i64::MAX, MessageId::new(i64::MAX))),
                100
            )
            .unwrap()
            .len(),
        10
    );
}

#[test]
fn a_role_scope_searches_the_folders_of_that_role_of_every_account() {
    let c = corpus();
    let (m1, m2, m3, m4, m5) = (c.m[0], c.m[1], c.m[2], c.m[3], c.m[4]);
    let role = |role| SearchScope::Role(role);
    // Ada's inbox and Bob's, together, newest first.
    assert_eq!(
        find(
            &c.storage,
            role(MailboxRole::Inbox),
            SearchCriteria::default()
        ),
        [m5, m4, m2, m1]
    );
    assert_eq!(
        find(&c.storage, role(MailboxRole::Inbox), text("quarterly")),
        [m5, m1]
    );
    assert_eq!(
        find(&c.storage, role(MailboxRole::Sent), text("quarterly")),
        [m3]
    );
    assert!(
        find(
            &c.storage,
            role(MailboxRole::Trash),
            SearchCriteria::default()
        )
        .is_empty()
    );

    // Filters and pages combine with it.
    let unread = SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(
        find(&c.storage, role(MailboxRole::Inbox), unread.clone()),
        [m5, m4, m1]
    );
    let flagged = SearchCriteria {
        flagged: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(find(&c.storage, role(MailboxRole::Sent), flagged), [m3]);
    assert_eq!(
        paged(&c.storage, role(MailboxRole::Inbox), &unread, 2),
        [vec![m5, m4], vec![m1]]
    );
}

fn with_files(storage: &mut SqliteStorage, id: MessageId, names: &[&str], types: &[&str]) {
    storage
        .set_message_text(
            id,
            &MessageText {
                text: "See the attached files".to_owned(),
                has_attachments: !names.is_empty(),
                attachment_names: names.iter().map(|name| (*name).to_owned()).collect(),
                attachment_types: types.iter().map(|kind| (*kind).to_owned()).collect(),
                ..MessageText::default()
            },
        )
        .unwrap();
}

#[test]
fn file_names_and_types_are_searched_like_text_with_short_criteria_scanned() {
    let mut c = corpus();
    let (m1, m2, m3, m4) = (c.m[0], c.m[1], c.m[2], c.m[3]);
    with_files(
        &mut c.storage,
        m1,
        &["Report-Q3.PDF", "résumé 简历.docx"],
        &[
            "application/pdf",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ],
    );
    with_files(&mut c.storage, m2, &["a_b%.txt"], &["text/plain"]);
    with_files(&mut c.storage, m4, &["beach.jpg"], &["image/jpeg"]);
    // m3 never had its body read: it has no file names to match.
    let name = |needle: &str| SearchCriteria {
        attachment_name: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    let kind = |needle: &str| SearchCriteria {
        attachment_type: Some(needle.to_owned()),
        ..SearchCriteria::default()
    };
    let all = |criteria| find(&c.storage, SearchScope::All, criteria);

    // Three characters and more go through the index, in any case and script.
    assert_eq!(all(name("report-q3")), [m1]);
    assert_eq!(all(name(" .pdf ")), [m1], "trimmed");
    assert_eq!(all(name("简历")), [m1], "two characters of another script");
    assert_eq!(all(name("简历.doc")), [m1]);
    assert_eq!(all(name("RÉSUMÉ")), [m1]);
    assert_eq!(all(name("beach")), [m4]);
    assert!(all(name("holiday")).is_empty());
    // Under three characters they are matched as literal substrings.
    assert_eq!(all(name("q3")), [m1]);
    assert_eq!(all(name("jp")), [m4]);
    assert_eq!(all(name("_b")), [m2], "an underscore is no wildcard");
    assert_eq!(all(name("%.")), [m2], "a percent sign is no wildcard");
    assert!(all(name("zz")).is_empty());

    assert_eq!(all(kind("application/pdf")), [m1]);
    assert_eq!(all(kind("IMAGE/")), [m4]);
    assert_eq!(all(kind("word")), [m1]);
    assert_eq!(all(kind("text")), [m2]);
    assert_eq!(all(kind("pd")), [m1], "a short type is scanned");
    assert!(all(kind("audio/")).is_empty());

    // Both, and with other criteria.
    let both = SearchCriteria {
        attachment_name: Some("report".to_owned()),
        attachment_type: Some("pdf".to_owned()),
        ..SearchCriteria::default()
    };
    assert_eq!(all(both), [m1]);
    let mismatch = SearchCriteria {
        attachment_name: Some("report".to_owned()),
        attachment_type: Some("image/".to_owned()),
        ..SearchCriteria::default()
    };
    assert!(all(mismatch).is_empty());
    let in_ada_inbox = SearchCriteria {
        attachment_type: Some("/".to_owned()),
        text: Some("quarterly".to_owned()),
        ..SearchCriteria::default()
    };
    assert_eq!(all(in_ada_inbox), [m1]);
    assert!(!all(kind("/")).contains(&m3));
    // Blank criteria are no criteria.
    assert_eq!(all(name("   ")).len(), 5);

    // The names do not leak into the text criteria or their excerpts.
    assert!(all(text("beach")).is_empty());
    assert!(
        c.storage
            .search_snippets(&name("report"), &[m1])
            .unwrap()
            .is_empty()
    );

    // Reading the text again with other files replaces them; the same ones
    // change nothing.
    with_files(&mut c.storage, m1, &["notes.txt"], &["text/plain"]);
    assert!(find(&c.storage, SearchScope::All, name("report")).is_empty());
    assert_eq!(find(&c.storage, SearchScope::All, name("notes")), [m1]);
    with_files(&mut c.storage, m1, &[], &[]);
    assert!(find(&c.storage, SearchScope::All, name("notes")).is_empty());
}

#[test]
fn a_copy_keeps_the_file_names_of_its_original_and_a_deleted_message_loses_them() {
    let mut c = corpus();
    let m1 = c.m[0];
    with_files(&mut c.storage, m1, &["contract.pdf"], &["application/pdf"]);
    let copy = c.storage.copy_messages(&[m1], c.sent, false).unwrap();
    let copied = copy[0].1.id;
    let named = SearchCriteria {
        attachment_name: Some("contract".to_owned()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        find(&c.storage, SearchScope::Mailbox(c.sent), named.clone()),
        [copied]
    );
    assert_eq!(
        find(&c.storage, SearchScope::All, named.clone()),
        [copied, m1]
    );
    c.storage.delete_messages(&[m1]).unwrap();
    assert_eq!(find(&c.storage, SearchScope::All, named), [copied]);
}

fn saved(name: &str, text: &str) -> Search {
    Search {
        scope: SearchScope::Role(MailboxRole::Inbox),
        criteria: SearchCriteria {
            text: Some(format!("{name} {text}")),
            unread: Some(true),
            ..SearchCriteria::default()
        },
        remote: false,
        limit: 30,
        cursor: None,
    }
}

fn saved_names(list: &[SavedSearch]) -> Vec<&str> {
    list.iter().map(|saved| saved.name.as_str()).collect()
}

#[test]
fn saved_searches_are_kept_listed_by_name_updated_and_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (zebra, apple) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        assert!(storage.saved_searches().unwrap().is_empty());
        let zebra = storage
            .insert_saved_search("zebra", &saved("zebra", "1"))
            .unwrap();
        let apple = storage
            .insert_saved_search("Apple", &saved("Apple", "2"))
            .unwrap();
        let mango = storage
            .insert_saved_search("mango", &saved("mango", "3"))
            .unwrap();
        assert!(zebra.id < apple.id && apple.id < mango.id);
        assert_eq!(zebra.search, saved("zebra", "1"));
        // By name regardless of case.
        assert_eq!(
            saved_names(&storage.saved_searches().unwrap()),
            ["Apple", "mango", "zebra"]
        );

        // A name another holds is a duplicate, whatever its case.
        assert!(matches!(
            storage.insert_saved_search("APPLE", &saved("x", "x")),
            Err(StorageError::Duplicate)
        ));
        assert!(matches!(
            storage.update_saved_search(mango.id, "zEbRa", &saved("x", "x")),
            Err(StorageError::Duplicate)
        ));
        assert_eq!(storage.saved_searches().unwrap().len(), 3);

        // Renaming and replacing keep the id; another case of its own name
        // is its own.
        let renamed = storage
            .update_saved_search(mango.id, "MANGO", &saved("MANGO", "4"))
            .unwrap()
            .unwrap();
        assert_eq!((renamed.id, renamed.name.as_str()), (mango.id, "MANGO"));
        let moved = storage
            .update_saved_search(mango.id, "Zulu", &saved("Zulu", "5"))
            .unwrap()
            .unwrap();
        assert_eq!(moved.search, saved("Zulu", "5"));
        assert_eq!(
            saved_names(&storage.saved_searches().unwrap()),
            ["Apple", "zebra", "Zulu"]
        );
        assert_eq!(
            storage
                .update_saved_search(SavedSearchId::new(999), "ghost", &saved("g", "g"))
                .unwrap(),
            None
        );

        assert!(storage.delete_saved_search(mango.id).unwrap());
        assert!(!storage.delete_saved_search(mango.id).unwrap());
        (zebra.id, apple.id)
    };

    // They survive reopening, and an id is not handed out again.
    let mut storage = SqliteStorage::open(&path).unwrap();
    let kept = storage.saved_searches().unwrap();
    assert_eq!(saved_names(&kept), ["Apple", "zebra"]);
    assert_eq!((kept[0].id, kept[1].id), (apple, zebra));
    assert_eq!(kept[1].search, saved("zebra", "1"));
    let again = storage
        .insert_saved_search("again", &saved("again", "6"))
        .unwrap();
    assert!(again.id > zebra.max(apple));
}

fn template_draft(subject: &str) -> TemplateDraft {
    TemplateDraft {
        identity: None,
        to: vec![person("team@example.org")],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.to_owned(),
        text: Some("Dear {{name}}".to_owned()),
        html: None,
        attachments: vec![fluxmail_proto::NewAttachment {
            name: "terms.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            content_id: None,
            content: fluxmail_proto::AttachmentContent::Bytes(vec![1, 2, 3].into()),
        }],
    }
}

fn template_names(list: &[Template]) -> Vec<&str> {
    list.iter().map(|template| template.name.as_str()).collect()
}

#[test]
fn templates_are_kept_listed_by_name_updated_and_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (zebra, apple) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        assert!(storage.templates().unwrap().is_empty());
        let zebra = storage
            .insert_template("zebra", &template_draft("1"))
            .unwrap();
        let apple = storage
            .insert_template("Apple", &template_draft("2"))
            .unwrap();
        let mango = storage
            .insert_template("mango", &template_draft("3"))
            .unwrap();
        assert!(zebra.id < apple.id && apple.id < mango.id);
        assert_eq!(zebra.draft, template_draft("1"));
        assert_eq!(storage.template(apple.id).unwrap(), Some(apple.clone()));
        assert_eq!(storage.template(TemplateId::new(999)).unwrap(), None);
        // By name regardless of case.
        assert_eq!(
            template_names(&storage.templates().unwrap()),
            ["Apple", "mango", "zebra"]
        );

        // A name another holds is a duplicate, whatever its case.
        assert!(matches!(
            storage.insert_template("APPLE", &template_draft("x")),
            Err(StorageError::Duplicate)
        ));
        assert!(matches!(
            storage.update_template(mango.id, "zEbRa", &template_draft("x")),
            Err(StorageError::Duplicate)
        ));
        assert_eq!(storage.templates().unwrap().len(), 3);

        // Renaming and replacing keep the id; another case of its own name
        // is its own.
        let renamed = storage
            .update_template(mango.id, "MANGO", &template_draft("4"))
            .unwrap()
            .unwrap();
        assert_eq!((renamed.id, renamed.name.as_str()), (mango.id, "MANGO"));
        let moved = storage
            .update_template(mango.id, "Zulu", &template_draft("5"))
            .unwrap()
            .unwrap();
        assert_eq!(moved.draft, template_draft("5"));
        assert_eq!(
            template_names(&storage.templates().unwrap()),
            ["Apple", "zebra", "Zulu"]
        );
        assert_eq!(
            storage
                .update_template(TemplateId::new(999), "ghost", &template_draft("g"))
                .unwrap(),
            None
        );

        assert!(storage.delete_template(mango.id).unwrap());
        assert!(!storage.delete_template(mango.id).unwrap());
        (zebra.id, apple.id)
    };

    // They survive reopening, attachment bytes included, and an id is not
    // handed out again.
    let mut storage = SqliteStorage::open(&path).unwrap();
    let kept = storage.templates().unwrap();
    assert_eq!(template_names(&kept), ["Apple", "zebra"]);
    assert_eq!((kept[0].id, kept[1].id), (apple, zebra));
    assert_eq!(kept[1].draft, template_draft("1"));
    let again = storage
        .insert_template("again", &template_draft("6"))
        .unwrap();
    assert!(again.id > zebra.max(apple));
}

#[test]
fn reply_reminders_list_soonest_first_replace_and_go_with_their_message() {
    let (mut storage, account, inbox) = with_inbox();
    let inserted = storage
        .insert_messages(
            inbox,
            vec![message(1, 100), message(2, 200), message(3, 300)],
        )
        .unwrap();
    let [first, second, third] = [0, 1, 2].map(|index| inserted.added[index].id);
    let reminder = |message, due, fired| ReplyReminder {
        message,
        account: account.id,
        due,
        fired,
    };
    assert!(storage.reply_reminders().unwrap().is_empty());

    storage
        .put_reply_reminder(&reminder(first, 900, false))
        .unwrap();
    storage
        .put_reply_reminder(&reminder(second, 500, false))
        .unwrap();
    storage
        .put_reply_reminder(&reminder(third, 500, true))
        .unwrap();
    assert_eq!(
        storage.reply_reminders().unwrap(),
        [
            reminder(second, 500, false),
            reminder(third, 500, true),
            reminder(first, 900, false)
        ]
    );
    // Putting again replaces the message's reminder.
    storage
        .put_reply_reminder(&reminder(first, 100, true))
        .unwrap();
    assert_eq!(
        storage.reply_reminders().unwrap()[0],
        reminder(first, 100, true)
    );
    assert_eq!(storage.reply_reminders().unwrap().len(), 3);

    let unknown = MessageId::new(9999);
    assert_eq!(
        storage
            .reminded_messages(&[third, unknown, first, MessageId::new(1_000_000)])
            .unwrap()
            .len(),
        2
    );
    assert!(storage.reminded_messages(&[]).unwrap().is_empty());
    // A reminder needs its message.
    assert!(
        storage
            .put_reply_reminder(&reminder(unknown, 1, false))
            .is_err()
    );

    assert!(storage.delete_reply_reminder(second).unwrap());
    assert!(!storage.delete_reply_reminder(second).unwrap());
    // It goes with its message.
    storage.delete_messages(&[first]).unwrap();
    assert_eq!(
        storage.reply_reminders().unwrap(),
        [reminder(third, 500, true)]
    );
    assert_eq!(storage.reminded_messages(&[first, third]).unwrap(), [third]);
}

#[test]
fn a_large_set_of_messages_is_checked_for_reminders_whole() {
    let (mut storage, account, inbox) = with_inbox();
    let batch: Vec<NewMessage> = (1..=1000).map(|uid| message(uid, i64::from(uid))).collect();
    let added = storage.insert_messages(inbox, batch).unwrap().added;
    let ids = ids(&added);
    let reminded = [ids[5], ids[500], ids[999]];
    for message in reminded {
        storage
            .put_reply_reminder(&ReplyReminder {
                message,
                account: account.id,
                due: 10,
                fired: false,
            })
            .unwrap();
    }

    let mut found = storage.reminded_messages(&ids).unwrap();
    found.sort();
    assert_eq!(found, reminded);
}

fn policy(mailbox: MailboxId, days: u32, action: RetentionAction) -> RetentionPolicy {
    RetentionPolicy {
        mailbox,
        older_than_days: days,
        action,
        archive: None,
        only_read: true,
        skip_flagged: false,
    }
}

#[test]
fn retention_policies_are_kept_one_per_folder_and_go_with_their_folder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (inbox, archive) = {
        let (mut storage, account, inbox) = {
            let mut storage = SqliteStorage::open(&path).unwrap();
            let account = storage
                .insert_account(&new_account("Ada", "ada@example.com"))
                .unwrap();
            let inbox = add_mailbox(&mut storage, account.id, "INBOX", MailboxRole::Inbox);
            (storage, account, inbox)
        };
        let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
        assert!(storage.retention_policies().unwrap().is_empty());

        for action in [
            RetentionAction::Archive,
            RetentionAction::Trash,
            RetentionAction::Delete,
        ] {
            storage
                .put_retention_policy(&policy(inbox, 30, action))
                .unwrap();
            assert_eq!(
                storage.retention_policies().unwrap(),
                [policy(inbox, 30, action)]
            );
        }
        let spare = RetentionPolicy {
            only_read: false,
            skip_flagged: true,
            ..policy(archive, 365, RetentionAction::Delete)
        };
        storage.put_retention_policy(&spare).unwrap();
        assert_eq!(
            storage.retention_policies().unwrap(),
            [policy(inbox, 30, RetentionAction::Delete), spare]
        );
        // A policy needs its folder.
        assert!(
            storage
                .put_retention_policy(&policy(MailboxId::new(999), 1, RetentionAction::Delete))
                .is_err()
        );
        assert!(storage.delete_retention_policy(archive).unwrap());
        assert!(!storage.delete_retention_policy(archive).unwrap());
        storage.put_retention_policy(&spare).unwrap();
        (inbox, archive)
    };

    // They survive reopening, and a folder takes its policy with it.
    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.retention_policies().unwrap().len(), 2);
    storage.delete_mailbox(archive).unwrap();
    assert_eq!(
        storage.retention_policies().unwrap(),
        [policy(inbox, 30, RetentionAction::Delete)]
    );
}

#[test]
fn a_retention_policy_keeps_its_archive_folder_until_that_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, _observer, account, inbox) = with_inbox_on_disk(&dir);
    let receipts = add_mailbox(&mut storage, account.id, "Receipts", MailboxRole::Other);
    let filing = RetentionPolicy {
        archive: Some(receipts),
        ..policy(inbox, 30, RetentionAction::Archive)
    };
    storage.put_retention_policy(&filing).unwrap();
    assert_eq!(storage.retention_policies().unwrap(), [filing]);

    storage.delete_mailbox(receipts).unwrap();
    assert_eq!(
        storage.retention_policies().unwrap(),
        [policy(inbox, 30, RetentionAction::Archive)]
    );
}

#[test]
fn an_unknown_retention_action_surfaces_as_a_storage_error() {
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, _observer, _account, inbox) = with_inbox_on_disk(&dir);
    storage
        .put_retention_policy(&policy(inbox, 30, RetentionAction::Archive))
        .unwrap();
    Connection::open(dir.path().join("fluxmail.sqlite"))
        .unwrap()
        .execute("UPDATE retention_policies SET action = 'shred'", [])
        .unwrap();

    assert!(matches!(
        storage.retention_policies(),
        Err(StorageError::Backend(_))
    ));
}

#[test]
fn site_icons_are_kept_by_domain_and_replaced() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let shown = engine::SiteIconRecord {
        domain: "github.com".to_owned(),
        icon: Some(fluxmail_proto::SiteIcon {
            media_type: "image/png".to_owned(),
            data: b"\x89PNG".to_vec().into(),
        }),
        checked_at: 10,
    };
    let none = engine::SiteIconRecord {
        domain: "example.net".to_owned(),
        icon: None,
        checked_at: 20,
    };
    storage.put_site_icon(&shown).unwrap();
    storage.put_site_icon(&none).unwrap();
    assert_eq!(storage.site_icons().unwrap(), [none.clone(), shown.clone()]);
    assert_eq!(
        storage.site_icon("github.com").unwrap(),
        Some(shown.clone())
    );
    let gone = engine::SiteIconRecord {
        icon: None,
        checked_at: 30,
        ..shown
    };
    storage.put_site_icon(&gone).unwrap();
    assert_eq!(storage.site_icon("github.com").unwrap(), Some(gone));
}

#[test]
fn sender_logos_are_kept_by_domain_and_replaced() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    let logo = fluxmail_proto::SenderLogo {
        domain: "example.org".to_owned(),
        selector: "default".to_owned(),
        svg: b"<svg/>".to_vec().into(),
        verified: true,
        certificate: Some(fluxmail_proto::MarkCertificate {
            issuer: "DigiCert, Inc.".to_owned(),
            subject: "Example Org".to_owned(),
            not_before: 1,
            not_after: 2,
        }),
    };
    let shown = engine::SenderLogoRecord {
        domain: "mail.example.org".to_owned(),
        logo: Some(logo),
        checked_at: 10,
    };
    let none = engine::SenderLogoRecord {
        domain: "example.net".to_owned(),
        logo: None,
        checked_at: 20,
    };
    storage.put_sender_logo(&shown).unwrap();
    storage.put_sender_logo(&none).unwrap();
    assert_eq!(
        storage.sender_logos().unwrap(),
        [none.clone(), shown.clone()]
    );
    assert_eq!(
        storage.sender_logo("mail.example.org").unwrap(),
        Some(shown.clone())
    );
    assert_eq!(storage.sender_logo("example.com").unwrap(), None);

    let gone = engine::SenderLogoRecord {
        logo: None,
        checked_at: 30,
        ..shown
    };
    storage.put_sender_logo(&gone).unwrap();
    assert_eq!(storage.sender_logos().unwrap(), [none, gone]);
}

fn view_ids(storage: &SqliteStorage, view: MailView) -> Vec<MessageId> {
    ids(&storage
        .messages(MessageScope::View(view), None, 100)
        .unwrap())
}

#[test]
fn tags_are_unique_by_name_and_strip_from_messages_when_removed() {
    let mut storage = SqliteStorage::open_in_memory().unwrap();
    assert!(storage.tags().unwrap().is_empty());

    let work = storage.insert_tag("Work", KeywordHue::Blue).unwrap();
    let home = storage.insert_tag("home", KeywordHue::Green).unwrap();
    assert_eq!(work.name, "Work");
    assert_eq!(work.color, KeywordHue::Blue);
    assert_eq!(
        storage.tags().unwrap(),
        [home.clone(), work.clone()],
        "by name regardless of case"
    );
    assert!(matches!(
        storage.insert_tag("work", KeywordHue::Red),
        Err(StorageError::Duplicate)
    ));
    assert!(matches!(
        storage.insert_tag("HOME", KeywordHue::Red),
        Err(StorageError::Duplicate)
    ));

    let updated = storage
        .update_tag(home.id, "Home", KeywordHue::Teal)
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "Home");
    assert_eq!(updated.color, KeywordHue::Teal);
    assert_eq!(updated.id, home.id);
    assert!(
        storage
            .update_tag(TagId::new(99), "x", KeywordHue::Red)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        storage.update_tag(home.id, "WORK", KeywordHue::Red),
        Err(StorageError::Duplicate)
    ));

    let (mut storage, _ada, inbox) = with_inbox();
    let work = storage.insert_tag("Work", KeywordHue::Blue).unwrap();
    let home = storage.insert_tag("Home", KeywordHue::Green).unwrap();
    let m1 = storage
        .insert_messages(inbox, vec![message(1, 1)])
        .unwrap()
        .added[0]
        .id;
    let m2 = storage
        .insert_messages(inbox, vec![message(2, 2)])
        .unwrap()
        .added[0]
        .id;
    assert_eq!(
        storage
            .set_message_tags(&[(m1, vec![work.id, home.id, work.id])])
            .unwrap()[0]
            .tags,
        [work.id, home.id],
        "sorted and without duplicates"
    );
    assert_eq!(
        ids(&storage.tagged_messages(work.id).unwrap()),
        [m1],
        "only local tags"
    );
    assert!(
        storage
            .set_message_tags(&[(m2, vec![home.id])])
            .unwrap()
            .len()
            == 1
    );
    assert_eq!(ids(&storage.tagged_messages(home.id).unwrap()), [m1, m2]);

    assert!(storage.delete_tag(TagId::new(99)).unwrap().is_none());
    let removed = storage.delete_tag(work.id).unwrap().unwrap();
    assert_eq!(removed.id, work.id);
    assert_eq!(storage.tags().unwrap(), vec![home.clone()]);
    assert_eq!(storage.summaries(&[m1]).unwrap()[0].tags, [home.id]);
    assert!(storage.tagged_messages(work.id).unwrap().is_empty());
}

#[test]
fn tag_names_with_quotes_are_parameterized_in_views_and_search() {
    let (mut storage, _account, inbox) = with_inbox();
    let tag = storage.insert_tag("O'Brien", KeywordHue::Blue).unwrap();
    let local = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    let mut keyword = message(2, 20);
    keyword.keywords = vec!["o'brien".to_owned()];
    let by_keyword = storage.insert_messages(inbox, vec![keyword]).unwrap().added[0].id;
    storage.set_message_tags(&[(local, vec![tag.id])]).unwrap();

    assert_eq!(
        view_ids(&storage, MailView::Tag(tag.id)),
        [by_keyword, local]
    );
    let found = ids(&storage
        .search(
            SearchScope::All,
            &SearchCriteria {
                tag: Some(tag.id),
                ..SearchCriteria::default()
            },
            None,
            100,
        )
        .unwrap());
    assert_eq!(found, [by_keyword, local]);
    let rows = storage.keyword_messages("O'Brien").unwrap();
    assert_eq!(ids(&rows), [by_keyword]);
}

#[test]
fn attachment_queue_scopes_before_limiting_and_keeps_unknowns() {
    let (mut storage, account, inbox) = with_inbox();
    let other = storage
        .insert_account(&new_account("Lin", "lin@example.com"))
        .unwrap();
    let other_inbox = add_mailbox(&mut storage, other.id, "INBOX", MailboxRole::Inbox);
    let junk = add_mailbox(&mut storage, account.id, "Junk", MailboxRole::Junk);
    let mut plain = message(3, 30);
    plain.has_attachments = Some(false);
    let mut file = message(2, 10);
    file.has_attachments = Some(true);
    let added = storage
        .insert_messages(inbox, vec![message(1, 10), file, plain, message(4, 40)])
        .unwrap()
        .added;
    storage.set_snoozed(&[added[3].id], Some(100)).unwrap();
    storage.insert_messages(junk, vec![message(5, 50)]).unwrap();
    let elsewhere = storage
        .insert_messages(other_inbox, vec![message(6, 60)])
        .unwrap()
        .added[0]
        .id;
    assert_eq!(
        ids(&storage.attachment_pending(None, None, 10).unwrap()),
        [elsewhere, added[1].id, added[0].id]
    );
    let scope = Some(account.id);
    let page = storage.attachment_pending(scope, None, 1).unwrap();
    assert_eq!(ids(&page), [added[1].id]);
    let next = storage
        .attachment_pending(scope, Some(page[0].id), 10)
        .unwrap();
    assert_eq!(ids(&next), [added[0].id]);
    // A pre-upgrade listing may have missed a message/rfc822 wrapper.
    storage
        .set_message_structure(added[2].id, b"cached MIME tree".to_vec())
        .unwrap();
    assert_eq!(
        ids(&storage.attachment_pending(scope, None, 1).unwrap()),
        [added[2].id]
    );
}

fn catalog_file() -> fluxmail_proto::Attachment {
    fluxmail_proto::Attachment {
        part: PartId("1.2".into()),
        name: Some("note.txt".into()),
        mime_type: "text/plain".into(),
        size: 40,
        content_id: None,
        inline: false,
        location: fluxmail_proto::AttachmentLocation::Remote,
    }
}

fn listing(files: &[fluxmail_proto::Attachment], incomplete: bool) -> AttachmentListing {
    AttachmentListing {
        files: files.to_vec(),
        incomplete,
        refused: false,
    }
}

fn attachment_total(storage: &SqliteStorage, query: &str) -> u32 {
    storage
        .attachment_results(
            &fluxmail_proto::AttachmentFilter {
                query: query.to_owned(),
                ..Default::default()
            },
            0,
            10,
        )
        .unwrap()
        .total
}

#[test]
fn attachment_publication_rejects_stale_parses_and_rolls_back_all_siblings() {
    let (mut storage, _, inbox) = with_inbox();
    let id = storage
        .insert_messages(inbox, vec![message(1, 1)])
        .unwrap()
        .added[0]
        .id;
    let unread = storage.attachment_token(id).unwrap();
    let part = PartId("2".into());
    storage
        .set_message_part(id, &part, b"old payload".to_vec())
        .unwrap();
    storage
        .set_message_body(id, b"one".to_vec(), String::new())
        .unwrap();
    assert_eq!(storage.body_len(id).unwrap(), Some(3));
    let one = storage.attachment_token(id).unwrap();
    assert_ne!(one, unread);
    storage
        .set_message_body(id, b"two".to_vec(), String::new())
        .unwrap();
    assert_eq!(storage.message_part(id, &part).unwrap(), None);
    storage
        .set_message_body(id, b"one".to_vec(), String::new())
        .unwrap();
    // Neither what was known before the body, nor the same bytes earlier.
    for stale in [unread, one] {
        assert!(
            !storage
                .index_attachments(id, stale, listing(&[catalog_file()], false))
                .unwrap()
        );
    }

    let token = storage.attachment_token(id).unwrap();
    let mut invalid = catalog_file();
    invalid.part = PartId("2".into());
    invalid.size = u64::MAX;
    assert!(
        storage
            .index_attachments(id, token, listing(&[catalog_file(), invalid], false))
            .is_err()
    );
    assert_eq!(
        ids(&storage.attachment_pending(None, None, 1).unwrap()),
        [id]
    );
    // A subject that changed since the parse began is the one searched.
    storage.set_message_subject(id, "Changed").unwrap();
    assert!(
        storage
            .index_attachments(id, token, listing(&[catalog_file()], false))
            .unwrap()
    );
    assert_eq!(attachment_total(&storage, "changed"), 1);
    let results = |storage: &SqliteStorage| {
        storage
            .attachment_results(&Default::default(), 0, 1)
            .unwrap()
    };
    let published = results(&storage);
    assert!(
        storage
            .index_attachments(id, token, listing(&[], false))
            .unwrap()
    );
    assert_eq!(published.total, 1);
    assert_eq!(results(&storage), published);

    storage.delete_messages(&[id]).unwrap();
    assert_eq!(storage.attachment_generation(id).unwrap(), None);
    assert!(
        !storage
            .index_attachments(id, token, listing(&[catalog_file()], false))
            .unwrap()
    );
}

#[test]
fn moves_snoozes_and_headers_keep_listed_files_and_another_message_does_not() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let id = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    let file = catalog_file();
    storage
        .index_attachments(id, None, listing(std::slice::from_ref(&file), false))
        .unwrap();
    storage
        .set_message_part(id, &file.part, vec![1; 7])
        .unwrap();
    let generation = storage.attachment_generation(id).unwrap();
    let kept = |storage: &SqliteStorage| {
        assert_eq!(storage.attachment_generation(id).unwrap(), generation);
        assert!(storage.part_cached(id, &file.part).unwrap());
        assert!(
            storage
                .attachment_pending(None, None, 1)
                .unwrap()
                .is_empty()
        );
    };
    let place = |uid| Relocation {
        id,
        mailbox: archive,
        uid: Some(uid),
        remote_id: None,
    };

    storage.move_messages(&[id], archive, true).unwrap();
    kept(&storage);
    storage.relocate_messages(&[place(77)]).unwrap();
    kept(&storage);
    storage.set_snoozed(&[id], Some(100)).unwrap();
    kept(&storage);
    assert_eq!(attachment_total(&storage, ""), 0);
    storage.set_snoozed(&[id], None).unwrap();
    storage.set_message_subject(id, "Renamed").unwrap();
    kept(&storage);
    assert_eq!(attachment_total(&storage, "renamed"), 1);

    // The settled row takes the uid of another message of its mailbox.
    storage.relocate_messages(&[place(99)]).unwrap();
    assert_ne!(storage.attachment_generation(id).unwrap(), generation);
    assert!(!storage.part_cached(id, &file.part).unwrap());
    assert_eq!(attachment_total(&storage, ""), 0);
    assert_eq!(
        ids(&storage.attachment_pending(None, None, 1).unwrap()),
        [id]
    );
}

#[test]
fn a_first_body_keeps_the_generation_only_with_the_files_listed_before() {
    let (mut storage, _, inbox) = with_inbox();
    let id = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    let file = catalog_file();
    storage.set_message_structure(id, b"tree".to_vec()).unwrap();
    storage
        .index_attachments(id, None, listing(std::slice::from_ref(&file), true))
        .unwrap();
    let generation = storage.attachment_generation(id).unwrap();
    let source = fluxmail_proto::AttachmentRef {
        message: id,
        generation: generation.unwrap(),
        part: file.part.clone(),
    };
    assert!(storage.retain_attachment(&source, Some(&[1; 7])).unwrap());
    storage
        .record_attachment_use(id, &file.part, source.generation)
        .unwrap();
    let recent = fluxmail_proto::AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    storage
        .set_message_body(id, b"whole".to_vec(), String::new())
        .unwrap();
    let mut local = file.clone();
    local.location = fluxmail_proto::AttachmentLocation::LocalMessage;
    local.size = 41;
    storage
        .index_attachments(id, None, listing(std::slice::from_ref(&local), false))
        .unwrap();
    assert_eq!(storage.attachment_generation(id).unwrap(), generation);
    let results = storage
        .attachment_results(&Default::default(), 0, 1)
        .unwrap();
    assert_eq!((results.total, results.incomplete), (1, 0));
    assert_eq!(
        storage.attachment_results(&recent, 0, 1).unwrap().groups[0].retained,
        std::slice::from_ref(&file.part)
    );

    local.name = Some("other.txt".into());
    storage
        .index_attachments(id, None, listing(std::slice::from_ref(&local), false))
        .unwrap();
    assert_ne!(storage.attachment_generation(id).unwrap(), generation);
    assert!(!storage.part_cached(id, &file.part).unwrap());
    assert_eq!(storage.attachment_results(&recent, 0, 1).unwrap().total, 0);
    let results = storage
        .attachment_results(&Default::default(), 0, 1)
        .unwrap();
    assert_eq!(results.groups[0].group.attachments, [local]);
}

#[test]
fn refused_listings_wait_again_only_when_asked_for() {
    let (mut storage, account, inbox) = with_inbox();
    let other = storage
        .insert_account(&new_account("Lin", "lin@example.com"))
        .unwrap();
    // Only the structure tells that the refused one has files.
    let mut plain = message(1, 10);
    plain.has_attachments = Some(false);
    let added = storage
        .insert_messages(inbox, vec![plain, message(2, 20)])
        .unwrap()
        .added;
    let (refused, opaque) = (added[0].id, added[1].id);
    storage
        .set_message_structure(refused, b"unreadable".to_vec())
        .unwrap();
    storage
        .index_attachments(
            refused,
            None,
            AttachmentListing {
                refused: true,
                ..listing(&[], true)
            },
        )
        .unwrap();
    storage
        .index_attachments(opaque, None, listing(&[], true))
        .unwrap();
    storage.insert_messages(inbox, vec![message(3, 5)]).unwrap();
    let waiting =
        |storage: &SqliteStorage| ids(&storage.attachment_pending(None, None, 10).unwrap());
    assert_eq!(waiting(&storage).len(), 1);
    let source = storage.attachment_revision().unwrap();
    storage.retry_attachments(Some(other.id)).unwrap();
    assert_eq!(storage.attachment_revision().unwrap(), source);
    storage.retry_attachments(Some(account.id)).unwrap();
    assert!(storage.attachment_revision().unwrap() > source);
    assert_eq!(waiting(&storage)[0], refused);
    assert_eq!(waiting(&storage).len(), 2);
    assert_eq!(storage.message_structure(refused).unwrap(), None);
}

/// Whether subscribers are told to look at the index again.
fn news<T>(storage: &mut SqliteStorage, change: impl FnOnce(&mut SqliteStorage) -> T) -> bool {
    let before = storage.attachment_revision().unwrap();
    change(storage);
    storage.attachment_revision().unwrap() != before
}

#[test]
fn only_listings_no_scan_asked_for_are_news() {
    let (mut storage, _, inbox) = with_inbox();
    let added = storage
        .insert_messages(inbox, vec![message(1, 1), message(2, 2), message(3, 3)])
        .unwrap()
        .added;
    let (scanned, opened, empty) = (added[0].id, added[1].id, added[2].id);
    let file = catalog_file();
    let found = |incomplete| listing(std::slice::from_ref(&file), incomplete);
    let token = storage.attachment_token(scanned).unwrap();
    assert!(!news(&mut storage, |s| s
        .index_attachments(scanned, token, found(false))
        .unwrap()));
    assert!(!news(&mut storage, |s| s
        .index_attachments(scanned, None, found(false))
        .unwrap()));
    assert!(news(&mut storage, |s| s
        .index_attachments(scanned, None, found(true))
        .unwrap()));
    let mut renamed = file.clone();
    renamed.name = Some("other.txt".into());
    assert!(news(&mut storage, |s| s
        .index_attachments(scanned, None, listing(&[renamed], true))
        .unwrap()));
    assert!(news(&mut storage, |s| s
        .index_attachments(opened, None, found(false))
        .unwrap()));
    assert!(!news(&mut storage, |s| s
        .index_attachments(empty, None, listing(&[], false))
        .unwrap()));
}

#[test]
fn a_structure_is_news_only_when_it_makes_a_message_wait() {
    let (mut storage, _, inbox) = with_inbox();
    let mut plain = message(4, 4);
    plain.has_attachments = Some(false);
    let added = storage
        .insert_messages(
            inbox,
            vec![message(1, 1), message(2, 2), message(3, 3), plain],
        )
        .unwrap()
        .added;
    let [waiting, settled, whole, hidden] = [0, 1, 2, 3].map(|at: usize| added[at].id);
    storage
        .set_message_body(whole, b"whole".to_vec(), String::new())
        .unwrap();
    for id in [settled, whole] {
        storage
            .index_attachments(id, None, listing(&[], false))
            .unwrap();
    }
    for (id, expected) in [
        (waiting, false),
        (whole, false),
        (settled, true),
        (hidden, true),
    ] {
        let told = news(&mut storage, |s| {
            s.set_message_structure(id, b"tree".to_vec()).unwrap()
        });
        assert_eq!(told, expected, "{id:?}");
    }
    assert_eq!(
        ids(&storage.attachment_pending(None, None, 5).unwrap()),
        [hidden, settled, waiting]
    );
}

#[test]
fn attachment_queue_survives_reopen_and_cache_changes_do_not_requeue_parsed_messages() {
    use fluxmail_proto::AttachmentLocation;
    let dir = tempfile::tempdir().unwrap();
    let (mut storage, observer, account, inbox) = with_inbox_on_disk(&dir);
    let added = storage
        .insert_messages(inbox, vec![message(1, 10), message(2, 10), message(3, 10)])
        .unwrap()
        .added;
    let scope = Some(account.id);
    let source = storage.attachment_revision().unwrap();
    let results = |storage: &SqliteStorage| {
        storage
            .attachment_results(&Default::default(), 0, 10)
            .unwrap()
    };
    let before = results(&storage).revision;
    let newest = storage
        .attachment_pending(scope, None, 1)
        .unwrap()
        .remove(0);
    assert_eq!(newest.id, added[2].id);
    let generation = storage.attachment_generation(newest.id).unwrap();
    let file = catalog_file();
    let token = storage.attachment_token(newest.id).unwrap();
    assert!(
        storage
            .index_attachments(newest.id, token, listing(std::slice::from_ref(&file), true))
            .unwrap()
    );
    let middle = storage
        .attachment_pending(scope, Some(newest.id), 1)
        .unwrap()
        .remove(0);
    assert_eq!(middle.id, added[1].id);
    assert!(
        storage
            .index_attachments(middle.id, None, listing(&[], false))
            .unwrap()
    );
    storage.set_flags(&[(newest.id, read())], true).unwrap();
    assert_eq!(storage.attachment_revision().unwrap(), source);
    let indexed = results(&storage);
    assert!(indexed.revision > before);
    assert_eq!((indexed.incomplete, indexed.total), (1, 1));
    drop(storage);
    drop(observer);

    let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(results(&storage), indexed);
    let pending = storage.attachment_pending(None, None, 10).unwrap();
    assert_eq!(ids(&pending), [added[0].id]);
    assert!(!storage.part_cached(newest.id, &file.part).unwrap());
    storage
        .set_message_part(newest.id, &file.part, vec![1; 7])
        .unwrap();
    assert!(storage.part_cached(newest.id, &file.part).unwrap());
    let cached = results(&storage);
    assert!(cached.revision > indexed.revision);
    let part = &cached.groups[0].group.attachments[0];
    assert_eq!((part.location, part.size), (AttachmentLocation::Cached, 7));
    storage.prune_parts(0).unwrap();
    assert_eq!(storage.attachment_revision().unwrap(), source);
    assert!(!storage.part_cached(newest.id, &file.part).unwrap());
    assert_eq!(results(&storage).groups[0].group.attachments, [file]);
    assert_eq!(
        storage.attachment_generation(newest.id).unwrap(),
        generation
    );
    assert_eq!(storage.attachment_pending(None, None, 10).unwrap(), pending);
}

#[test]
fn attachment_queue_tracks_visible_copies_across_accounts_snoozes_roles_and_deletion() {
    let (mut storage, account, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, account.id, "All", MailboxRole::All);
    let other = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let other_inbox = add_mailbox(&mut storage, other.id, "INBOX", MailboxRole::Inbox);
    let mut insert = |folder, date| {
        storage
            .insert_messages(folder, vec![remote_message("same", date)])
            .unwrap()
            .added[0]
            .id
    };
    let archived = insert(all, 30);
    let received = insert(inbox, 10);
    let elsewhere = insert(other_inbox, 40);
    let pending =
        |storage: &SqliteStorage, scope| ids(&storage.attachment_pending(scope, None, 10).unwrap());
    let scope = Some(account.id);
    assert_eq!(pending(&storage, None), [elsewhere, received]);
    assert_eq!(pending(&storage, scope), [received]);
    let source = storage.attachment_revision().unwrap();
    storage.set_snoozed(&[received], Some(100)).unwrap();
    assert!(storage.attachment_revision().unwrap() > source);
    assert_eq!(pending(&storage, scope), [archived]);
    storage.set_snoozed(&[received], None).unwrap();
    assert_eq!(pending(&storage, scope), [received]);
    upsert(
        &mut storage,
        account.id,
        &record("INBOX", MailboxRole::Trash),
    );
    assert_eq!(pending(&storage, scope), [archived]);
    upsert(
        &mut storage,
        account.id,
        &record("INBOX", MailboxRole::Inbox),
    );
    // Once listed, a copy shows its files as soon as it is the visible one.
    for id in [archived, received] {
        storage
            .index_attachments(id, None, listing(&[catalog_file()], false))
            .unwrap();
    }
    let shown = |storage: &SqliteStorage| {
        assert!(pending(storage, scope).is_empty());
        let results = storage
            .attachment_results(&Default::default(), 0, 10)
            .unwrap();
        results
            .groups
            .iter()
            .map(|found| found.group.message.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(&storage), [received]);
    let trash = add_mailbox(&mut storage, account.id, "Trash", MailboxRole::Trash);
    storage.move_messages(&[received], trash, true).unwrap();
    assert_eq!(shown(&storage), [archived]);
    storage.delete_messages(&[received]).unwrap();
    assert_eq!(shown(&storage), [archived]);
    storage.delete_account(account.id).unwrap();
    assert_eq!(pending(&storage, None), [elsewhere]);
}

#[test]
fn views_leave_out_snoozed_junk_and_trash_and_page_newest_first() {
    let (mut storage, account, inbox) = with_inbox();
    let junk = add_mailbox(&mut storage, account.id, "Junk", MailboxRole::Junk);
    let trash = add_mailbox(&mut storage, account.id, "Trash", MailboxRole::Trash);

    let mut starred = message(2, 20);
    starred.flags.flagged = true;
    let mut snoozed = message(3, 30);
    snoozed.flags.flagged = true;
    let mut junk_message = message(4, 40);
    junk_message.keywords = vec!["IMPORTANT".to_owned()];
    junk_message.priority = Some(Priority::High);
    let mut trash_message = message(5, 50);
    trash_message.keywords = vec!["Important".to_owned()];
    let mut snoozed_trash = message(7, 60);

    let plain = storage
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    let starred_id = storage.insert_messages(inbox, vec![starred]).unwrap().added[0].id;
    let snoozed_id = storage.insert_messages(inbox, vec![snoozed]).unwrap().added[0].id;
    let _junk = storage
        .insert_messages(junk, vec![junk_message])
        .unwrap()
        .added[0]
        .id;
    let trash_id = storage
        .insert_messages(trash, vec![trash_message])
        .unwrap()
        .added[0]
        .id;
    let snoozed_trash_id = storage
        .insert_messages(trash, vec![std::mem::take(&mut snoozed_trash)])
        .unwrap()
        .added[0]
        .id;
    storage.set_snoozed(&[snoozed_id], Some(1_000)).unwrap();
    storage
        .set_snoozed(&[snoozed_trash_id], Some(1_000))
        .unwrap();
    storage
        .put_reply_reminder(&ReplyReminder {
            message: trash_id,
            account: account.id,
            due: 50,
            fired: false,
        })
        .unwrap();
    storage
        .put_reply_reminder(&ReplyReminder {
            message: snoozed_id,
            account: account.id,
            due: 30,
            fired: false,
        })
        .unwrap();

    assert_eq!(
        view_ids(&storage, MailView::Everything),
        [starred_id, plain],
        "snoozed, junk and trash are out; newest first"
    );
    assert_eq!(view_ids(&storage, MailView::Starred), [starred_id]);
    assert_eq!(
        view_ids(&storage, MailView::Snoozed),
        [snoozed_trash_id, snoozed_id],
        "snoozed includes trash"
    );
    assert_eq!(
        view_ids(&storage, MailView::Reminders),
        [trash_id],
        "reminders include trash but leave out snoozed messages"
    );
    assert_eq!(
        view_ids(&storage, MailView::Important),
        Vec::<MessageId>::new(),
        "junk and trash are out even when important"
    );

    let first = storage
        .messages(MessageScope::View(MailView::Everything), None, 1)
        .unwrap();
    assert_eq!(ids(&first), [starred_id]);
    let second = storage
        .messages(
            MessageScope::View(MailView::Everything),
            Some(first[0].id),
            1,
        )
        .unwrap();
    assert_eq!(ids(&second), [plain]);

    let threads = storage
        .threads(MessageScope::View(MailView::Everything), None, 10)
        .unwrap();
    assert_eq!(threads.len(), 2);
}

#[test]
fn important_view_reads_keywords_priority_and_a_copy_in_an_important_folder() {
    let (mut storage, account, inbox) = with_inbox();
    let important_folder = add_mailbox(
        &mut storage,
        account.id,
        "Important",
        MailboxRole::Important,
    );
    let junk = add_mailbox(&mut storage, account.id, "Junk", MailboxRole::Junk);
    let trash = add_mailbox(&mut storage, account.id, "Trash", MailboxRole::Trash);

    let mut by_keyword = message(1, 10);
    by_keyword.keywords = vec!["important".to_owned()];
    let mut by_dollar = message(2, 20);
    by_dollar.keywords = vec!["$Important".to_owned()];
    let mut by_priority = message(3, 30);
    by_priority.priority = Some(Priority::High);
    let plain = message(4, 40);
    let mut by_copy = message(5, 50);
    by_copy.remote_id = Some("shared-remote".to_owned());
    let copy = by_copy.clone();
    let mut by_object = message(6, 60);
    by_object.email_id = Some("shared-object".to_owned());
    let object_copy = by_object.clone();
    let mut junk_important = message(7, 70);
    junk_important.keywords = vec!["IMPORTANT".to_owned()];
    let mut snoozed_important = message(9, 90);
    snoozed_important.keywords = vec!["IMPORTANT".to_owned()];

    let keyword_id = storage
        .insert_messages(inbox, vec![by_keyword])
        .unwrap()
        .added[0]
        .id;
    let dollar_id = storage
        .insert_messages(inbox, vec![by_dollar])
        .unwrap()
        .added[0]
        .id;
    let priority_id = storage
        .insert_messages(inbox, vec![by_priority])
        .unwrap()
        .added[0]
        .id;
    let _plain = storage.insert_messages(inbox, vec![plain]).unwrap().added[0].id;
    let copy_id = storage.insert_messages(inbox, vec![by_copy]).unwrap().added[0].id;
    storage
        .insert_messages(important_folder, vec![copy])
        .unwrap();
    let object_id = storage
        .insert_messages(inbox, vec![by_object])
        .unwrap()
        .added[0]
        .id;
    storage
        .insert_messages(important_folder, vec![object_copy])
        .unwrap();
    storage.insert_messages(junk, vec![junk_important]).unwrap();
    let mut trash_important = message(8, 80);
    trash_important.priority = Some(Priority::High);
    storage
        .insert_messages(trash, vec![trash_important])
        .unwrap();
    let snoozed_id = storage
        .insert_messages(inbox, vec![snoozed_important])
        .unwrap()
        .added[0]
        .id;
    storage.set_snoozed(&[snoozed_id], Some(1_000)).unwrap();

    assert_eq!(
        view_ids(&storage, MailView::Important),
        [object_id, copy_id, priority_id, dollar_id, keyword_id]
    );
}

#[test]
fn category_views_agree_with_the_classifier_on_a_fixture_set() {
    let (mut storage, _account, inbox) = with_inbox();
    let fixture = |uid: u32,
                   from: &str,
                   keywords: &[&str],
                   focused: Option<bool>,
                   hint: Option<UnsubscribeHint>,
                   list_id: Option<&str>|
     -> NewMessage {
        let mut message = message(uid, i64::from(uid));
        message.from = Some(person(from));
        message.keywords = keywords.iter().map(|word| (*word).to_owned()).collect();
        message.focused = focused;
        message.unsubscribe_hint = hint;
        message.list_id = list_id.map(str::to_owned);
        message
    };
    let fixtures = vec![
        (
            "ada@example.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Primary,
        ),
        (
            "ada@example.com",
            vec![],
            Some(true),
            None,
            None,
            MailCategory::Primary,
        ),
        (
            "alice@facebookmail.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "bob@email.linkedin.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "notifications@github.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "no-reply+tag@example.org",
            vec![],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "alerts@example.org",
            vec![],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "mailer-daemon@example.org",
            vec![],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "system@example.org",
            vec![],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "news@shop.example",
            vec![],
            None,
            Some(UnsubscribeHint::Web),
            None,
            MailCategory::Promotions,
        ),
        (
            "announce@lists.example",
            vec![],
            None,
            None,
            Some("dev.lists.example"),
            MailCategory::Forums,
        ),
        (
            "news@shop.example",
            vec![],
            Some(true),
            Some(UnsubscribeHint::Web),
            None,
            MailCategory::Primary,
        ),
        (
            "ada@example.org",
            vec![],
            Some(false),
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "bob@linkedin.com",
            vec![],
            Some(false),
            None,
            None,
            MailCategory::Social,
        ),
        (
            "alice@facebookmail.com",
            vec!["CATEGORY_PERSONAL"],
            Some(false),
            Some(UnsubscribeHint::Mail),
            Some("x"),
            MailCategory::Primary,
        ),
        (
            "x@example.org",
            vec!["CATEGORY_SOCIAL"],
            Some(false),
            Some(UnsubscribeHint::Web),
            None,
            MailCategory::Social,
        ),
        (
            "x@example.org",
            vec!["CATEGORY_PROMOTIONS"],
            None,
            None,
            None,
            MailCategory::Promotions,
        ),
        (
            "x@example.org",
            vec!["CATEGORY_UPDATES"],
            None,
            None,
            None,
            MailCategory::Updates,
        ),
        (
            "x@example.org",
            vec!["CATEGORY_FORUMS"],
            None,
            None,
            None,
            MailCategory::Forums,
        ),
        (
            "x@example.org",
            vec!["category_social"],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "news@shop.example",
            vec![],
            None,
            Some(UnsubscribeHint::OneClick),
            Some("l"),
            MailCategory::Promotions,
        ),
        (
            "notifications@facebookmail.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "  support@facebookmail.com  ",
            vec![],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "\"a@b\"@facebookmail.com",
            vec![],
            None,
            None,
            None,
            MailCategory::Social,
        ),
        (
            "foo@bar.example",
            vec![],
            None,
            None,
            Some("list"),
            MailCategory::Forums,
        ),
    ];
    let mut messages = Vec::new();
    let mut intended = Vec::new();
    for (index, (from, keywords, focused, hint, list_id, category)) in fixtures.iter().enumerate() {
        messages.push(fixture(
            u32::try_from(index + 1).unwrap(),
            from,
            keywords,
            *focused,
            *hint,
            *list_id,
        ));
        intended.push(*category);
    }
    let added = storage.insert_messages(inbox, messages).unwrap().added;
    for (summary, category) in added.iter().zip(&intended) {
        assert_eq!(
            engine::category::classify(summary),
            *category,
            "{}",
            summary.subject
        );
    }
    for category in [
        MailCategory::Primary,
        MailCategory::Social,
        MailCategory::Promotions,
        MailCategory::Updates,
        MailCategory::Forums,
    ] {
        let mut expected: Vec<&fluxmail_proto::MessageSummary> = added
            .iter()
            .filter(|summary| engine::category::classify(summary) == category)
            .collect();
        expected.sort_by_key(|summary| std::cmp::Reverse((summary.date, summary.id.get())));
        let expected: Vec<MessageId> = expected.iter().map(|summary| summary.id).collect();
        assert_eq!(
            view_ids(&storage, MailView::Category(category)),
            expected,
            "{category:?}"
        );
    }
}

/// Fails unless each category lists and counts exactly the messages the
/// classifier puts there, of all those in the inboxes.
fn assert_filed(storage: &SqliteStorage, step: &str) {
    let all = storage
        .messages(MessageScope::Role(MailboxRole::Inbox), None, 1_000)
        .unwrap();
    for category in [
        MailCategory::Primary,
        MailCategory::Social,
        MailCategory::Promotions,
        MailCategory::Updates,
        MailCategory::Forums,
    ] {
        let expected: Vec<MessageId> = all
            .iter()
            .filter(|summary| engine::category::classify(summary) == category)
            .map(|summary| summary.id)
            .collect();
        let view = MailView::Category(category);
        assert_eq!(view_ids(storage, view), expected, "{step}: {category:?}");
        let counts = storage
            .scope_counts(MessageScope::View(view), &ScopePick::All)
            .unwrap();
        assert_eq!(
            (usize::try_from(counts.total).unwrap(), counts.highest),
            (expected.len(), expected.iter().copied().max()),
            "{step}: {category:?}"
        );
    }
}

#[test]
fn categories_follow_every_change_of_what_decides_them() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let ids: Vec<MessageId> = [
        "ada@example.com",
        "bob@linkedin.com",
        "noreply@shop.example",
        "eve@example.com",
    ]
    .iter()
    .zip(1..)
    .map(|(from, uid)| {
        insert_one(
            &mut storage,
            inbox,
            NewMessage {
                uid,
                ..sent_by(from, &format!("f{uid}"), i64::from(uid))
            },
        )
    })
    .collect();
    assert_filed(&storage, "stored");
    let updates = MailView::Category(MailCategory::Updates);
    assert_eq!(view_ids(&storage, updates), [ids[2]]);

    storage
        .set_keywords(&[(ids[0], strings(&["CATEGORY_FORUMS"]))], false)
        .unwrap();
    assert_filed(&storage, "keywords set");
    storage
        .merge_flags(&[
            (ids[0], MessageFlags::default(), strings(&["Mine"])),
            (
                ids[1],
                MessageFlags::default(),
                strings(&["category_promotions"]),
            ),
        ])
        .unwrap();
    assert_filed(&storage, "keywords merged");
    storage
        .rename_keywords(account.id, &[("Mine".into(), "CATEGORY_SOCIAL".into())])
        .unwrap();
    assert_filed(&storage, "keyword renamed");
    let social = MailView::Category(MailCategory::Social);
    assert_eq!(view_ids(&storage, social), [ids[0]]);

    storage
        .set_focused(&[(ids[2], Some(true)), (ids[3], Some(false))])
        .unwrap();
    assert_filed(&storage, "focused");
    assert_eq!(view_ids(&storage, updates), [ids[3]]);
    storage
        .set_focused(&[(ids[2], None), (ids[3], None)])
        .unwrap();
    assert_filed(&storage, "focus cleared");

    storage.move_messages(&[ids[1]], archive, false).unwrap();
    assert_filed(&storage, "moved away");
    storage.copy_messages(&[ids[1]], inbox, false).unwrap();
    assert_filed(&storage, "copied back");
    let promotions = MailView::Category(MailCategory::Promotions);
    assert_eq!(view_ids(&storage, promotions).len(), 1);
}

#[test]
fn tag_view_finds_local_tags_keywords_and_label_folders_and_search_filters_by_tag() {
    let (mut storage, ada, ada_inbox) = with_inbox();
    let all = add_mailbox(&mut storage, ada.id, "All Mail", MailboxRole::All);
    let _ = all;
    let projects_folder = upsert(
        &mut storage,
        ada.id,
        &MailboxRecord {
            remote: "Label_1".to_owned(),
            path: vec!["Projects".to_owned()],
            role: MailboxRole::Other,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        },
    )
    .mailbox
    .id;
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let bob_projects = upsert(
        &mut storage,
        bob.id,
        &MailboxRecord {
            remote: "Projects".to_owned(),
            path: vec!["Projects".to_owned()],
            role: MailboxRole::Other,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        },
    )
    .mailbox
    .id;

    let work = storage.insert_tag("Work", KeywordHue::Blue).unwrap();
    let projects = storage.insert_tag("projects", KeywordHue::Teal).unwrap();
    let local_id = storage
        .insert_messages(ada_inbox, vec![message(1, 10)])
        .unwrap()
        .added[0]
        .id;
    let mut keyword_message = message(2, 20);
    keyword_message.keywords = vec!["work".to_owned()];
    let keyword_id = storage
        .insert_messages(ada_inbox, vec![keyword_message])
        .unwrap()
        .added[0]
        .id;
    let folder_id = storage
        .insert_messages(projects_folder, vec![message(3, 30)])
        .unwrap()
        .added[0]
        .id;
    let bob_folder_id = storage
        .insert_messages(bob_projects, vec![message(4, 40)])
        .unwrap()
        .added[0]
        .id;
    let mut local_copy = message(5, 50);
    local_copy.remote_id = Some("tag-copy".to_owned());
    let copy = local_copy.clone();
    let copy_base_id = storage
        .insert_messages(all, vec![local_copy])
        .unwrap()
        .added[0]
        .id;
    let copy_inbox_id = storage
        .insert_messages(ada_inbox, vec![copy])
        .unwrap()
        .added[0]
        .id;

    storage
        .set_message_tags(&[(local_id, vec![work.id]), (copy_base_id, vec![projects.id])])
        .unwrap();
    assert_eq!(storage.summaries(&[local_id]).unwrap()[0].tags, [work.id]);

    assert_eq!(
        view_ids(&storage, MailView::Tag(work.id)),
        [keyword_id, local_id],
        "local tag and a keyword equal to the name regardless of case"
    );
    assert_eq!(
        view_ids(&storage, MailView::Tag(projects.id)),
        [copy_inbox_id, folder_id],
        "a tag on a Gmail copy, and a label folder of an account with All Mail; \
         Bob has no All Mail so his folder is out"
    );
    assert_ne!(folder_id, bob_folder_id);

    let by_tag = |tag: TagId| {
        ids(&storage
            .search(
                SearchScope::All,
                &SearchCriteria {
                    tag: Some(tag),
                    ..SearchCriteria::default()
                },
                None,
                100,
            )
            .unwrap())
    };
    assert_eq!(by_tag(work.id), [keyword_id, local_id]);
    assert_eq!(
        by_tag(projects.id),
        [copy_inbox_id, folder_id],
        "the copies of one message are one hit, as in the view"
    );
    assert!(by_tag(TagId::new(99)).is_empty());

    let removed = storage.delete_tag(work.id).unwrap().unwrap();
    assert_eq!(removed.id, work.id);
    assert!(storage.summaries(&[local_id]).unwrap()[0].tags.is_empty());
    assert!(view_ids(&storage, MailView::Tag(work.id)).is_empty());
    assert_eq!(
        view_ids(&storage, MailView::Tag(projects.id)),
        [copy_inbox_id, folder_id]
    );
}

#[test]
fn gmail_copies_of_one_message_list_once_in_a_view() {
    let (mut storage, account, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, account.id, "All Mail", MailboxRole::All);
    let sent = add_mailbox(&mut storage, account.id, "Sent", MailboxRole::Sent);

    let mut first = remote_message("remote-1", 10);
    first.subject = "First".to_owned();
    let all_first = storage
        .insert_messages(all, vec![first.clone()])
        .unwrap()
        .added[0]
        .id;
    let inbox_first = storage.insert_messages(inbox, vec![first]).unwrap().added[0].id;
    assert!(all_first < inbox_first);

    let mut second = remote_message("remote-2", 20);
    second.subject = "Second".to_owned();
    let inbox_second = storage
        .insert_messages(inbox, vec![second.clone()])
        .unwrap()
        .added[0]
        .id;
    let all_second = storage.insert_messages(all, vec![second]).unwrap().added[0].id;
    assert!(inbox_second < all_second);

    let mut third = remote_message("", 30);
    third.remote_id = None;
    third.email_id = Some("object-3".to_owned());
    third.subject = "Third".to_owned();
    let all_third = storage
        .insert_messages(all, vec![third.clone()])
        .unwrap()
        .added[0]
        .id;
    let inbox_third = storage.insert_messages(inbox, vec![third]).unwrap().added[0].id;
    assert!(all_third < inbox_third);

    // A copy in another folder is the same message, once.
    let mut fourth = remote_message("remote-4", 40);
    fourth.subject = "Fourth".to_owned();
    let inbox_fourth = storage
        .insert_messages(inbox, vec![fourth.clone()])
        .unwrap()
        .added[0]
        .id;
    let _sent_fourth = storage.insert_messages(sent, vec![fourth]).unwrap().added[0].id;

    assert_eq!(
        view_ids(&storage, MailView::Everything),
        [inbox_fourth, inbox_third, inbox_second, inbox_first],
        "one row per message, the copy outside All Mail"
    );

    let tag = storage.insert_tag("work", KeywordHue::Blue).unwrap();
    storage
        .set_message_tags(&[(all_first, vec![tag.id])])
        .unwrap();
    assert_eq!(
        view_ids(&storage, MailView::Tag(tag.id)),
        [inbox_first],
        "the tag on a copy counts for the message"
    );
}

#[test]
fn view_dedupe_keeps_copies_that_match_the_view_predicate() {
    let (mut storage, account, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, account.id, "All Mail", MailboxRole::All);

    let mut message = remote_message("remote-view", 10);
    message.subject = "Starred only in All Mail".to_owned();
    let all_id = storage
        .insert_messages(all, vec![message.clone()])
        .unwrap()
        .added[0]
        .id;
    let inbox_id = storage.insert_messages(inbox, vec![message]).unwrap().added[0].id;
    assert!(all_id < inbox_id);
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    storage.set_flags(&[(all_id, starred)], false).unwrap();
    // The All Mail copy is the only starred one, so it must represent the
    // message in Starred even though the Inbox copy is preferred in lists.
    assert_eq!(view_ids(&storage, MailView::Starred), [all_id]);

    // Likewise, a snoozed copy lists in Snoozed even when its unsnoozed
    // sibling is the preferred list copy.
    storage.set_snoozed(&[inbox_id], Some(900)).unwrap();
    assert_eq!(view_ids(&storage, MailView::Snoozed), [inbox_id]);
    assert_eq!(view_ids(&storage, MailView::Starred), [all_id]);
}

#[test]
fn tag_view_matches_the_full_label_path_not_only_its_last_segment() {
    let (mut storage, account, _) = with_inbox();
    let _all = add_mailbox(&mut storage, account.id, "All Mail", MailboxRole::All);
    let nested = upsert(
        &mut storage,
        account.id,
        &MailboxRecord {
            remote: "Clients/Work".to_owned(),
            path: vec!["Clients".to_owned(), "Work".to_owned()],
            role: MailboxRole::Other,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        },
    )
    .mailbox
    .id;
    let id = storage
        .insert_messages(nested, vec![remote_message("nested", 10)])
        .unwrap()
        .added[0]
        .id;
    let work = storage.insert_tag("Work", KeywordHue::Blue).unwrap();
    let full = storage
        .insert_tag("Clients/Work", KeywordHue::Teal)
        .unwrap();
    assert!(view_ids(&storage, MailView::Tag(work.id)).is_empty());
    assert_eq!(view_ids(&storage, MailView::Tag(full.id)), [id]);
}

/// The in-memory storage has the same cases in the engine's `threading`
/// tests.
#[test]
fn the_subject_rule_threads_do_not_depend_on_the_order_of_arrival() {
    const DAY: i64 = 24 * 60 * 60;
    // The days of the plain messages the reply of day 8 is filed with.
    let threads = |days: &[i64], batched: bool| -> Vec<i64> {
        let (mut storage, _, inbox) = with_inbox();
        let messages: Vec<NewMessage> = days
            .iter()
            .map(|day| {
                let subject = if *day == 8 { "Re: Weekly" } else { "Weekly" };
                subjected(&format!("{day}@x"), subject, day * DAY, &[])
            })
            .collect();
        let batches = if batched {
            vec![messages]
        } else {
            messages.into_iter().map(|message| vec![message]).collect()
        };
        let mut ids = Vec::new();
        for batch in batches {
            let added = storage.insert_messages(inbox, batch).unwrap().added;
            ids.extend(added.iter().map(|summary| summary.id));
        }
        let mut stored = storage.summaries(&ids).unwrap();
        stored.sort_by_key(|summary| summary.date);
        let reply = stored.pop().unwrap();
        assert_ne!(stored[0].thread, stored[1].thread, "{days:?}");
        stored
            .iter()
            .filter(|plain| plain.thread == reply.thread)
            .map(|plain| plain.date / DAY)
            .collect()
    };
    for days in [[0, 7, 8], [8, 7, 0], [7, 8, 0], [8, 0, 7], [0, 8, 7]] {
        assert_eq!(threads(&days, true), [7], "{days:?}");
    }
    for days in [[0, 7, 8], [8, 7, 0], [7, 8, 0]] {
        assert_eq!(threads(&days, false), [7], "{days:?}");
    }
    // The reply was filed before the nearer message came.
    for days in [[8, 0, 7], [0, 8, 7]] {
        assert_eq!(threads(&days, false), [0], "{days:?}");
    }
}

/// `linked` from a sender.
fn sent_by(address: &str, message_id: &str, date: i64) -> NewMessage {
    NewMessage {
        from: Some(person(address)),
        ..linked(message_id, date, &[], &[])
    }
}

fn insert_one(storage: &mut SqliteStorage, mailbox: MailboxId, new: NewMessage) -> MessageId {
    storage.insert_messages(mailbox, vec![new]).unwrap().added[0].id
}

#[test]
fn marks_and_sender_decisions_survive_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.db");
    let (id, thread) = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let account = storage
            .insert_account(&new_account("Ada", "ada@example.com"))
            .unwrap();
        let inbox = add_mailbox(&mut storage, account.id, "INBOX", MailboxRole::Inbox);
        let id = insert_one(&mut storage, inbox, sent_by("eve@example.org", "a", 10));
        let thread = storage.summaries(&[id]).unwrap()[0].thread;
        storage.set_pinned(&[id], true).unwrap();
        storage.set_aside(&[id], true).unwrap();
        storage.set_muted(&[thread], true).unwrap();
        storage.set_screening(&[id], Screening::Held).unwrap();
        storage.set_sender_screening(Some(5)).unwrap();
        storage
            .decide_senders(&strings(&["bob@example.org"]), Some(SenderDecision::Accept))
            .unwrap();
        storage
            .decide_senders(&strings(&["spam@example.org"]), Some(SenderDecision::Block))
            .unwrap();
        (id, thread)
    };

    let storage = SqliteStorage::open(&path).unwrap();
    let row = &storage.summaries(&[id]).unwrap()[0];
    assert!(row.pinned && row.set_aside && row.muted);
    assert_eq!((row.screening, row.thread), (Screening::Held, thread));
    let policies = storage.sender_policies().unwrap();
    assert!(policies.screening);
    assert_eq!(policies.accepted, ["bob@example.org"]);
    assert_eq!(policies.blocked, ["spam@example.org"]);
}

#[test]
fn marks_return_with_a_renumbered_message_and_not_to_another() {
    let (mut storage, account, inbox) = with_inbox();
    let kept = insert_one(&mut storage, inbox, sent_by("eve@example.org", "a", 10));
    let plain = insert_one(&mut storage, inbox, sent_by("eve@example.org", "b", 20));
    let thread = storage.summaries(&[kept]).unwrap()[0].thread;
    storage.set_pinned(&[kept], true).unwrap();
    storage.set_muted(&[thread], true).unwrap();
    storage.set_screening(&[kept], Screening::Held).unwrap();

    let mut removed = storage.reset_mailbox(inbox, 2).unwrap();
    removed.sort_unstable();
    assert_eq!(removed, [kept, plain]);
    // Another sender's message that claims the Message-ID, one of another
    // date, the message itself, and the one that had no mark.
    let forged = NewMessage {
        uid: 900,
        ..sent_by("mallory@example.org", "a", 10)
    };
    let other_date = sent_by("eve@example.org", "a", 11);
    let added = storage
        .insert_messages(inbox, vec![forged, other_date])
        .unwrap()
        .added;
    assert!(added.iter().all(|row| !row.pinned), "{added:?}");
    assert!(added.iter().all(|row| row.screening == Screening::Clear));
    storage.delete_messages(&ids(&added)).unwrap();

    let again = storage
        .insert_messages(
            inbox,
            vec![
                sent_by("Eve@Example.org", "a", 10),
                sent_by("eve@example.org", "b", 20),
            ],
        )
        .unwrap()
        .added;
    assert!(again[0].pinned && again[0].muted && !again[0].set_aside);
    assert_eq!(again[0].screening, Screening::Held);
    assert!(!again[1].pinned && !again[1].muted);
    assert_eq!(again[1].screening, Screening::Clear);

    // Taken back, the mark does not return with the next renumbering.
    storage.set_pinned(&[again[0].id], false).unwrap();
    storage.reset_mailbox(inbox, 3).unwrap();
    let third = insert_one(&mut storage, inbox, sent_by("eve@example.org", "a", 10));
    let third = &storage.summaries(&[third]).unwrap()[0];
    assert!(!third.pinned && third.muted);

    // Another account's copy is another message.
    let other = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let other_inbox = add_mailbox(&mut storage, other.id, "INBOX", MailboxRole::Inbox);
    storage.reset_mailbox(inbox, 4).unwrap();
    let foreign = insert_one(
        &mut storage,
        other_inbox,
        sent_by("eve@example.org", "a", 10),
    );
    assert!(!storage.summaries(&[foreign]).unwrap()[0].muted);
    assert!(storage.delete_account(account.id).unwrap());
}

#[test]
fn an_answered_receipt_holds_for_the_message_and_not_for_its_stored_copy() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    let id = insert_one(&mut storage, inbox, sent_by("eve@example.org", "a", 10));
    assert!(!storage.receipt_answered(id).unwrap());
    storage.set_receipt_answered(id, true).unwrap();
    storage.set_receipt_answered(id, true).unwrap();
    assert!(storage.receipt_answered(id).unwrap());

    // A copy in another folder is the same request.
    let copy = insert_one(
        &mut storage,
        archive,
        NewMessage {
            uid: 77,
            ..sent_by("eve@example.org", "a", 10)
        },
    );
    assert!(storage.receipt_answered(copy).unwrap());

    storage.delete_messages(&[copy]).unwrap();
    storage.reset_mailbox(inbox, 2).unwrap();
    let again = insert_one(&mut storage, inbox, sent_by("Eve@Example.org", "a", 10));
    assert!(storage.receipt_answered(again).unwrap());
    for other in [
        NewMessage {
            uid: 900,
            ..sent_by("mallory@example.org", "a", 10)
        },
        NewMessage {
            uid: 901,
            ..sent_by("eve@example.org", "a", 11)
        },
    ] {
        let other = insert_one(&mut storage, inbox, other);
        assert!(!storage.receipt_answered(other).unwrap());
    }

    storage.set_receipt_answered(again, false).unwrap();
    assert!(!storage.receipt_answered(again).unwrap());
    // A message that is gone has no answer and takes none.
    storage.set_receipt_answered(id, true).unwrap();
    assert!(!storage.receipt_answered(id).unwrap());
}

#[test]
fn a_message_another_client_moved_keeps_its_marks_whichever_folder_syncs_first() {
    let (mut storage, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut storage, account.id, "Archive", MailboxRole::Archive);
    for (name, target_first) in [("a", true), ("b", false)] {
        let id = insert_one(&mut storage, inbox, sent_by("eve@example.org", name, 10));
        storage.set_pinned(&[id], true).unwrap();
        let moved = NewMessage {
            uid: 77 + u32::from(target_first),
            ..sent_by("eve@example.org", name, 10)
        };
        let moved = if target_first {
            let moved = insert_one(&mut storage, archive, moved);
            storage.delete_messages(&[id]).unwrap();
            moved
        } else {
            storage.delete_messages(&[id]).unwrap();
            insert_one(&mut storage, archive, moved)
        };
        assert!(storage.summaries(&[moved]).unwrap()[0].pinned, "{name}");
    }
}

#[test]
fn screening_takes_effect_only_in_an_inbox_and_returns_with_a_refused_move() {
    let (mut storage, account, inbox) = with_inbox();
    let junk = add_mailbox(&mut storage, account.id, "Junk", MailboxRole::Junk);
    let id = insert_one(&mut storage, inbox, sent_by("eve@example.org", "a", 10));
    storage.set_screening(&[id], Screening::Blocked).unwrap();
    let row = |storage: &SqliteStorage| storage.summaries(&[id]).unwrap()[0].screening;

    storage.move_messages(&[id], junk, true).unwrap();
    assert_eq!(row(&storage), Screening::Clear);
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(junk), None, 10)
            .unwrap()),
        [id]
    );
    assert!(storage.withheld_counts().unwrap().is_empty());

    storage
        .relocate_messages(&[Relocation {
            id,
            mailbox: inbox,
            uid: Some(10),
            remote_id: None,
        }])
        .unwrap();
    assert_eq!(row(&storage), Screening::Blocked);
    assert_eq!(storage.withheld_counts().unwrap(), [(inbox, 1, 1)]);
}

#[test]
fn lists_leave_out_what_is_set_aside_or_screened_in_messages_and_threads_alike() {
    let (mut storage, _, inbox) = with_inbox();
    let [plain, aside, held, blocked] = ["a", "b", "c", "d"].map(|name| {
        let date = 10 + i64::from(name.as_bytes()[0]);
        insert_one(&mut storage, inbox, sent_by("eve@example.org", name, date))
    });
    storage.set_pinned(&[plain, aside, held], true).unwrap();
    storage.set_aside(&[aside], true).unwrap();
    storage.set_screening(&[held], Screening::Held).unwrap();
    storage
        .set_screening(&[blocked], Screening::Blocked)
        .unwrap();

    let primary = MessageScope::View(MailView::Category(MailCategory::Primary));
    for (scope, listed) in [
        (MessageScope::Mailbox(inbox), vec![plain]),
        (MessageScope::Role(MailboxRole::Inbox), vec![plain]),
        (primary, vec![plain]),
        (MessageScope::View(MailView::Pinned), vec![plain]),
        (MessageScope::View(MailView::SetAside), vec![aside]),
        (MessageScope::View(MailView::Screened), vec![held]),
        (
            MessageScope::View(MailView::Everything),
            vec![blocked, held, aside, plain],
        ),
    ] {
        assert_eq!(
            ids(&storage.messages(scope, None, 10).unwrap()),
            listed,
            "{scope:?}"
        );
        let latest: Vec<MessageId> = storage
            .threads(scope, None, 10)
            .unwrap()
            .iter()
            .map(|thread| thread.latest.id)
            .collect();
        assert_eq!(latest, listed, "{scope:?}");
        let mut unread = storage.unread_messages(scope).unwrap();
        unread.reverse();
        assert_eq!(unread, listed, "{scope:?}");
    }
    assert_eq!(storage.withheld_counts().unwrap(), [(inbox, 3, 3)]);
    assert_eq!(storage.held_messages().unwrap(), [held]);
    storage.set_aside(&[aside], false).unwrap();
    assert_eq!(
        ids(&storage.messages(primary, None, 10).unwrap()),
        [aside, plain]
    );
}

#[test]
fn a_held_message_hides_its_all_mail_copy_from_the_gmail_categories() {
    let (mut storage, account, inbox) = with_inbox();
    let all = add_mailbox(&mut storage, account.id, "All", MailboxRole::All);
    let new = || NewMessage {
        keywords: strings(&["CATEGORY_PERSONAL"]),
        from: Some(person("eve@example.org")),
        ..remote_message("r1", 10)
    };
    let copy = insert_one(&mut storage, all, new());
    let held = insert_one(&mut storage, inbox, new());
    let personal = MessageScope::Gmail {
        all,
        view: GmailView::Personal,
    };
    assert_eq!(ids(&storage.messages(personal, None, 5).unwrap()), [copy]);

    storage
        .set_screening(&[copy, held], Screening::Held)
        .unwrap();
    assert!(storage.messages(personal, None, 5).unwrap().is_empty());
    assert!(storage.threads(personal, None, 5).unwrap().is_empty());
    assert_eq!(view_ids(&storage, MailView::Everything).len(), 1);
    assert_eq!(
        ids(&storage
            .messages(MessageScope::Mailbox(all), None, 5)
            .unwrap()),
        [copy]
    );

    // Archived elsewhere, it is out of the inbox and no longer screened.
    storage.delete_messages(&[held]).unwrap();
    assert_eq!(ids(&storage.messages(personal, None, 5).unwrap()), [copy]);
}

#[test]
fn a_conversation_that_merges_with_a_muted_one_is_muted_whole() {
    for muted in ["a", "b"] {
        let (mut storage, _, inbox) = with_inbox();
        let a = insert_one(&mut storage, inbox, linked("a", 10, &[], &[]));
        let b = insert_one(&mut storage, inbox, linked("b", 20, &[], &[]));
        let which = if muted == "a" { a } else { b };
        let thread = storage.summaries(&[which]).unwrap()[0].thread;
        storage.set_muted(&[thread], true).unwrap();

        let merged = storage
            .insert_messages(inbox, vec![linked("c", 30, &["b"], &["a", "b"])])
            .unwrap();
        assert!(merged.added[0].muted, "{muted}");
        // Every message whose row changed is reported for its event.
        let told = ids(&merged.rethreaded);
        let other = if muted == "a" { b } else { a };
        assert!(told.contains(&other), "{muted}: {told:?}");
        assert!(merged.rethreaded.iter().all(|row| row.muted));
        assert!(
            storage
                .summaries(&[a, b])
                .unwrap()
                .iter()
                .all(|row| row.muted)
        );
    }
}

#[test]
fn a_sender_is_known_by_earlier_mail_inbox_mail_or_mail_sent_to_it() {
    let (mut storage, account, inbox) = with_inbox();
    let sent = add_mailbox(&mut storage, account.id, "Sent", MailboxRole::Sent);
    let junk = add_mailbox(&mut storage, account.id, "Junk", MailboxRole::Junk);
    let lists = add_mailbox(&mut storage, account.id, "Lists", MailboxRole::Other);
    insert_one(&mut storage, lists, sent_by("Early@Example.org", "a", 10));
    insert_one(&mut storage, junk, sent_by("spam@example.org", "b", 10));
    insert_one(
        &mut storage,
        sent,
        NewMessage {
            to: vec![person("To@Example.org")],
            cc: vec![person("cc@example.org")],
            ..sent_by("ada@example.com", "c", 10)
        },
    );
    storage.set_sender_screening(Some(100)).unwrap();
    insert_one(&mut storage, lists, sent_by("late@example.org", "d", 200));
    insert_one(&mut storage, inbox, sent_by("listed@example.org", "e", 201));
    let held = insert_one(&mut storage, inbox, sent_by("held@example.org", "f", 202));
    storage.set_screening(&[held], Screening::Held).unwrap();
    // It claims to be old, and is the message that arrives.
    let new = insert_one(&mut storage, inbox, sent_by("new@example.org", "g", 5));

    let asked = strings(&[
        "early@example.org",
        "spam@example.org",
        "to@example.org",
        "cc@example.org",
        "late@example.org",
        "listed@example.org",
        "held@example.org",
        "new@example.org",
    ]);
    let mut known = storage.known_senders(&asked, &[new]).unwrap();
    known.sort_unstable();
    assert_eq!(
        known,
        [
            "cc@example.org",
            "early@example.org",
            "listed@example.org",
            "to@example.org"
        ]
    );
}

#[test]
fn sender_groups_page_without_repeats_or_gaps() {
    let (mut storage, _, inbox) = with_inbox();
    // Seven senders of three domains, three messages each, all of one date
    // per round, so that only the id tells the groups apart.
    let mut new = Vec::new();
    for round in 0..3_u32 {
        for sender in 0..7_u32 {
            let uid = 1 + round * 7 + sender;
            new.push(NewMessage {
                uid,
                flags: if round == 0 {
                    read()
                } else {
                    MessageFlags::default()
                },
                ..sent_by(
                    &format!("P{sender}@D{}.example", sender % 3),
                    &format!("m{uid}"),
                    100 + i64::from(round / 2),
                )
            });
        }
    }
    storage.insert_messages(inbox, new).unwrap();
    insert_one(
        &mut storage,
        inbox,
        NewMessage {
            uid: 500,
            ..linked("none", 1, &[], &[])
        },
    );

    let scope = MessageScope::Mailbox(inbox);
    for (by, expected) in [(SenderGrouping::Sender, 8), (SenderGrouping::Domain, 4)] {
        let whole = storage.sender_groups(scope, by, None, 100).unwrap();
        assert_eq!(whole.len(), expected);
        assert_eq!(whole.iter().map(|group| group.total).sum::<u32>(), 22);
        assert_eq!(whole.iter().map(|group| group.unread).sum::<u32>(), 15);
        assert!(
            whole.is_sorted_by_key(|group| {
                std::cmp::Reverse((group.latest.date, group.latest.id))
            })
        );
        let mut paged = Vec::new();
        let mut before: Option<SenderGroupCursor> = None;
        loop {
            let page = storage.sender_groups(scope, by, before, 3).unwrap();
            let Some(last) = page.last() else { break };
            before = Some(last.cursor());
            paged.extend(page);
        }
        assert_eq!(paged, whole);
    }
    let domains = storage
        .sender_groups(scope, SenderGrouping::Domain, None, 1)
        .unwrap();
    assert_eq!(
        (domains[0].key.as_str(), domains[0].total),
        ("d0.example", 9)
    );
    assert!(
        storage
            .sender_groups(scope, SenderGrouping::Sender, None, 0)
            .unwrap()
            .is_empty()
    );
}

/// Every page of `pick` in `scope`, `limit` rows each.
fn picked(
    storage: &SqliteStorage,
    scope: MessageScope,
    pick: &ScopePick,
    limit: u32,
) -> Vec<MessageId> {
    let mut found = Vec::new();
    let mut after = None;
    loop {
        let page = storage.scope_page(scope, pick, after, limit).unwrap();
        let Some(last) = page.last() else {
            return found;
        };
        after = Some(CorrespondenceCursor {
            date: last.date,
            id: last.id,
        });
        found.extend(page.iter().map(|row| row.id));
    }
}

#[test]
fn a_group_lists_exactly_the_messages_it_counts() {
    let (mut storage, _, inbox) = with_inbox();
    let addresses = [
        "Ann@One.example",
        "bob@one.example",
        "ann@sub.one.example",
        "\"a@one.example\"@two.example",
        "one.example",
        "x@",
        "ann@one.example",
    ];
    for (index, address) in addresses.iter().enumerate() {
        // Two dates only, so that the id orders most of them.
        let date = i64::try_from(index % 2).unwrap();
        insert_one(
            &mut storage,
            inbox,
            NewMessage {
                uid: u32::try_from(index).unwrap() + 1,
                ..sent_by(address, &format!("g{index}"), date)
            },
        );
    }
    insert_one(
        &mut storage,
        inbox,
        NewMessage {
            uid: 100,
            flags: read(),
            ..linked("none", 1, &[], &[])
        },
    );

    let scope = MessageScope::Mailbox(inbox);
    let all = picked(&storage, scope, &ScopePick::All, 3);
    assert_eq!(all.len(), addresses.len() + 1);
    assert_eq!(all, picked(&storage, scope, &ScopePick::All, 100));
    for by in [SenderGrouping::Sender, SenderGrouping::Domain] {
        let mut listed = Vec::new();
        for group in storage.sender_groups(scope, by, None, 100).unwrap() {
            let pick = ScopePick::Group {
                by,
                key: group.key.clone(),
            };
            let ids = picked(&storage, scope, &pick, 1);
            assert_eq!(ids.first(), Some(&group.latest.id), "{:?}", group.key);
            assert_eq!(ids, picked(&storage, scope, &pick, 100));
            let counts = storage.scope_counts(scope, &pick).unwrap();
            assert_eq!(
                (counts.total, counts.unread),
                (group.total, group.unread),
                "{:?}",
                group.key
            );
            assert_eq!(ids.len(), usize::try_from(group.total).unwrap());
            listed.extend(ids);
        }
        listed.sort_unstable();
        let mut expected = all.clone();
        expected.sort_unstable();
        assert_eq!(listed, expected, "{by:?}");
    }
}

#[test]
fn a_page_continues_after_a_message_that_is_gone() {
    let (mut storage, _, inbox) = with_inbox();
    let ids: Vec<MessageId> = (1..=4)
        .map(|uid| {
            insert_one(
                &mut storage,
                inbox,
                NewMessage {
                    uid,
                    ..sent_by("eve@one.example", &format!("c{uid}"), 7)
                },
            )
        })
        .collect();
    let scope = MessageScope::Mailbox(inbox);
    let page = storage.scope_page(scope, &ScopePick::All, None, 2).unwrap();
    assert_eq!(page[1].id, ids[2]);
    let after = CorrespondenceCursor {
        date: page[1].date,
        id: page[1].id,
    };
    storage.delete_messages(&[ids[2]]).unwrap();
    let rest: Vec<MessageId> = storage
        .scope_page(scope, &ScopePick::All, Some(after), 10)
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(rest, [ids[1], ids[0]]);
}

#[test]
fn pins_and_a_senders_inbox_copies_are_found_past_label_copies() {
    let (mut storage, account, inbox) = with_inbox();
    let label = add_mailbox(&mut storage, account.id, "Work", MailboxRole::Other);
    let all = add_mailbox(&mut storage, account.id, "All Mail", MailboxRole::All);
    let from_eve = |remote: &str, date| NewMessage {
        from: Some(person("Eve@one.example")),
        ..remote_message(remote, date)
    };
    // The label's copy has the lowest id, so views show that one.
    let in_label = insert_one(&mut storage, label, from_eve("r1", 10));
    let in_inbox = insert_one(&mut storage, inbox, from_eve("r1", 10));
    let in_all = insert_one(&mut storage, all, from_eve("r1", 10));
    let aside = insert_one(&mut storage, inbox, from_eve("r2", 9));
    insert_one(&mut storage, inbox, sent_by("bob@one.example", "b", 8));
    storage
        .set_pinned(&[in_label, in_inbox, in_all], true)
        .unwrap();
    storage.set_aside(&[aside], true).unwrap();

    let pinned = |scope| picked(&storage, scope, &ScopePick::Pinned, 10);
    assert_eq!(pinned(MessageScope::Mailbox(inbox)), [in_inbox]);
    assert_eq!(pinned(MessageScope::Role(MailboxRole::Inbox)), [in_inbox]);
    assert_eq!(pinned(MessageScope::Mailbox(all)), [in_all]);
    assert_eq!(
        pinned(MessageScope::Gmail {
            all,
            view: GmailView::Starred
        }),
        []
    );
    assert_eq!(pinned(MessageScope::View(MailView::Everything)), [in_label]);

    let senders = ["eve@one.example".to_owned()];
    let copies: Vec<MessageId> = storage
        .sender_copies(&senders, MailboxRole::Inbox, None, 10)
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(copies, [in_inbox, aside], "one copy each, set aside too");
}

#[test]
fn a_domain_is_what_follows_the_last_at_sign() {
    let (mut storage, _, inbox) = with_inbox();
    for (uid, address) in ["\"a@b\"@c.example", "local", "x@"].iter().enumerate() {
        let date = i64::try_from(uid).unwrap() + 1;
        insert_one(&mut storage, inbox, sent_by(address, address, date));
    }
    let keys: Vec<String> = storage
        .sender_groups(
            MessageScope::Mailbox(inbox),
            SenderGrouping::Domain,
            None,
            10,
        )
        .unwrap()
        .into_iter()
        .map(|group| group.key)
        .collect();
    assert_eq!(keys, ["x@", "local", "c.example"]);
}

#[test]
fn calendar_holds_persist_compare_and_release_without_calendar_rows() {
    use fluxmail_proto::{CalendarHold, CalendarSlot};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("holds.sqlite");
    let mut db = SqliteStorage::open(&path).unwrap();
    let (account, identity) = db
        .insert_account_with_identity(&new_account("Ada", "ada@example.org"))
        .unwrap();
    let hold = CalendarHold {
        id: 0,
        account: account.id,
        identity: identity.id,
        sender: identity.address,
        mailbox: account.mailbox_fingerprint(),
        label: "On-site review".into(),
        expires: 1500,
        slots: vec![
            CalendarSlot {
                start: 1300,
                end: 1700,
                before: 300,
                after: 0,
            },
            CalendarSlot {
                start: 1800,
                end: 2000,
                before: 0,
                after: 0,
            },
        ],
    };
    assert!(db.change_calendar_hold(300, None, Some(&hold)).unwrap());
    drop(db);
    let mut db = SqliteStorage::open(&path).unwrap();
    let old = db.calendar_holds(1000).unwrap().into_iter().next().unwrap();
    assert_eq!(old.slots, hold.slots);
    assert!(old.id > 0);
    let mut kept = old.clone();
    kept.slots.truncate(1);
    assert!(
        db.change_calendar_hold(1000, Some(&old), Some(&kept))
            .unwrap()
    );
    assert!(!db.change_calendar_hold(1000, Some(&old), None).unwrap());
    assert_eq!(db.calendar_holds(1499).unwrap(), vec![kept]);
    assert!(db.calendar_holds(1500).unwrap().is_empty());
    assert!(db.calendar_events(0, 3000).unwrap().is_empty());
    db.delete_account(account.id).unwrap();
    assert!(db.calendar_holds(500).unwrap().is_empty());
}

#[test]
fn calendars_and_events_persist_range_filtered_events_and_overrides() {
    use fluxmail_proto::{
        CalendarEvent, CalendarEventId, CalendarKind, EventOverride, EventReminder, EventStatus,
        EventTime, EventZone,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let calendar = storage
        .insert_calendar(
            "Personal",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            true,
        )
        .unwrap();
    assert_eq!(storage.calendars().unwrap(), vec![calendar.clone()]);
    assert!(storage.delete_calendar(calendar.id).unwrap());
    assert!(storage.calendars().unwrap().is_empty());

    let calendar = storage
        .insert_calendar(
            "Personal",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            true,
        )
        .unwrap();
    let at = |seconds: i64| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let event = CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: calendar.id,
        uid: "uid-1@example.org".to_owned(),
        summary: "Standup".to_owned(),
        description: Some("Daily".to_owned()),
        location: Some("Room 1".to_owned()),
        start: at(1_000),
        end: at(2_600),
        recurrence: Some("FREQ=DAILY;COUNT=3".to_owned()),
        exdates: vec![at(1_000)],
        overrides: vec![EventOverride {
            transparent: None,
            recurrence_id: at(86_400 + 1_000),
            start: Some(at(86_400 + 2_000)),
            end: None,
            summary: Some("Moved".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: vec![Participant {
                address: "ada@example.org".to_owned(),
                name: None,
                role: ParticipantRole::Required,
                status: ParticipationStatus::Declined,
                rsvp: false,
            }],
            replace_attendees: false,
            inherit_answers: true,
            invited_addresses: vec!["ada@example.org".to_owned()],
            message: Some(MessageId::new(6)),
        }],
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: vec![Participant {
            address: "ada@example.org".to_owned(),
            name: Some("Ada".to_owned()),
            role: ParticipantRole::Chair,
            status: ParticipationStatus::Accepted,
            rsvp: false,
        }],
        reminders: vec![EventReminder { minutes_before: 10 }],
        message: Some(MessageId::new(5)),
        created: 10,
        updated: 11,
    };
    let inserted = storage.insert_calendar_event(&event).unwrap();
    assert_ne!(inserted.id, CalendarEventId::new(0));
    assert_eq!(
        storage.calendar_event(inserted.id).unwrap().as_ref(),
        Some(&inserted)
    );
    assert_eq!(
        storage
            .calendar_event_by_uid(calendar.id, "uid-1@example.org")
            .unwrap()
            .unwrap()
            .id,
        inserted.id
    );
    // A recurring event is always returned; a later non-recurring one only
    // when it overlaps.
    let far = CalendarEvent {
        id: CalendarEventId::new(0),
        uid: "uid-2@example.org".to_owned(),
        start: at(500_000),
        end: at(500_600),
        recurrence: None,
        exdates: Vec::new(),
        overrides: Vec::new(),
        ..event.clone()
    };
    let far = storage.insert_calendar_event(&far).unwrap();
    // Comparing a whole schedule precedes either an insert or update. The
    // last row has changed since review and none of the three may be applied.
    let mut changed = inserted.clone();
    changed.summary = "Reissued".to_owned();
    let mut stale = far.clone();
    stale.updated += 1;
    let changes = [
        fluxmail_proto::ScheduleChange {
            previous: None,
            incoming: Box::new(CalendarEvent {
                uid: "extra".into(),
                ..event.clone()
            }),
        },
        fluxmail_proto::ScheduleChange {
            previous: Some(Box::new(inserted.clone())),
            incoming: Box::new(changed),
        },
        fluxmail_proto::ScheduleChange {
            previous: Some(Box::new(stale)),
            incoming: Box::new(far.clone()),
        },
    ];
    assert!(!storage.apply_calendar_schedule(&changes).unwrap());
    assert!(
        storage
            .calendar_event_by_uid(calendar.id, "extra")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        storage.calendar_event(inserted.id).unwrap().as_ref(),
        Some(&inserted)
    );
    let near: Vec<CalendarEventId> = storage
        .calendar_events(0, 10_000)
        .unwrap()
        .iter()
        .map(|event| event.id)
        .collect();
    assert_eq!(near, [inserted.id]);
    let all: Vec<CalendarEventId> = storage
        .calendar_events(499_000, 501_000)
        .unwrap()
        .iter()
        .map(|event| event.id)
        .collect();
    assert_eq!(all, [inserted.id, far.id]);

    let mut changed = inserted.clone();
    changed.summary = "Changed".to_owned();
    assert!(storage.update_calendar_event(&changed).unwrap());
    assert_eq!(
        storage
            .calendar_event(inserted.id)
            .unwrap()
            .unwrap()
            .summary,
        "Changed"
    );
    assert!(
        !storage
            .calendar_reminder_fired(inserted.id, 1_000, 10)
            .unwrap()
    );
    storage
        .record_calendar_reminder(inserted.id, 1_000, 10, 900)
        .unwrap();
    assert!(
        storage
            .calendar_reminder_fired(inserted.id, 1_000, 10)
            .unwrap()
    );
    // SQLite can assign the deleted row id to a new meeting at the same
    // time. Undo must attach the old history only to the restored meeting.
    let start = far.start.seconds;
    let alarm = fluxmail_engine::CalendarReminderFire {
        occurrence: start,
        minutes_before: 10,
        fired_at: start - 600,
        instance_start: Some(start),
        notice_token: Some("notice".to_owned()),
        snoozed_until: Some(start - 300),
    };
    assert!(
        storage
            .save_calendar_reminder(far.id, alarm.clone(), None)
            .unwrap()
    );
    drop(storage);
    let mut storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(
        storage.snoozed_calendar_reminders().unwrap(),
        [(far.id, alarm.clone())]
    );
    let fires = storage
        .delete_calendar_event_with_reminders(far.id)
        .unwrap()
        .unwrap();
    assert_eq!(fires.as_slice(), std::slice::from_ref(&alarm));
    assert!(
        storage
            .calendar_reminder_by_token("notice")
            .unwrap()
            .is_none()
    );
    let other = storage
        .insert_calendar_event(&CalendarEvent {
            uid: "other@example.org".to_owned(),
            ..far.clone()
        })
        .unwrap();
    assert_eq!(other.id, far.id);
    let restored = storage
        .insert_calendar_event_with_reminders(&far, &fires)
        .unwrap();
    assert_ne!(restored.id, other.id);
    assert_eq!(
        storage.calendar_reminder_by_token("notice").unwrap(),
        Some((restored.id, alarm.clone()))
    );
    let delivered = fluxmail_engine::CalendarReminderFire {
        notice_token: Some("again".to_owned()),
        snoozed_until: None,
        ..alarm.clone()
    };
    assert!(
        storage
            .save_calendar_reminder(restored.id, delivered, Some("notice"))
            .unwrap()
    );
    assert!(
        !storage
            .save_calendar_reminder(restored.id, alarm, Some("notice"))
            .unwrap()
    );
    assert!(storage.snoozed_calendar_reminders().unwrap().is_empty());
    assert!(
        storage
            .calendar_reminder_by_token("notice")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        storage
            .calendar_reminder_by_token("again")
            .unwrap()
            .unwrap()
            .0,
        restored.id
    );
    assert!(
        !storage
            .calendar_reminder_fired(other.id, start, 10)
            .unwrap()
    );
    assert!(
        storage
            .calendar_reminder_fired(restored.id, start, 10)
            .unwrap()
    );

    // Removing an account also removes its invitation calendar. A new
    // local event taking over the invitation's id must not inherit its alarm.
    let account = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap();
    let invites = storage
        .insert_calendar(
            "Invites",
            KeywordHue::Teal,
            CalendarKind::Invitations,
            Some(account.id),
            true,
        )
        .unwrap();
    let invitation = storage
        .insert_calendar_event(&CalendarEvent {
            calendar: invites.id,
            ..far.clone()
        })
        .unwrap();
    storage
        .record_calendar_reminder(invitation.id, start, 10, start - 600)
        .unwrap();
    assert!(storage.delete_account(account.id).unwrap());
    let replacement = storage
        .insert_calendar_event(&CalendarEvent {
            uid: "replacement@example.org".to_owned(),
            ..far.clone()
        })
        .unwrap();
    assert_eq!(replacement.id, invitation.id);
    assert!(
        !storage
            .calendar_reminder_fired(replacement.id, start, 10)
            .unwrap()
    );
    assert!(
        storage
            .calendar_reminder_fired(restored.id, start, 10)
            .unwrap()
    );

    assert!(storage.delete_calendar_event(inserted.id).unwrap());
    assert!(storage.calendar_event(inserted.id).unwrap().is_none());
    assert!(
        !storage
            .calendar_reminder_fired(inserted.id, 1_000, 10)
            .unwrap()
    );
    assert!(!storage.delete_calendar_event(inserted.id).unwrap());

    // Removing the calendar removes its events.
    assert!(storage.delete_calendar(calendar.id).unwrap());
    assert!(storage.calendar_event(far.id).unwrap().is_none());
    assert!(storage.calendar_event(restored.id).unwrap().is_none());
    assert!(
        !storage
            .calendar_reminder_fired(restored.id, start, 10)
            .unwrap()
    );
}

#[test]
fn offline_folder_size_limit_skips_full_pages_of_large_and_unknown_messages() {
    use fluxmail_proto::{ORIGINALS_PER_FOLDER, OriginalScope};
    let (mut storage, _, inbox) = with_inbox();
    let rows = (1..=ORIGINALS_PER_FOLDER + 51)
        .map(|n| NewMessage {
            size: match n {
                1..=51 => 100,
                _ if n % 2 == 0 => 0,
                _ => 101,
            },
            ..message(n, i64::from(n))
        })
        .collect();
    let added = storage.insert_messages(inbox, rows).unwrap().added;
    let page = |max_bytes| OriginalScope::FolderUpTo {
        mailbox: inbox,
        max_bytes,
    };
    assert!(storage.mail_originals(&page(0)).unwrap().is_empty());
    assert!(storage.mail_originals(&page(99)).unwrap().is_empty());
    let first = storage
        .mail_originals(&OriginalScope::Folder(inbox))
        .unwrap();
    assert!(first.iter().all(|item| item.size == 0 || item.size > 100));
    let small = storage.mail_originals(&page(100)).unwrap();
    assert_eq!(small.len(), usize::try_from(ORIGINALS_PER_FOLDER).unwrap());
    assert!(small.iter().all(|item| item.size == 100 && !item.local));
    let last = added.first().unwrap().id;
    assert!(small.iter().all(|item| item.message != last));
    for item in small {
        storage
            .set_message_body(item.message, b"Subject: a\r\n\r\nb".to_vec(), String::new())
            .unwrap();
    }
    let tail = storage.mail_originals(&page(100)).unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail.first().unwrap().message, last);
    assert_eq!(
        storage
            .mail_originals(&OriginalScope::Folder(inbox))
            .unwrap(),
        first
    );
}

#[test]
fn offline_originals_separate_downloaded_mail_from_previews_and_page_only_missing_messages() {
    use fluxmail_proto::{ORIGINALS_PER_FOLDER, OriginalScope};
    let (mut storage, _, inbox) = with_inbox();
    let mut rows: Vec<_> = (1..=ORIGINALS_PER_FOLDER + 2)
        .map(|n| NewMessage {
            preview: Some("server snippet".to_owned()),
            ..message(n, i64::from(n))
        })
        .collect();
    rows.push(NewMessage {
        raw: Some(b"Subject: ready\r\n\r\nhello".to_vec()),
        ..message(99, 99)
    });
    let added = storage.insert_messages(inbox, rows).unwrap().added;
    let latest = added.last().unwrap().id;
    let earliest = added.first().unwrap().id;
    let ids = vec![earliest, latest, earliest, MessageId::new(-1)];
    let check = storage
        .mail_originals(&OriginalScope::Selection(ids))
        .unwrap();
    assert_eq!(check.len(), 2);
    let held = check.first().unwrap();
    assert_eq!(held.message, latest);
    assert!(held.local);
    assert_eq!(held.size, 1099);
    assert_eq!(
        storage.attachment_generation(latest).unwrap(),
        Some(held.generation)
    );
    assert!(!check.last().unwrap().local);
    let folder = OriginalScope::Folder(inbox);
    let batch = storage.mail_originals(&folder).unwrap();
    assert_eq!(batch.len(), usize::try_from(ORIGINALS_PER_FOLDER).unwrap());
    assert!(
        batch
            .iter()
            .all(|i| !i.local && i.message != latest && i.message != earliest)
    );
    for item in batch {
        storage
            .set_message_body(
                item.message,
                b"Subject: x\r\n\r\ncached".to_vec(),
                String::new(),
            )
            .unwrap();
    }
    let remaining = storage.mail_originals(&folder).unwrap();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining.last().unwrap().message, earliest);
}

#[test]
fn an_account_deletion_takes_its_calendars_along_or_not_at_all() {
    use fluxmail_proto::{CalendarEvent, CalendarEventId, CalendarKind, EventStatus, EventTime};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let mut storage = SqliteStorage::open(&path).unwrap();
    let at = EventTime {
        seconds: 1_000,
        zone: fluxmail_proto::EventZone::Utc,
        all_day: false,
    };
    let invited = |storage: &mut SqliteStorage, account: AccountId| {
        let calendar = storage
            .insert_calendar(
                "Invitations",
                KeywordHue::Blue,
                CalendarKind::Invitations,
                Some(account),
                true,
            )
            .unwrap();
        storage
            .insert_calendar_event(&CalendarEvent {
                schedule: None,
                transparent: false,
                id: CalendarEventId::new(0),
                calendar: calendar.id,
                uid: "meet@example.org".to_owned(),
                summary: "Meet".to_owned(),
                description: None,
                location: None,
                start: at.clone(),
                end: at.clone(),
                recurrence: None,
                exdates: Vec::new(),
                overrides: Vec::new(),
                status: EventStatus::Confirmed,
                organizer: None,
                attendees: Vec::new(),
                reminders: Vec::new(),
                message: None,
                created: 10,
                updated: 10,
            })
            .unwrap()
            .id
    };
    let ada = storage
        .insert_account(&new_account("Ada", "ada@example.com"))
        .unwrap()
        .id;
    let event = invited(&mut storage, ada);
    storage
        .record_calendar_reminder(event, 1_000, 10, 900)
        .unwrap();

    // The last step fails, as a full disk or a crash would have it.
    let other = Connection::open(&path).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER stop BEFORE DELETE ON calendars
             BEGIN SELECT RAISE(ABORT, 'stopped'); END;",
        )
        .unwrap();
    assert!(storage.delete_account(ada).is_err());
    assert!(storage.account(ada).unwrap().is_some());
    assert!(storage.calendar_event(event).unwrap().is_some());
    other.execute_batch("DROP TRIGGER stop").unwrap();

    assert!(storage.delete_account(ada).unwrap());
    let bob = storage
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap()
        .id;
    assert_eq!(bob, ada, "the id is given out again");
    let fresh = invited(&mut storage, bob);
    assert_eq!(fresh, event, "and the event's");
    assert_eq!(storage.calendars().unwrap().len(), 1);
    assert!(!storage.calendar_reminder_fired(fresh, 1_000, 10).unwrap());
}
