use async_channel::Receiver;
use fluxmail_proto::{
    AccountId, AccountSync, Command, DkimAlgorithm, DkimKeySource, DkimPublication, EmailAddress,
    Event, FailureKind, Identity, IdentityFields, IdentityId, MailboxRole, Query, Response,
    SyncState,
};

use super::super::Engine;
use crate::testing::{Fixture, manual_sync};
use crate::{SecretSlot, Secrets, Storage};

trait Kind {
    fn kind(self) -> FailureKind;
}

impl Kind for crate::Error {
    fn kind(self) -> FailureKind {
        fluxmail_proto::Failure::from(self).kind
    }
}

fn start(fixture: &Fixture) -> (Engine, AccountId, IdentityId) {
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let account = fixture.configured_account("ada@example.com").id;
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(fixture.services(), manual_sync(50));
    let events: Receiver<Event> = engine.subscribe();
    first_connect.send(()).unwrap();
    loop {
        let event = events.recv_blocking().unwrap();
        if matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        ) {
            break;
        }
    }
    let identity = identities(&engine).first().unwrap().id;
    (engine, account, identity)
}

fn identities(engine: &Engine) -> Vec<Identity> {
    match engine.query(Query::Identities).unwrap() {
        Response::Identities(items) => items,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn config(engine: &Engine, identity: IdentityId) -> Option<fluxmail_proto::DkimKeyConfig> {
    match engine.query(Query::DkimKey { identity }).unwrap() {
        Response::DkimKey(config) => config,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn set(
    engine: &Engine,
    identity: IdentityId,
    domain: &str,
    selector: &str,
    source: DkimKeySource,
) -> Result<(), crate::Error> {
    engine.execute(Command::SetDkimKey {
        identity,
        domain: domain.to_owned(),
        selector: selector.to_owned(),
        source,
    })
}

fn generate() -> DkimKeySource {
    DkimKeySource::Generate(DkimAlgorithm::Ed25519)
}

fn alias(engine: &Engine, account: AccountId, address: &str) -> IdentityId {
    engine
        .execute(Command::AddIdentity {
            account,
            fields: IdentityFields {
                name: "Alias".to_owned(),
                address: EmailAddress::parse(address).unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
        .unwrap();
    identities(engine)
        .into_iter()
        .find(|identity| identity.address.as_str() == address)
        .unwrap()
        .id
}

#[test]
fn an_identity_without_a_key_has_no_setup() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    assert_eq!(config(&engine, identity), None);
}

#[test]
fn a_new_key_goes_to_the_secret_store_and_its_record_is_published_by_name() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    set(&engine, identity, " Example.COM. ", "Mail", generate()).unwrap();
    let config = config(&engine, identity).unwrap();
    assert_eq!(config.identity, identity);
    assert_eq!(config.domain, "example.com");
    assert_eq!(config.selector, "mail");
    assert_eq!(config.algorithm, DkimAlgorithm::Ed25519);
    assert_eq!(config.record_name, "mail._domainkey.example.com");
    assert_eq!(config.record_value, "v=DKIM1; p=public-1");
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(identity)).unwrap(),
        Some("private-1".to_owned())
    );
}

#[test]
fn the_record_is_looked_up_at_the_name_and_with_the_text_the_setup_shows() {
    let fixture = Fixture::new();
    let (engine, account, identity) = start(&fixture);
    let check = || engine.query(Query::DkimPublication { identity });
    assert!(matches!(check(), Err(crate::Error::DkimKeyMissing(missing)) if missing == identity));

    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    let answer = |publication| Response::DkimPublication(publication);
    assert_eq!(check().unwrap(), answer(DkimPublication::Missing));
    let shown = config(&engine, identity).unwrap();
    fixture
        .mail_auth
        .publish(&shown.record_name, &shown.record_value);
    assert_eq!(check().unwrap(), answer(DkimPublication::Published));

    // The record in DNS is the replaced key's.
    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    assert_eq!(check().unwrap(), answer(DkimPublication::Different));
    // Each lookup went out as the identity's account.
    assert_eq!(fixture.mail_auth.take_scopes(), [Some(account); 3]);
}

#[test]
fn the_private_key_never_appears_in_the_answer() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    let answer = format!("{:?}", config(&engine, identity));
    assert!(!answer.contains("private-1"), "{answer}");
}

#[test]
fn a_second_key_replaces_the_first_one() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    set(&engine, identity, "example.com", "one", generate()).unwrap();
    set(
        &engine,
        identity,
        "example.com",
        "two",
        DkimKeySource::Import {
            private_key: "imported".to_owned(),
        },
    )
    .unwrap();
    let config = config(&engine, identity).unwrap();
    assert_eq!(config.selector, "two");
    assert_eq!(config.record_value, "v=DKIM1; p=public-of-imported");
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(identity)).unwrap(),
        Some("imported".to_owned())
    );
}

#[test]
fn a_domain_that_is_not_the_identitys_or_a_parent_of_it_is_refused() {
    let fixture = Fixture::new();
    let (engine, account, identity) = start(&fixture);
    for domain in [
        "other.org",
        "mail.example.com",
        "com",
        "exa mple.com",
        "",
        "-a.com",
    ] {
        let error = set(&engine, identity, domain, "mail", generate()).unwrap_err();
        assert_eq!(error.kind(), FailureKind::InvalidInput, "{domain:?}");
    }
    assert_eq!(config(&engine, identity), None);
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(identity)).unwrap(),
        None
    );
    // An identity in a subdomain may sign as the parent.
    let news = alias(&engine, account, "news@mail.example.com");
    set(&engine, news, "example.com", "mail", generate()).unwrap();
    set(&engine, news, "mail.example.com", "mail", generate()).unwrap();
    assert!(set(&engine, news, "sub.mail.example.com", "mail", generate()).is_err());
}

#[test]
fn a_selector_that_is_not_dns_labels_is_refused() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    for selector in ["", "bad selector", "a..b", "-a", "a_b", "a;b=c"] {
        let error = set(&engine, identity, "example.com", selector, generate()).unwrap_err();
        assert_eq!(error.kind(), FailureKind::InvalidInput, "{selector:?}");
    }
    set(
        &engine,
        identity,
        "example.com",
        "s2026.eu-west",
        generate(),
    )
    .unwrap();
}

#[test]
fn a_key_the_signer_refuses_changes_nothing() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    let error = set(
        &engine,
        identity,
        "example.com",
        "next",
        DkimKeySource::Import {
            private_key: "  ".to_owned(),
        },
    )
    .unwrap_err();
    assert_eq!(error.kind(), FailureKind::InvalidInput);
    assert_eq!(config(&engine, identity).unwrap().selector, "mail");
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(identity)).unwrap(),
        Some("private-1".to_owned())
    );
}

#[test]
fn an_unknown_identity_is_not_found() {
    let fixture = Fixture::new();
    let (engine, _, _) = start(&fixture);
    let unknown = IdentityId::new(999);
    assert_eq!(
        set(&engine, unknown, "example.com", "mail", generate())
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
    assert_eq!(
        engine
            .query(Query::DkimKey { identity: unknown })
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
    assert_eq!(
        engine
            .execute(Command::RemoveDkimKey { identity: unknown })
            .unwrap_err()
            .kind(),
        FailureKind::NotFound
    );
}

#[test]
fn removing_a_key_stops_signing_and_forgets_the_secret() {
    let fixture = Fixture::new();
    let (engine, _, identity) = start(&fixture);
    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    engine.execute(Command::RemoveDkimKey { identity }).unwrap();
    assert_eq!(config(&engine, identity), None);
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(identity)).unwrap(),
        None
    );
    assert_eq!(fixture.storage.dkim_setup(identity).unwrap(), None);
    // Removing what is not there is not an error.
    engine.execute(Command::RemoveDkimKey { identity }).unwrap();
}

#[test]
fn removing_an_identity_forgets_its_key() {
    let fixture = Fixture::new();
    let (engine, account, _) = start(&fixture);
    let news = alias(&engine, account, "news@example.com");
    set(&engine, news, "example.com", "mail", generate()).unwrap();
    engine
        .execute(Command::RemoveIdentity { id: news })
        .unwrap();
    assert_eq!(
        fixture.secrets.get(SecretSlot::DkimKey(news)).unwrap(),
        None
    );
    assert_eq!(fixture.storage.dkim_setup(news).unwrap(), None);
}

#[test]
fn removing_the_account_forgets_the_keys_of_all_its_identities() {
    let fixture = Fixture::new();
    let (engine, account, identity) = start(&fixture);
    let news = alias(&engine, account, "news@example.com");
    set(&engine, identity, "example.com", "mail", generate()).unwrap();
    set(&engine, news, "example.com", "news", generate()).unwrap();
    engine
        .execute(Command::RemoveAccount { id: account })
        .unwrap();
    for id in [identity, news] {
        assert_eq!(fixture.secrets.get(SecretSlot::DkimKey(id)).unwrap(), None);
        assert_eq!(fixture.storage.dkim_setup(id).unwrap(), None);
    }
}
