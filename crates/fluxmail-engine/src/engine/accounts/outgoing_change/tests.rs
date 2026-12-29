use fluxmail_proto::{
    Command, ComposeId, Failure, FailureKind, Pop3Retention, Pop3Settings, Query, Response,
    Security,
};

use super::*;
use crate::testing::{
    Fixture, MemorySecrets, MemoryStorage, PASSWORD, imap_settings, manual_sync, settings,
};
use crate::{Envelope, NewOutbox, SecretSlot, Secrets, SecretsError};

fn setup() -> (Engine, Fixture, AccountId) {
    let fixture = Fixture::new();
    // Install settings after opening the engine so the worker does not
    // deliver this test's queue while the person is considering a change.
    let engine = Engine::new(fixture.services(), manual_sync(20));
    let id = fixture.configured_account("ada@example.com").id;
    fixture.clock.set(100);
    (engine, fixture, id)
}

fn waiting() -> OutboxPhase {
    OutboxPhase::LocalHold {
        until: 3600,
        limited: 0,
    }
}

fn queue(
    storage: &mut MemoryStorage,
    account: AccountId,
    kind: OutboxKind,
    phase: OutboxPhase,
) -> OutboxId {
    storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(7),
            account,
            kind,
            phase,
            raw: b"Subject: Private\r\n\r\nUnpublished report".to_vec(),
            envelope: Envelope::new("ada@example.com", vec!["customer@example.com".into()]),
            subject: "Private".to_owned(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 100,
            schedule: None,
        })
        .unwrap()
        .item
        .id
}

fn review(engine: &Engine, account: AccountId, settings: &ServerSettings) -> Vec<OutboxId> {
    let Response::OutgoingServerChange(ids) = engine
        .query(Query::OutgoingServerChange {
            account,
            settings: Box::new(settings.clone()),
        })
        .unwrap()
    else {
        panic!("expected a list of affected entries");
    };
    ids
}

fn changed() -> ServerSettings {
    let mut next = imap_settings();
    next.outgoing.host = "new.example.net".into();
    ServerSettings::Imap(next)
}

fn checked(id: AccountId, expected: Vec<OutboxId>) -> Command {
    Command::ConfigureAccountChecked {
        id,
        previous: Box::new(settings()),
        settings: changed(),
        secret: Some(PASSWORD.to_owned()),
        expected,
    }
}

#[test]
fn server_review_counts_only_mail_that_can_reach_the_changed_destination() {
    let (engine, mut fx, id) = setup();
    let other = fx.configured_account("other@example.com").id;
    queue(&mut fx.storage, other, OutboxKind::Send, waiting());
    let local = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
    let failed = queue(&mut fx.storage, id, OutboxKind::Send, OutboxPhase::Ready);
    fx.storage
        .set_outbox_state(
            failed,
            &OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "retry")),
        )
        .unwrap();
    let draft = queue(
        &mut fx.storage,
        id,
        OutboxKind::SaveDraft,
        OutboxPhase::Ready,
    );
    let accepted = queue(
        &mut fx.storage,
        id,
        OutboxKind::Send,
        OutboxPhase::Submitted,
    );
    let returned = queue(&mut fx.storage, id, OutboxKind::Send, OutboxPhase::Ready);
    fx.storage
        .set_outbox_state(returned, &OutboxState::Returned)
        .unwrap();
    queue(
        &mut fx.storage,
        id,
        OutboxKind::Send,
        OutboxPhase::Filed(None),
    );

    assert_eq!(review(&engine, id, &changed()), [local, failed]);
    let mut next = imap_settings();
    next.incoming.host = "new.example.net".into();
    assert_eq!(
        review(&engine, id, &ServerSettings::Imap(next)),
        [local, failed, draft, accepted]
    );
    let mut login = imap_settings();
    login.username = "new-login".into();
    assert_eq!(
        review(&engine, id, &ServerSettings::Imap(login)),
        [local, failed, draft, accepted]
    );
    let mut repair = imap_settings();
    repair.incoming.port = 994;
    repair.outgoing.host = "SMTP.EXAMPLE.COM.".into();
    repair.outgoing.port = 465;
    repair.outgoing.security = Security::Tls;
    assert!(review(&engine, id, &ServerSettings::Imap(repair)).is_empty());
    let smtp = imap_settings();
    let pop = ServerSettings::Pop3(Pop3Settings {
        incoming: smtp.incoming,
        outgoing: smtp.outgoing,
        username: "new-login".into(),
        auth: smtp.auth,
        retention: Pop3Retention::Keep,
        sieve: None,
    });
    assert_eq!(review(&engine, id, &pop), [local, failed]);
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn switching_smtp_rejects_a_stale_review_even_if_the_count_stays_the_same() {
    let (engine, mut fx, id) = setup();
    let old = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
    let ids = review(&engine, id, &changed());
    assert_eq!(ids, [old]);
    fx.storage.delete_outbox(old).unwrap();
    let new = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
    for command in [
        Command::ConfigureAccount {
            id,
            settings: changed(),
            secret: Some(PASSWORD.to_owned()),
        },
        checked(id, ids),
        checked(id, vec![]),
        Command::ConfigureAccountChecked {
            id,
            previous: Box::new(changed()),
            settings: changed(),
            secret: Some(PASSWORD.to_owned()),
            expected: vec![new],
        },
    ] {
        assert!(matches!(
            engine.execute(command),
            Err(Error::OutgoingServerChanged)
        ));
    }
    assert_eq!(fx.server.connects(), 0);
    assert_eq!(
        fx.storage.account(id).unwrap().unwrap().settings,
        Some(settings())
    );
    let fresh = review(&engine, id, &changed());
    assert_eq!(fresh, [new]);
    engine.execute(checked(id, fresh)).unwrap();
    assert_eq!(
        fx.storage.account(id).unwrap().unwrap().settings,
        Some(changed())
    );
    assert_eq!(
        fx.storage.outbox_entry(new).unwrap().unwrap().phase,
        waiting()
    );
}

struct MailDuringPasswordUpdate {
    storage: MemoryStorage,
    secrets: MemorySecrets,
}

impl Secrets for MailDuringPasswordUpdate {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        self.secrets.get(slot)
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        self.secrets.set(slot, value)?;
        if let SecretSlot::Password(id) = slot
            && value == PASSWORD
        {
            queue(&mut self.storage.clone(), id, OutboxKind::Send, waiting());
        }
        Ok(())
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        self.secrets.delete(slot)
    }
}

#[test]
fn mail_added_after_login_invalidates_the_change_and_restores_the_old_password() {
    let fixture = Fixture::new();
    let mut services = fixture.services();
    services.secrets = Box::new(MailDuringPasswordUpdate {
        storage: fixture.storage.clone(),
        secrets: fixture.secrets.clone(),
    });
    let engine = Engine::new(services, manual_sync(20));
    let id = fixture.configured_account("ada@example.com").id;
    fixture.secrets.put_password(id, "old password");
    assert!(matches!(
        engine.execute(checked(id, Vec::new())),
        Err(Error::OutgoingServerChanged)
    ));
    assert_eq!(
        fixture.secrets.password(id).as_deref(),
        Some("old password")
    );
    assert_eq!(
        fixture.storage.account(id).unwrap().unwrap().settings,
        Some(settings())
    );
    assert_eq!(review(&engine, id, &changed()).len(), 1);
}
