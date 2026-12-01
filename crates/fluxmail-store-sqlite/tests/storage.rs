// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

use fluxmail_engine::{Engine, Storage, StorageError};
use fluxmail_proto::{
    Command, EmailAddress, Event, Failure, FailureKind, NewAccount, Query, Response,
};
use fluxmail_store_sqlite::{OpenError, SqliteStorage};
use rusqlite::Connection;

fn new_account(display_name: &str, address: &str) -> NewAccount {
    NewAccount {
        display_name: display_name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
    }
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

    assert_eq!(storage.accounts().unwrap(), vec![ada.clone(), bob]);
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
}

#[test]
fn databases_from_newer_builds_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();

    let error = SqliteStorage::open(&path).unwrap_err();
    assert!(matches!(error, OpenError::TooNew { found: 999, .. }));
    assert_eq!(Failure::from(error).kind, FailureKind::Unavailable);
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
fn engine_over_sqlite_applies_commands_and_publishes_events() {
    let engine = Engine::new(SqliteStorage::open_in_memory().unwrap());
    let events = engine.subscribe();

    engine
        .execute(Command::AddAccount(new_account(" Ada ", "ada@example.com")))
        .unwrap();
    let Response::Accounts(accounts) = engine.query(Query::Accounts).unwrap();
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
