use fluxmail_proto::{
    AccountId, Bytes, Command, ContactEmail, ContactFields, EmailAddress, Event, Failure,
    FailureKind, IdentityFields, IdentityId, KeyInfo, KeywordHue, MailboxRole, MatchKind,
    NewAccount, Query, Response, RestoreReport, RestoredAccountOutcome, Rule, RuleAction,
    RuleCondition, Search, SearchCriteria, SearchScope, TextMatch,
};

use crate::engine::rig::{Rig, server};
use crate::testing::{Fixture, PASSWORD, ScriptedPgp, manual_sync};
use crate::{Engine, SecretSlot, Secrets, Storage};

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
fn tags_restore_and_saved_search_tag_ids_are_remapped() {
    let source = Fixture::new();
    let engine = Engine::new(source.services(), manual_sync(50));
    engine
        .execute(Command::AddTag {
            name: "Work".to_owned(),
            color: KeywordHue::Blue,
        })
        .unwrap();
    let source_tag = source.storage.tags().unwrap()[0].id;
    engine
        .execute(Command::AddSavedSearch {
            name: "Work mail".to_owned(),
            search: Search {
                scope: SearchScope::All,
                criteria: SearchCriteria {
                    tag: Some(source_tag),
                    ..SearchCriteria::default()
                },
                remote: false,
                limit: 20,
                cursor: None,
            },
        })
        .unwrap();

    let mut target = Fixture::new();
    target
        .storage
        .insert_tag("Existing", KeywordHue::Red)
        .unwrap();
    let restored = Engine::new(target.services(), manual_sync(50));
    restored
        .execute(Command::RestoreBackup {
            data: Bytes(export(&engine, None)),
            secret_key_passphrase: None,
        })
        .unwrap();
    let tags = target.storage.tags().unwrap();
    let work = tags.iter().find(|tag| tag.name == "Work").unwrap();
    let saved = target.storage.saved_searches().unwrap();
    let work_search = saved.iter().find(|s| s.name == "Work mail").unwrap();
    assert_eq!(
        work_search.search.criteria.tag,
        Some(work.id),
        "the saved search points at the restored tag, not its device id"
    );
    assert_ne!(work.id, source_tag, "the target already had another tag");
}

#[test]
fn scoped_searches_resolve_by_address_and_path_or_are_skipped() {
    let source = Fixture::new();
    let (ada, _) = account(&source, "ada@example.com");
    let folder = source
        .storage
        .seed_mailbox(ada, "Archive", MailboxRole::Archive, 1);
    let engine = Engine::new(source.services(), manual_sync(50));
    for (name, scope) in [
        ("account", SearchScope::Account(ada)),
        ("folder", SearchScope::Mailbox(folder)),
    ] {
        engine
            .execute(Command::AddSavedSearch {
                name: name.into(),
                search: Search {
                    scope,
                    criteria: SearchCriteria::default(),
                    remote: false,
                    limit: 20,
                    cursor: None,
                },
            })
            .unwrap();
    }
    let mut file: serde_json::Value = serde_json::from_slice(&export(&engine, None)).unwrap();
    let searches = file
        .get_mut("saved_searches")
        .unwrap()
        .as_array_mut()
        .unwrap();
    let mut legacy = searches.first().unwrap().clone();
    legacy.as_object_mut().unwrap().remove("binding");
    legacy["name"] = serde_json::json!("unknown device");
    searches.push(legacy);

    let target = Fixture::new();
    let (other, _) = account(&target, "other@example.com");
    let unrelated = target
        .storage
        .seed_mailbox(other, "Archive", MailboxRole::Archive, 1);
    assert_eq!((other, unrelated), (ada, folder));
    let (owner, _) = account(&target, "ADA@example.com");
    let local = target
        .storage
        .seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let restored = Engine::new(target.services(), manual_sync(50));
    let events = restored.subscribe();
    restored
        .execute(Command::RestoreBackup {
            data: Bytes(serde_json::to_vec(&file).unwrap()),
            secret_key_passphrase: None,
        })
        .unwrap();
    let saved = target.storage.saved_searches().unwrap();
    assert_eq!(saved.len(), 2);
    assert!(
        saved
            .iter()
            .any(|s| s.name == "account" && s.search.scope == SearchScope::Account(owner))
    );
    assert!(
        saved
            .iter()
            .any(|s| s.name == "folder" && s.search.scope == SearchScope::Mailbox(local))
    );
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
        event, Event::BackupRestored(report) if report.warnings.iter().any(|w| w.contains("unknown device"))
    )));
}

#[test]
fn an_unresolved_secret_key_owner_never_becomes_a_global_grant() {
    let fx = Fixture::new();
    let (owner, _) = account(&fx, "owner@example.org");
    let mut services = fx.services();
    services.crypto = Box::new(crate::testing::ScriptedPgp::default());
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    let key = |email: &str, owner: Option<&str>| {
        serde_json::json!({
            "fingerprint": email.to_ascii_uppercase(),
            "secret": true,
            "account": owner,
            "data": Bytes(format!("secret-key:{email}").into_bytes()),
        })
    };
    let data = serde_json::json!({
        "format": 1,
        "keys": [
            key("lost@example.org", Some("absent@example.org")),
            key("owned@example.org", Some("OWNER@example.org")),
            key("global@example.org", None),
        ]
    });
    engine
        .execute(Command::RestoreBackup {
            data: Bytes(serde_json::to_vec(&data).unwrap()),
            secret_key_passphrase: Some("test".into()),
        })
        .unwrap();
    let report = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::BackupRestored(report) => Some(report),
            _ => None,
        })
        .unwrap();
    assert_eq!(report.keys, 2);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("LOST@EXAMPLE.ORG"))
    );
    let keys = fx.storage.keys().unwrap();
    assert_eq!(keys.len(), 2);
    assert!(
        keys.iter()
            .any(|key| key.fingerprint == "OWNED@EXAMPLE.ORG" && key.account == Some(owner))
    );
    assert!(
        keys.iter()
            .any(|key| key.fingerprint == "GLOBAL@EXAMPLE.ORG" && key.account.is_none())
    );
}

/// Restores `file` and returns what the engine reported.
fn restore(engine: &Engine, file: &[u8], passphrase: Option<&str>) -> RestoreReport {
    let events = engine.subscribe();
    engine
        .execute(Command::RestoreBackup {
            data: Bytes(file.to_vec()),
            secret_key_passphrase: passphrase.map(str::to_owned),
        })
        .unwrap();
    std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::BackupRestored(report) => Some(report),
            _ => None,
        })
        .unwrap()
}

fn pgp_engine(fx: &Fixture) -> Engine {
    let mut services = fx.services();
    services.crypto = Box::new(ScriptedPgp::default());
    Engine::new(services, manual_sync(50))
}

/// A backup that holds `keys`: the address each is for, whether it was
/// verified, and whether its secret part is there.
fn keys_file(keys: &[(&str, bool, bool)]) -> Vec<u8> {
    let keys: Vec<_> = keys
        .iter()
        .map(|(email, verified, secret)| {
            let data = if *secret {
                format!("secret-key:{email}")
            } else {
                (*email).to_owned()
            };
            serde_json::json!({
                "fingerprint": email.to_ascii_uppercase(),
                "verified": verified,
                "secret": secret,
                "data": Bytes(data.into_bytes()),
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "format": 1, "keys": keys })).unwrap()
}

fn key_of(fx: &Fixture, email: &str) -> KeyInfo {
    fx.storage
        .keys()
        .unwrap()
        .into_iter()
        .find(|key| key.fingerprint == email.to_ascii_uppercase())
        .unwrap()
}

#[test]
fn a_restored_key_is_verified_only_when_it_was_in_the_backup_or_is_here() {
    let fx = Fixture::new();
    let engine = pgp_engine(&fx);
    let report = restore(
        &engine,
        &keys_file(&[
            ("learned@example.org", false, false),
            ("met@example.org", true, false),
        ]),
        None,
    );
    assert_eq!(report.keys, 2);
    let verified = |email: &str| key_of(&fx, email).verification.is_verified();
    assert!(!verified("learned@example.org"));
    assert!(verified("met@example.org"));

    // The other way round, the verdict of this device stays and that of the
    // backup is added.
    let report = restore(
        &engine,
        &keys_file(&[
            ("learned@example.org", true, false),
            ("met@example.org", false, false),
        ]),
        None,
    );
    assert_eq!(report.keys, 0);
    assert!(verified("learned@example.org"));
    assert!(verified("met@example.org"));
}

#[test]
fn a_public_key_that_is_here_gets_the_secret_part_of_the_backup() {
    let fx = Fixture::new();
    let engine = pgp_engine(&fx);
    restore(
        &engine,
        &keys_file(&[("me@example.org", true, false)]),
        None,
    );
    let with_secret = keys_file(&[("me@example.org", false, true)]);

    let refused = restore(&engine, &with_secret, None);
    assert_eq!(refused.keys, 0);
    assert!(
        refused
            .warnings
            .iter()
            .any(|warning| warning.contains("ME@EXAMPLE.ORG")),
        "{refused:?}"
    );
    assert!(!key_of(&fx, "me@example.org").secret);

    let restored = restore(&engine, &with_secret, Some("test"));
    assert_eq!(restored.keys, 1);
    let key = key_of(&fx, "me@example.org");
    assert!(key.secret);
    assert!(key.verification.is_verified(), "the verdict here stays");
    assert_eq!(
        fx.secrets
            .get(SecretSlot::PrivateKey(key.id))
            .unwrap()
            .as_deref(),
        Some("secret-key:me@example.org")
    );
}

#[test]
fn rules_wait_for_their_folders_and_come_back_whole_and_in_order() {
    let rig = Rig::new(server());
    let rule = |name: &str, action, stop| Rule {
        id: None,
        name: name.to_owned(),
        enabled: true,
        all: true,
        conditions: vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Contains,
            value: name.to_owned(),
            negated: false,
        })],
        actions: vec![action],
        stop,
    };
    let archive = rig.mailbox("Archive").id;
    rig.engine
        .execute(Command::SetRules {
            account: rig.account,
            rules: vec![
                rule("boss", RuleAction::MoveTo(archive), true),
                rule("offer", RuleAction::Delete, false),
            ],
        })
        .unwrap();
    let file = export(&rig.engine, None);

    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let first = restore(&engine, &file, None);
    let account = fx.storage.accounts().unwrap()[0].id;
    assert!(
        fx.storage.local_rules(account).unwrap().rules.is_empty(),
        "the second rule alone would delete the mail the first one keeps"
    );
    assert!(
        first.accounts[0]
            .notes
            .iter()
            .any(|note| note.contains("\"boss\"") && note.contains("restore the backup again")),
        "{first:?}"
    );

    let folder = fx
        .storage
        .seed_mailbox(account, "Archive", MailboxRole::Archive, 1);
    let second = restore(&engine, &file, None);
    assert!(second.accounts[0].notes.is_empty(), "{second:?}");
    assert_eq!(
        fx.storage.local_rules(account).unwrap().rules,
        [
            rule("boss", RuleAction::MoveTo(folder), true),
            rule("offer", RuleAction::Delete, false),
        ]
    );
}

#[test]
fn an_account_the_restore_creates_gets_its_default_identity_back() {
    let source = Fixture::new();
    let (ada, _) = account(&source, "ada@example.com");
    source
        .storage
        .clone()
        .insert_identity(
            ada,
            &IdentityFields {
                is_default: true,
                ..identity("work@example.com", "")
            },
        )
        .unwrap();
    let file = export(&Engine::new(source.services(), manual_sync(50)), None);
    let default_of = |fx: &Fixture| {
        let defaults: Vec<_> = fx
            .storage
            .identities(None)
            .unwrap()
            .into_iter()
            .filter(|identity| identity.is_default)
            .map(|identity| identity.address)
            .collect();
        defaults
    };

    let new = Fixture::new();
    restore(&Engine::new(new.services(), manual_sync(50)), &file, None);
    assert_eq!(default_of(&new), [address("work@example.com")]);

    let kept = Fixture::new();
    account(&kept, "ada@example.com");
    restore(&Engine::new(kept.services(), manual_sync(50)), &file, None);
    assert_eq!(default_of(&kept), [address("ada@example.com")]);
}

#[test]
fn a_backup_of_a_higher_format_version_is_refused_and_changes_nothing() {
    let rig = Rig::new(server());
    let mut file: serde_json::Value = serde_json::from_slice(&export(&rig.engine, None)).unwrap();
    // A field in a newer layout may not deserialize as the current type.
    file["format"] = serde_json::json!(2);
    file["keys"] = serde_json::json!({ "future_layout": true });

    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let refused = engine
        .execute(Command::RestoreBackup {
            data: Bytes(serde_json::to_vec(&file).unwrap()),
            secret_key_passphrase: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::Unsupported);
    assert!(fx.storage.accounts().unwrap().is_empty());

    file["format"] = serde_json::json!(1);
    let malformed = engine
        .execute(Command::RestoreBackup {
            data: Bytes(serde_json::to_vec(&file).unwrap()),
            secret_key_passphrase: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(malformed).kind, FailureKind::InvalidInput);
    assert!(fx.storage.accounts().unwrap().is_empty());

    let garbage = engine
        .execute(Command::RestoreBackup {
            data: Bytes(b"not json".to_vec()),
            secret_key_passphrase: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(garbage).kind, FailureKind::InvalidInput);
}

fn account(fx: &Fixture, email: &str) -> (AccountId, IdentityId) {
    let (account, identity) = fx
        .storage
        .clone()
        .insert_account_with_identity(&NewAccount {
            address: address(email),
            display_name: "Local name".to_owned(),
        })
        .unwrap();
    (account.id, identity.id)
}

fn identity(email: &str, signature: &str) -> IdentityFields {
    IdentityFields {
        name: String::new(),
        address: address(email),
        reply_to: None,
        signature: signature.to_owned(),
        signature_html: None,
        is_default: false,
        signature_position: Default::default(),
    }
}

#[test]
fn restore_keeps_existing_identities_and_matches_folders_within_the_named_account() {
    let source = Fixture::new();
    let (ada, default_identity) = account(&source, "ADA@example.com");
    let archive = source
        .storage
        .seed_mailbox(ada, "Archive", MailboxRole::Archive, 1);
    let mut storage = source.storage.clone();
    storage
        .update_identity(
            default_identity,
            &identity("ADA@example.com", "Backup signature"),
        )
        .unwrap();
    storage
        .insert_identity(ada, &identity("alias@example.com", "Backup alias"))
        .unwrap();
    let source_engine = Engine::new(source.services(), manual_sync(50));
    source_engine
        .execute(Command::SetMailboxNotify {
            mailbox: archive,
            notify: Some(true),
        })
        .unwrap();
    let file = export(&source_engine, None);

    let target = Fixture::new();
    let (other, _) = account(&target, "other@example.com");
    let other_archive = target
        .storage
        .seed_mailbox(other, "Archive", MailboxRole::Archive, 1);
    let (ada, default_identity) = account(&target, "ada@example.com");
    let ada_archive = target
        .storage
        .seed_mailbox(ada, "Archive", MailboxRole::Archive, 1);
    let mut storage = target.storage.clone();
    storage
        .update_identity(
            default_identity,
            &identity("ada@example.com", "Local signature"),
        )
        .unwrap();
    storage
        .insert_identity(other, &identity("alias@example.com", "Other account alias"))
        .unwrap();
    let other_identities = storage.identities(Some(other)).unwrap();
    let target_engine = Engine::new(target.services(), manual_sync(50));

    target_engine
        .execute(Command::RestoreBackup {
            data: Bytes(file),
            secret_key_passphrase: None,
        })
        .unwrap();

    assert_eq!(storage.accounts().unwrap().len(), 2);
    assert_eq!(
        storage
            .identity(default_identity)
            .unwrap()
            .unwrap()
            .signature,
        "Local signature"
    );
    assert!(
        storage
            .identities(Some(ada))
            .unwrap()
            .iter()
            .any(|identity| identity.signature == "Backup alias")
    );
    assert_eq!(storage.identities(Some(other)).unwrap(), other_identities);
    let choices = storage.mailbox_notifications().unwrap();
    assert!(choices.contains(&(ada_archive, true)));
    assert!(choices.iter().all(|(mailbox, _)| *mailbox != other_archive));
}
