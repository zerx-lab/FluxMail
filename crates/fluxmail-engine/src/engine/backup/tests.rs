use fluxmail_proto::{
    AccountId, BackupIssue, BackupItem, BackupReason, Bytes, Command, Contact, ContactEmail,
    ContactFields, ContactId, ContactPhone, ContactSource, EmailAddress, Event, Failure,
    FailureKind, IdentityFields, IdentityId, KeyInfo, KeywordHue, MailboxRole, MatchKind,
    NewAccount, NewProxy, NewProxyRoute, Proxy, ProxyKind, ProxyLogin, ProxyRoute, Query, Response,
    RestoreReport, RestoredAccountOutcome, Rule, RuleAction, RuleCondition, Search, SearchCriteria,
    SearchScope, SenderDecision, TextMatch, Vacation,
};

use crate::engine::rig::{Rig, server};
use crate::testing::{Fixture, PASSWORD, ScriptedPgp, manual_sync};
use crate::{ContactState, Engine, SecretSlot, Secrets, SecretsError, Storage, StoredContact};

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
fn a_socks4_proxy_returns_with_its_user_id_and_one_with_a_password_is_asked_for() {
    for (kind, restored) in [(ProxyKind::Socks4, true), (ProxyKind::Socks5, false)] {
        let proxy = |host: &str| NewProxy {
            kind,
            host: host.to_owned(),
            port: 1080,
            login: Some(ProxyLogin {
                username: "ada".to_owned(),
                password: if restored { "" } else { "secret" }.to_owned(),
            }),
        };
        let rig = Rig::new(server());
        rig.engine
            .execute(Command::SetProxy {
                proxy: Some(proxy("proxy.example.com")),
            })
            .unwrap();
        rig.engine
            .execute(Command::SetAccountProxy {
                account: rig.account,
                route: Some(NewProxyRoute::Proxy(proxy("own.example.com"))),
            })
            .unwrap();
        let file = export(&rig.engine, None);

        let fx = Fixture::new();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        engine
            .execute(Command::RestoreBackup {
                data: Bytes(file),
                secret_key_passphrase: None,
            })
            .unwrap();
        let report = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                Event::BackupRestored(report) => Some(report),
                _ => None,
            })
            .unwrap();

        let stored = |host: &str| Proxy {
            kind,
            host: host.to_owned(),
            port: 1080,
            username: Some("ada".to_owned()),
        };
        let network = fx.storage.network().unwrap();
        let routes: Vec<ProxyRoute> = network
            .account_proxies
            .into_iter()
            .map(|entry| entry.route)
            .collect();
        if restored {
            assert_eq!(network.proxy, Some(stored("proxy.example.com")));
            assert_eq!(routes, [ProxyRoute::Proxy(stored("own.example.com"))]);
            assert!(report.issues.is_empty(), "{report:?}");
        } else {
            assert_eq!((network.proxy, routes), (None, Vec::new()));
            assert_eq!(report.issues.len(), 2, "{report:?}");
            for item in [BackupItem::Proxy, BackupItem::AccountProxy] {
                assert!(
                    report
                        .issues
                        .iter()
                        .any(|issue| issue.item == item
                            && issue.reason == BackupReason::PasswordNeeded),
                    "{report:?}"
                );
            }
        }
    }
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
            group: None,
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
    for (sender, decision) in [
        ("grace@example.org", SenderDecision::Accept),
        ("spam@example.org", SenderDecision::Block),
    ] {
        rig.engine
            .execute(Command::DecideSenders {
                senders: vec![sender.to_owned()],
                decision,
            })
            .unwrap();
    }
    rig.engine
        .execute(Command::SetSenderScreening { enabled: true })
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
    let Response::SenderPolicies(policies) = engine.query(Query::SenderPolicies).unwrap() else {
        panic!("not policies");
    };
    assert!(policies.screening);
    assert_eq!(policies.accepted, ["grace@example.org"]);
    assert_eq!(policies.blocked, ["spam@example.org"]);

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
    let skipped =
        BackupIssue::new(BackupItem::SavedSearch, BackupReason::Incomplete).named("unknown device");
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
            event, Event::BackupRestored(report) if report.issues.contains(&skipped)
        ))
    );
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
    assert_eq!(
        report.issues,
        [
            BackupIssue::new(BackupItem::Key, BackupReason::AccountMissing)
                .named("LOST@EXAMPLE.ORG")
        ]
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

/// A store of secrets that is locked.
struct LockedSecrets;

impl Secrets for LockedSecrets {
    fn get(&self, _: SecretSlot) -> Result<Option<String>, SecretsError> {
        Err(SecretsError::new("the keychain is locked"))
    }

    fn set(&self, _: SecretSlot, _: &str) -> Result<(), SecretsError> {
        Err(SecretsError::new("the keychain is locked"))
    }

    fn delete(&self, _: SecretSlot) -> Result<(), SecretsError> {
        Err(SecretsError::new("the keychain is locked"))
    }
}

/// A backup of two accounts with server settings, then a contact.
fn two_accounts_file() -> serde_json::Value {
    let rig = Rig::new(server());
    rig.engine
        .execute(Command::AddContact {
            fields: ContactFields {
                name: "Grace".to_owned(),
                ..ContactFields::default()
            },
            account: None,
            group: None,
        })
        .unwrap();
    let mut file: serde_json::Value = serde_json::from_slice(&export(&rig.engine, None)).unwrap();
    let accounts = file["accounts"].as_array_mut().unwrap();
    let mut second = accounts[0].clone();
    second["address"] = serde_json::json!("bob@example.com");
    second["identities"] = serde_json::json!([]);
    accounts.push(second);
    file
}

#[test]
fn a_locked_store_of_secrets_does_not_stop_a_restore() {
    let file = serde_json::to_vec(&two_accounts_file()).unwrap();
    let fx = Fixture::new();
    let mut services = fx.services();
    services.secrets = Box::new(LockedSecrets);
    let engine = Engine::new(services, manual_sync(50));

    let report = restore(&engine, &file, None);

    assert_eq!(report.failure, None);
    assert_eq!((report.accounts.len(), report.contacts), (2, 1));
    for account in &report.accounts {
        assert_eq!(account.outcome, RestoredAccountOutcome::Added);
        assert!(account.needs_credentials, "{account:?}");
        let unread = BackupIssue::new(BackupItem::Credentials, BackupReason::SecretsUnavailable)
            .of(&account.address);
        assert!(report.issues.contains(&unread), "{report:?}");
    }
}

#[test]
fn tracked_restores_echo_the_right_attempt_when_interrupted_and_retried() {
    let mut backup: super::Backup = serde_json::from_value(two_accounts_file()).unwrap();
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    let run = |request, backup: &super::Backup| {
        engine.execute(Command::RestoreBackupTracked {
            request,
            data: Bytes(serde_json::to_vec(backup).unwrap()),
            secret_key_passphrase: None,
        })
    };
    let reports = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                Event::BackupRestored(report) => Some(report),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(run(Bytes(vec![1; RestoreReport::REQUEST_BYTES - 1]), &backup).is_err());
    assert!(fx.storage.accounts().unwrap().is_empty());
    assert!(reports().is_empty());

    let first = Bytes(vec![1; RestoreReport::REQUEST_BYTES]);
    let second = Bytes(vec![2; RestoreReport::REQUEST_BYTES]);
    backup.accounts.last_mut().unwrap().display_name = "two\nlines".to_owned();
    run(first.clone(), &backup).unwrap();
    backup.accounts.last_mut().unwrap().display_name = "Grace".to_owned();
    run(second.clone(), &backup).unwrap();
    let results = reports();
    let [partial, finished] = results.as_slice() else {
        panic!("two attempts expected: {results:?}");
    };
    assert_eq!(partial.request.as_ref(), Some(&first));
    assert!(partial.failure.is_some());
    assert_eq!(partial.accounts.len(), 1);
    assert_eq!(finished.request.as_ref(), Some(&second));
    assert!(finished.failure.is_none());
    assert_eq!(finished.accounts.len(), 2);
    let legacy = restore(&engine, &serde_json::to_vec(&backup).unwrap(), None);
    assert_eq!(legacy.request, None);
}

#[test]
fn a_restore_that_stops_midway_reports_what_it_did_and_can_be_done_again() {
    let mut file = two_accounts_file();
    let name = file["accounts"][1]["display_name"].take();
    file["accounts"][1]["display_name"] = serde_json::json!("two\nlines");
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));

    let report = restore(&engine, &serde_json::to_vec(&file).unwrap(), None);

    assert!(report.failure.is_some(), "{report:?}");
    let [first] = report.accounts.as_slice() else {
        panic!("one account expected: {report:?}");
    };
    assert_eq!(first.address, address("ada@example.com"));
    assert_eq!(first.outcome, RestoredAccountOutcome::Added);
    assert_eq!(report.contacts, 0);
    assert_eq!(fx.storage.accounts().unwrap().len(), 1);

    file["accounts"][1]["display_name"] = name;
    let report = restore(&engine, &serde_json::to_vec(&file).unwrap(), None);
    assert_eq!(report.failure, None);
    let outcomes: Vec<_> = report
        .accounts
        .iter()
        .map(|account| account.outcome)
        .collect();
    assert_eq!(
        outcomes,
        [RestoredAccountOutcome::Kept, RestoredAccountOutcome::Added]
    );
    assert_eq!(report.contacts, 1);
}

fn person(name: &str, email: Option<&str>, phone: &str) -> ContactFields {
    ContactFields {
        name: name.to_owned(),
        emails: email
            .map(|address| ContactEmail {
                address: address.to_owned(),
                label: None,
            })
            .into_iter()
            .collect(),
        phones: vec![ContactPhone {
            number: phone.to_owned(),
            label: None,
        }],
        ..ContactFields::default()
    }
}

fn save(engine: &Engine, fields: ContactFields) {
    engine
        .execute(Command::AddContact {
            fields,
            account: None,
            group: None,
        })
        .unwrap();
}

/// The name and phone of every contact, sorted, and whether mail collected
/// it.
fn people(engine: &Engine) -> Vec<(String, String, bool)> {
    let mut people: Vec<_> = engine
        .contacts("", 100)
        .unwrap()
        .into_iter()
        .map(|contact| {
            let phone = contact.fields.phones.first();
            (
                contact.fields.name.clone(),
                phone.map(|phone| phone.number.clone()).unwrap_or_default(),
                contact.collected,
            )
        })
        .collect();
    people.sort();
    people
}

#[test]
fn contacts_that_share_an_address_or_a_name_all_come_back_once() {
    let rig = Rig::new(server());
    for fields in [
        person("Ann", Some("family@example.org"), "1"),
        person("Bob", Some("family@example.org"), "2"),
        person("Mom", None, "3"),
        person("Mom", None, "4"),
        person("Grace", Some("grace@example.org"), "5"),
    ] {
        save(&rig.engine, fields);
    }
    let file = export(&rig.engine, None);

    // Mail has collected one of them here already.
    let fx = Fixture::new();
    fx.storage
        .clone()
        .insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields: ContactFields {
                    phones: Vec::new(),
                    ..person("", Some("grace@example.org"), "")
                },
                uid: "collected".to_owned(),
                collected: true,
                uses: 3,
                last_used: Some(1),
                source: None,
            },
            link: None,
            vcard: None,
            members: None,
            state: ContactState::Clean,
        })
        .unwrap();
    let engine = Engine::new(fx.services(), manual_sync(50));

    let report = restore(&engine, &file, None);
    assert_eq!(report.contacts, 5, "{report:?}");
    let all = [
        ("Ann", "1"),
        ("Bob", "2"),
        ("Grace", "5"),
        ("Mom", "3"),
        ("Mom", "4"),
    ]
    .map(|(name, phone)| (name.to_owned(), phone.to_owned(), false));
    assert_eq!(people(&engine), all);

    let again = restore(&engine, &file, None);
    assert_eq!(again.contacts, 0, "{again:?}");
    assert_eq!(people(&engine), all);
}

#[test]
fn a_contact_group_comes_back_with_its_members() {
    let rig = Rig::new(server());
    save(&rig.engine, person("Ann", None, "1"));
    save(&rig.engine, person("Bob", None, "2"));
    let synced = |account| StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: person("Cleo", None, "3"),
            uid: "cleo".to_owned(),
            collected: false,
            uses: 0,
            last_used: None,
            source: Some(ContactSource {
                account,
                addressbook: "Book".to_owned(),
            }),
        },
        link: None,
        vcard: None,
        members: None,
        state: ContactState::Clean,
    };
    rig.fx
        .storage
        .clone()
        .insert_contact(&synced(rig.account))
        .unwrap();
    let members = rig
        .engine
        .contacts("", 100)
        .unwrap()
        .into_iter()
        .map(|contact| contact.id)
        .collect();
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Family".to_owned(),
            members,
            account: None,
        })
        .unwrap();
    let file = export(&rig.engine, None);

    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let groups = || -> Vec<(String, Vec<String>)> {
        let people = engine.contacts("", 100).unwrap();
        engine
            .contact_groups()
            .unwrap()
            .into_iter()
            .map(|group| {
                let mut names: Vec<String> = people
                    .iter()
                    .filter(|contact| group.members.contains(&contact.id))
                    .map(|contact| contact.fields.name.clone())
                    .collect();
                names.sort();
                (group.name, names)
            })
            .collect()
    };
    let family = |names: &[&str]| {
        let names = names.iter().map(|&name| name.to_owned()).collect();
        vec![("Family".to_owned(), names)]
    };

    // A second restore makes no second group.
    for _ in 0..2 {
        let report = restore(&engine, &file, None);
        assert!(
            report
                .issues
                .iter()
                .all(|issue| issue.item != BackupItem::ContactGroup),
            "{report:?}"
        );
        assert_eq!(groups(), family(&["Ann", "Bob"]));
    }
    // The member its server keeps joins once it is synced.
    let account = fx.storage.accounts().unwrap()[0].id;
    fx.storage.clone().insert_contact(&synced(account)).unwrap();
    assert_eq!(groups(), family(&["Ann", "Bob", "Cleo"]));
}

#[test]
fn a_contact_edited_since_the_backup_stays_as_it_is() {
    let rig = Rig::new(server());
    save(&rig.engine, person("Ann", Some("ann@example.org"), "1"));
    let ann = rig.engine.contacts("", 100).unwrap()[0].id;
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Family".to_owned(),
            members: vec![ann],
            account: None,
        })
        .unwrap();
    let file = export(&rig.engine, None);
    // As versions that kept no UIDs wrote it.
    let mut older: serde_json::Value = serde_json::from_slice(&file).unwrap();
    let uid = older["contacts"][0].as_object_mut().unwrap().remove("uid");
    assert!(uid.is_some());
    let older = serde_json::to_vec(&older).unwrap();

    rig.engine
        .execute(Command::UpdateContact {
            id: ann,
            fields: person("Ann", Some("ann@example.org"), "2"),
        })
        .unwrap();
    for file in [&file, &older] {
        let report = restore(&rig.engine, file, None);
        assert_eq!(report.contacts, 0, "{report:?}");
        assert_eq!(
            people(&rig.engine),
            [("Ann".to_owned(), "2".to_owned(), false)]
        );
        let groups = rig.engine.contact_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members, [ann]);
    }

    // On another device it is known by the same UID, whatever changes.
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    assert_eq!(restore(&engine, &file, None).contacts, 1);
    let id = engine.contacts("", 100).unwrap()[0].id;
    engine
        .execute(Command::UpdateContact {
            id,
            fields: person("Anna", Some("anna@example.org"), "3"),
        })
        .unwrap();
    assert_eq!(restore(&engine, &file, None).contacts, 0);
    assert_eq!(
        people(&engine),
        [("Anna".to_owned(), "3".to_owned(), false)]
    );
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
    assert_eq!(
        refused.issues,
        [
            BackupIssue::new(BackupItem::Key, BackupReason::PassphraseNeeded)
                .named("ME@EXAMPLE.ORG")
        ]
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
fn a_wrong_passphrase_is_refused_before_anything_is_restored() {
    let rig = Rig::new(server());
    let mut file: serde_json::Value = serde_json::from_slice(&export(&rig.engine, None)).unwrap();
    file["forgotten"] = serde_json::json!(["gone@example.org"]);
    file["keys"] = serde_json::json!([{
        "fingerprint": "ME@EXAMPLE.ORG",
        "secret": true,
        "data": Bytes(b"sealed:right:secret-key:me@example.org".to_vec()),
    }]);
    let file = serde_json::to_vec(&file).unwrap();

    let fx = Fixture::new();
    let engine = pgp_engine(&fx);
    let events = engine.subscribe();
    let refused = engine
        .execute(Command::RestoreBackup {
            data: Bytes(file.clone()),
            secret_key_passphrase: Some("wrong".to_owned()),
        })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::WrongPassphrase);
    assert!(events.try_recv().is_err(), "nothing changed");
    assert_eq!(fx.storage.accounts().unwrap(), []);
    assert_eq!(fx.storage.keys().unwrap(), []);
    assert!(fx.storage.forgotten_addresses().unwrap().is_empty());

    let report = restore(&engine, &file, Some("right"));
    assert_eq!((report.accounts.len(), report.keys), (1, 1));
    assert!(key_of(&fx, "me@example.org").secret);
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
    let waiting = BackupIssue::new(BackupItem::Rules, BackupReason::FolderMissing)
        .of(&first.accounts[0].address)
        .named("boss");
    assert!(first.issues.contains(&waiting), "{first:?}");

    let folder = fx
        .storage
        .seed_mailbox(account, "Archive", MailboxRole::Archive, 1);
    let second = restore(&engine, &file, None);
    assert_eq!(second.issues, [], "{second:?}");
    assert_eq!(
        fx.storage.local_rules(account).unwrap().rules,
        [
            rule("boss", RuleAction::MoveTo(folder), true),
            rule("offer", RuleAction::Delete, false),
        ]
    );
}

#[test]
fn a_backup_never_keeps_a_delete_rule_without_the_rule_that_stops_it() {
    let rig = Rig::new(server());
    let archive = rig.mailbox("Archive").id;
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
    rig.engine
        .execute(Command::SetRules {
            account: rig.account,
            rules: vec![
                rule("boss", RuleAction::MoveTo(archive), true),
                rule("offer", RuleAction::Delete, false),
            ],
        })
        .unwrap();
    let full = export(&rig.engine, None);
    let mut storage = rig.fx.storage.clone();
    storage.delete_mailbox(archive).unwrap();
    let backup = rig.engine.export_backup(None).unwrap();
    assert!(
        backup.issues.contains(
            &BackupIssue::new(BackupItem::Rules, BackupReason::FolderMissing)
                .of(&address("ada@example.com"))
                .named("boss")
        )
    );
    let target = Fixture::new();
    let engine = Engine::new(target.services(), manual_sync(50));
    restore(&engine, &backup.data, None);
    let account = target.storage.accounts().unwrap().first().unwrap().id;
    assert!(
        target
            .storage
            .local_rules(account)
            .unwrap()
            .rules
            .is_empty()
    );
    // Local and server folders can have the same name. Picking either one
    // by storage order could file a private message in the wrong place.
    let mut storage = target.storage.clone();
    let local = storage
        .create_local_mailbox(account, vec!["Archive".to_owned()], MailboxRole::Other)
        .unwrap();
    target
        .storage
        .seed_mailbox(account, "Archive", MailboxRole::Archive, 1);
    let delayed = restore(&engine, &full, None);
    assert!(
        delayed
            .issues
            .iter()
            .any(|issue| issue.item == BackupItem::Rules)
    );
    assert!(storage.local_rules(account).unwrap().rules.is_empty());
    storage.delete_mailbox(local.mailbox.id).unwrap();
    restore(&engine, &full, None);
    assert_eq!(storage.local_rules(account).unwrap().rules.len(), 2);
}

#[test]
fn an_automatic_reply_waits_for_its_specific_sender_and_copy_folder() {
    let rig = Rig::new(server());
    let mut storage = rig.fx.storage.clone();
    let alias = storage
        .insert_identity(rig.account, &identity("team@example.com", ""))
        .unwrap();
    rig.engine
        .execute(Command::SetVacation {
            account: rig.account,
            vacation: Vacation {
                identity: Some(alias.id),
                text: "Team is away".into(),
                enabled: true,
                ..Vacation::default()
            },
        })
        .unwrap();
    let full = export(&rig.engine, None);
    assert!(storage.delete_identity(alias.id).unwrap());
    let partial = rig.engine.export_backup(None).unwrap();
    let missing = BackupIssue::new(BackupItem::AutomaticReply, BackupReason::Incomplete)
        .of(&address("ada@example.com"));
    assert!(partial.issues.contains(&missing));
    let target = Fixture::new();
    let engine = Engine::new(target.services(), manual_sync(50));
    restore(&engine, &partial.data, None);
    let account = target.storage.accounts().unwrap().first().unwrap().id;
    let reply = || target.storage.local_rules(account).unwrap().vacation;
    assert_eq!(reply(), Vacation::default());

    let mut file: super::Backup = serde_json::from_slice(&full).unwrap();
    file.accounts.first_mut().unwrap().identities.clear();
    let prior = restore(&engine, &serde_json::to_vec(&file).unwrap(), None);
    assert!(prior.issues.contains(&missing));
    assert_eq!(reply(), Vacation::default());

    let team = target
        .storage
        .clone()
        .insert_identity(account, &identity("TEAM@example.com", ""))
        .unwrap();
    file.accounts
        .first_mut()
        .unwrap()
        .vacation
        .as_mut()
        .unwrap()
        .fcc = Some(vec!["Copies".to_owned()]);
    let pending = restore(&engine, &serde_json::to_vec(&file).unwrap(), None);
    assert!(
        pending.issues.contains(
            &BackupIssue::new(BackupItem::AutomaticReply, BackupReason::FolderMissing)
                .of(&address("ada@example.com"))
        )
    );
    assert_eq!(reply(), Vacation::default());
    restore(&engine, &full, None);
    assert_eq!(reply().identity, Some(team.id));
    assert!(reply().enabled);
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
