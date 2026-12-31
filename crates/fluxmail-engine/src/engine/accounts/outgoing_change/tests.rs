use fluxmail_proto::{
    Auth, Command, ComposeId, EmailAddress, Failure, FailureKind, GmailSettings, GraphSettings,
    JmapSettings, Pop3Retention, Pop3Settings, Query, Response, Security,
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

fn jmap() -> JmapSettings {
    JmapSettings {
        session_url: "https://mail.example.com/jmap/session".into(),
        username: "ada".into(),
        auth: Auth::Password,
        account_id: Some("A1".into()),
    }
}

#[test]
fn queued_mail_and_drafts_follow_a_native_mailbox_or_protocol_change_only_after_review() {
    let api = ServerSettings::Jmap(jmap());
    let shared = ServerSettings::Graph(GraphSettings {
        mailbox: Some(EmailAddress::parse("team@example.com").unwrap()),
    });
    for (previous, next) in [
        (settings(), api.clone()),
        (api.clone(), settings()),
        (
            api.clone(),
            ServerSettings::Jmap(JmapSettings {
                username: "other".into(),
                ..jmap()
            }),
        ),
        (
            api.clone(),
            ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.com/other/session".into(),
                ..jmap()
            }),
        ),
        (api, shared.clone()),
        (
            ServerSettings::Graph(GraphSettings::default()),
            shared.clone(),
        ),
        (
            shared,
            ServerSettings::Graph(GraphSettings {
                mailbox: Some(EmailAddress::parse("accounts@example.com").unwrap()),
            }),
        ),
    ] {
        let (engine, mut fx, id) = setup();
        fx.storage.set_account_settings(id, &previous).unwrap();
        let send = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
        let draft = queue(
            &mut fx.storage,
            id,
            OutboxKind::SaveDraft,
            OutboxPhase::Ready,
        );
        assert!(review(&engine, id, &previous).is_empty());
        assert_eq!(review(&engine, id, &next), [send, draft]);
        let secret = (next.auth() == Auth::Password).then(|| PASSWORD.to_owned());
        for command in [
            Command::ConfigureAccount {
                id,
                settings: next.clone(),
                secret: secret.clone(),
            },
            Command::OpenMailbox {
                id,
                settings: next.clone(),
                secret: secret.clone(),
                abandon: vec![send, draft],
            },
            Command::ConfigureAccountChecked {
                id,
                previous: Box::new(previous.clone()),
                settings: next,
                secret,
                expected: vec![send],
            },
        ] {
            assert!(matches!(
                engine.execute(command),
                Err(Error::OutgoingServerChanged)
            ));
        }
        assert_eq!(
            fx.storage.account(id).unwrap().unwrap().settings,
            Some(previous)
        );
        assert_eq!(fx.server.connects(), 0);
    }
}

#[test]
fn changing_a_microsoft_delegate_cannot_relabel_cached_mail_even_without_a_queue() {
    use crate::{MailboxRecord, NewMessage};
    use fluxmail_proto::MailboxRole;

    let graph = |address: Option<&str>| {
        ServerSettings::Graph(GraphSettings {
            mailbox: address.map(|address| EmailAddress::parse(address).unwrap()),
        })
    };
    let team = graph(Some("team@example.com"));
    let own = graph(None);
    for (previous, next) in [
        (own.clone(), team.clone()),
        (team.clone(), own.clone()),
        (team.clone(), graph(Some("billing@example.com"))),
        (settings(), team.clone()),
        (team, settings()),
    ] {
        let (engine, mut fx, id) = setup();
        fx.storage.set_account_settings(id, &previous).unwrap();
        let current = || fx.storage.account(id).unwrap().unwrap();
        assert!(check(&fx.storage, &current(), &next, None).is_ok());
        let inbox = fx
            .storage
            .insert_mailbox(
                id,
                &MailboxRecord {
                    remote: "old-inbox".into(),
                    path: vec!["Inbox".into()],
                    role: MailboxRole::Inbox,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id;
        fx.storage
            .insert_messages(
                inbox,
                vec![NewMessage {
                    uid: 1,
                    subject: "Private report".into(),
                    ..NewMessage::default()
                }],
            )
            .unwrap();
        let current = fx.storage.account(id).unwrap().unwrap();
        assert!(check(&fx.storage, &current, &previous, None).is_ok());
        assert!(review(&engine, id, &next).is_empty());
        let secret = (next.auth() == Auth::Password).then(|| PASSWORD.to_owned());
        for command in [
            Command::ConfigureAccount {
                id,
                settings: next.clone(),
                secret: secret.clone(),
            },
            Command::ConfigureAccountChecked {
                id,
                previous: Box::new(previous.clone()),
                settings: next.clone(),
                secret: secret.clone(),
                expected: vec![],
            },
            Command::OpenMailbox {
                id,
                settings: next.clone(),
                secret,
                abandon: vec![],
            },
        ] {
            assert!(matches!(
                engine.execute(command),
                Err(Error::GraphMailboxInUse)
            ));
        }
        // A worker may have cached the first folder while login was being verified.
        assert!(matches!(
            engine.store_settings(id, &next, &[]),
            Err(Error::GraphMailboxInUse)
        ));
        assert_eq!(
            fx.storage.account(id).unwrap().unwrap().settings,
            Some(previous)
        );
        assert_eq!(
            fx.storage.mailbox(inbox).unwrap().unwrap().mailbox.account,
            id
        );
        assert_eq!(fx.server.connects(), 0);
    }
}

#[test]
fn confirming_a_protocol_change_keeps_local_delivery_on_its_original_schedule() {
    let (engine, mut fx, id) = setup();
    let previous = ServerSettings::Jmap(jmap());
    fx.storage.set_account_settings(id, &previous).unwrap();
    let send = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
    let expected = review(&engine, id, &settings());
    assert_eq!(expected, [send]);
    engine
        .execute(Command::ConfigureAccountChecked {
            id,
            previous: Box::new(previous),
            settings: settings(),
            secret: Some(PASSWORD.to_owned()),
            expected,
        })
        .unwrap();
    assert_eq!(
        fx.storage.account(id).unwrap().unwrap().settings,
        Some(settings())
    );
    assert_eq!(
        fx.storage.outbox_entry(send).unwrap().unwrap().phase,
        waiting()
    );
}

#[test]
fn server_owned_submissions_and_gmail_cache_restrictions_take_priority_over_review() {
    for phase in [
        OutboxPhase::Submitting,
        OutboxPhase::HoldSubmitting {
            until: 1000,
            retry: false,
            unknown: false,
        },
        OutboxPhase::ServerPending {
            submission: "pending".into(),
            until: 1000,
            cancel: false,
            return_to_editor: false,
        },
    ] {
        let (engine, mut fx, id) = setup();
        let previous = ServerSettings::Jmap(jmap());
        fx.storage.set_account_settings(id, &previous).unwrap();
        let send = queue(&mut fx.storage, id, OutboxKind::Send, waiting());
        let command = || Command::ConfigureAccountChecked {
            id,
            previous: Box::new(previous.clone()),
            settings: settings(),
            secret: Some(PASSWORD.to_owned()),
            expected: vec![send],
        };
        assert_eq!(review(&engine, id, &settings()), [send]);
        queue(&mut fx.storage, id, OutboxKind::Send, phase);
        assert!(matches!(
            engine.query(Query::OutgoingServerChange {
                account: id,
                settings: Box::new(settings()),
            }),
            Err(Error::PendingSubmission)
        ));
        assert!(matches!(
            engine.execute(command()),
            Err(Error::PendingSubmission)
        ));
        assert!(matches!(
            engine.execute(Command::ConfigureAccount {
                id,
                settings: ServerSettings::Gmail(GmailSettings::default()),
                secret: None,
            }),
            Err(Error::GmailProtocolChange)
        ));
        assert_eq!(fx.server.connects(), 0);
    }
}

#[test]
fn native_repairs_and_released_graph_holds_do_not_require_review() {
    let (engine, mut fx, id) = setup();
    let shared = ServerSettings::Graph(GraphSettings {
        mailbox: Some(EmailAddress::parse("team@example.com").unwrap()),
    });
    fx.storage.set_account_settings(id, &shared).unwrap();
    queue(
        &mut fx.storage,
        id,
        OutboxKind::Send,
        OutboxPhase::ServerHeld { until: 1200 },
    );
    assert!(
        review(
            &engine,
            id,
            &ServerSettings::Graph(GraphSettings::default())
        )
        .is_empty()
    );
    let previous = ServerSettings::Jmap(jmap());
    fx.storage.set_account_settings(id, &previous).unwrap();
    queue(&mut fx.storage, id, OutboxKind::Send, waiting());
    let token = ServerSettings::Jmap(JmapSettings {
        auth: Auth::Token,
        ..jmap()
    });
    assert!(review(&engine, id, &token).is_empty());
    let other = ServerSettings::Jmap(JmapSettings {
        account_id: Some("A2".into()),
        ..jmap()
    });
    // This path already requires the queue to be empty. An in-progress
    // composition must also stop if the mailbox changed during rendering.
    assert!(review(&engine, id, &other).is_empty());
    let (account, _) = fx
        .storage
        .set_account_settings(id, &other)
        .unwrap()
        .unwrap();
    assert!(destination_changed(
        &previous,
        &account,
        OutboxKind::SaveDraft
    ));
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
