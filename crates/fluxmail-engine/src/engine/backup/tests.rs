use fluxmail_proto::{
    Bytes, Command, ContactEmail, ContactFields, EmailAddress, Event, Failure, FailureKind, Query,
    Response, RestoredAccountOutcome, Search, SearchCriteria, SearchScope,
};

use crate::engine::rig::{Rig, server};
use crate::testing::{Fixture, PASSWORD, manual_sync};
use crate::{Engine, Storage};

fn address(text: &str) -> EmailAddress {
    EmailAddress::parse(text).unwrap()
}

fn export(engine: &Engine, passphrase: Option<&str>) -> Vec<u8> {
    let Response::ExportBackup(export) = engine
        .query(Query::ExportBackup {
            secret_key_passphrase: passphrase.map(str::to_owned),
        })
        .unwrap()
    else {
        panic!("not a backup");
    };
    export.data.0
}

#[test]
fn a_backup_restores_into_another_engine_without_any_password() {
    let rig = Rig::new(server());
    rig.engine
        .execute(Command::AddContact {
            fields: ContactFields {
                name: "Grace".to_owned(),
                emails: vec![ContactEmail {
                    address: "grace@example.org".to_owned(),
                    label: None,
                }],
                ..ContactFields::default()
            },
            account: None,
        })
        .unwrap();
    rig.engine
        .execute(Command::AddSavedSearch {
            name: "Invoices".to_owned(),
            search: Search {
                scope: SearchScope::All,
                criteria: SearchCriteria {
                    text: Some("invoice".to_owned()),
                    ..SearchCriteria::default()
                },
                remote: false,
                limit: 50,
                cursor: None,
            },
        })
        .unwrap();
    rig.engine
        .execute(Command::SetVipSenders {
            addresses: vec![address("Boss@Example.org")],
        })
        .unwrap();
    let archive = rig.mailbox("Archive").id;
    rig.engine
        .execute(Command::SetMailboxNotify {
            mailbox: archive,
            notify: Some(true),
        })
        .unwrap();

    let file = export(&rig.engine, None);
    let text = String::from_utf8(file.clone()).unwrap();
    assert!(text.contains("\"format\": 1"), "{text}");
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(text.contains("grace@example.org"));

    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    engine
        .execute(Command::RestoreBackup {
            data: Bytes(file.clone()),
            secret_key_passphrase: None,
        })
        .unwrap();
    let report = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::BackupRestored(report) => Some(report),
            _ => None,
        })
        .unwrap();
    assert_eq!(report.accounts.len(), 1);
    let account = &report.accounts[0];
    assert_eq!(account.address, address("ada@example.com"));
    assert_eq!(account.outcome, RestoredAccountOutcome::Added);
    assert!(account.needs_credentials, "{account:?}");
    assert_eq!((report.contacts, report.saved_searches), (1, 1));
    assert!(fx.storage.accounts().unwrap()[0].settings.is_some());

    let Response::NewMailSettings(settings) = engine.query(Query::NewMailSettings).unwrap() else {
        panic!("not settings");
    };
    assert_eq!(settings.vip, [address("boss@example.org")]);

    // A second restore adds nothing and keeps the account.
    engine
        .execute(Command::RestoreBackup {
            data: Bytes(file),
            secret_key_passphrase: None,
        })
        .unwrap();
    let again = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::BackupRestored(report) => Some(report),
            _ => None,
        })
        .last()
        .unwrap();
    assert_eq!(again.accounts[0].outcome, RestoredAccountOutcome::Kept);
    assert_eq!((again.contacts, again.saved_searches), (0, 0));
}

#[test]
fn a_backup_of_a_higher_format_version_is_refused_and_changes_nothing() {
    let rig = Rig::new(server());
    let file = export(&rig.engine, None);
    let text = String::from_utf8(file)
        .unwrap()
        .replace("\"format\": 1", "\"format\": 2");

    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let refused = engine
        .execute(Command::RestoreBackup {
            data: Bytes(text.into_bytes()),
            secret_key_passphrase: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::Unsupported);
    assert!(fx.storage.accounts().unwrap().is_empty());

    let garbage = engine
        .execute(Command::RestoreBackup {
            data: Bytes(b"not json".to_vec()),
            secret_key_passphrase: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(garbage).kind, FailureKind::InvalidInput);
}
