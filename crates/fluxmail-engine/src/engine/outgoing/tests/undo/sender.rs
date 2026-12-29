//! A saved envelope may outlive the identity its writer chose.

use super::*;
use crate::SecretsError;
use crate::testing::{MemorySecrets, MemoryStorage};

const ORIGINAL: &str = "ada@example.com";
const ALIAS: &str = "team@example.org";
const REPLACEMENT: &str = "new@example.org";

fn fields(address: &str) -> IdentityFields {
    IdentityFields {
        name: "Ada".into(),
        address: EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default: true,
        signature_position: fluxmail_proto::SignaturePosition::default(),
    }
}

fn check_failed(fixture: &Fixture, id: OutboxId) {
    let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
    assert!(!entry.item.accepted);
    assert!(!entry.uncertain);
    assert!(matches!(
        entry.item.state,
        OutboxState::Failed(Failure {
            kind: FailureKind::InvalidInput,
            ..
        })
    ));
}

#[test]
fn a_retired_alias_stops_a_scheduled_send_after_restart_and_preserves_the_message() {
    for remove in [true, false] {
        let (fixture, account, smtp) = setup();
        fixture.clock.set(START);
        let (engine, events) = start(&fixture, &smtp, Http::default());
        engine
            .execute(Command::AddIdentity {
                account,
                fields: fields(ALIAS),
            })
            .unwrap();
        let alias = identity_of(&engine, ALIAS);
        let mut letter = draft(account);
        letter.identity = Some(alias);
        letter.expected_sender = Some(ALIAS.into());
        engine
            .execute(Command::SendLater {
                draft: letter,
                replaces: None,
                at: AT,
                server_hold: false,
            })
            .unwrap();
        sync(&engine, &events, account);
        let id = outbox(&engine).first().unwrap().id;
        assert!(matches!(phase(&fixture, id), OutboxPhase::LocalHold { .. }));
        let raw = fixture.storage.outbox_raw(id).unwrap().unwrap();
        engine
            .execute(if remove {
                Command::RemoveIdentity { id: alias }
            } else {
                Command::UpdateIdentity {
                    id: alias,
                    fields: fields(REPLACEMENT),
                }
            })
            .unwrap();
        drop(engine);

        let (engine, events) = start(&fixture, &smtp, Http::default());
        fixture.clock.set(AT);
        sync(&engine, &events, account);
        check_failed(&fixture, id);
        assert!(matches!(
            engine.execute(Command::RetryOutgoing { id }),
            Err(Error::OutgoingInvalid(_))
        ));
        sync(&engine, &events, account);
        assert!(smtp.0.lock().unwrap().sends.is_empty());
        assert_eq!(fixture.storage.outbox_raw(id).unwrap().unwrap(), raw);
        let Response::EditableDraft(edited) = engine
            .query(Query::EditableDraft {
                source: fluxmail_proto::DraftSource::Outbox(id),
                compose: ComposeId(99),
            })
            .unwrap()
        else {
            panic!("expected an editable message");
        };
        assert_eq!(edited.draft.expected_sender.as_deref(), Some(ALIAS));
        assert_eq!(edited.text, "Some body text");
        assert_eq!(edited.draft.bcc, draft(account).bcc);

        // One invalid entry must not stop the next message.
        queue(&engine, draft(account));
        sync(&engine, &events, account);
        assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
        check_failed(&fixture, id);
    }
}

#[test]
fn changing_the_default_keeps_an_existing_sender_on_scheduled_mail() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue_later(&engine, account, AT, false);
    sync(&engine, &events, account);
    engine
        .execute(Command::AddIdentity {
            account,
            fields: fields(ALIAS),
        })
        .unwrap();
    fixture.clock.set(AT);
    sync(&engine, &events, account);
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 1);
    assert_eq!(state.sends.first().unwrap().0.from, ORIGINAL);
}

#[test]
fn a_sender_changed_during_the_capability_check_is_not_handed_to_the_server() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().capability_gate = Some(gate);
    let id = queue_undo(&engine, account);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    engine
        .execute(Command::UpdateIdentity {
            id: identity_of(&engine, ORIGINAL),
            fields: fields(REPLACEMENT),
        })
        .unwrap();
    release.send(()).unwrap();
    settled(&engine, account);
    check_failed(&fixture, id);
    jmap.assert_calls(&[Call::Capability]);
}

#[test]
fn a_sender_change_does_not_prevent_taking_back_a_server_hold() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    assert_eq!(phase(&fixture, id), pending(false));
    engine
        .execute(Command::UpdateIdentity {
            id: identity_of(&engine, ORIGINAL),
            fields: fields(REPLACEMENT),
        })
        .unwrap();
    request_cancel(&engine, id);
    settled(&engine, account);
    assert!(outbox(&engine).is_empty());
    assert_eq!(jmap.count(&Call::Cancel), 1);
}

/// Simulate an identity update between rendering the message and adding
/// its DKIM signature. No worker or timer is needed to trigger the change.
struct ChangedWhileSigning(MemorySecrets, MemoryStorage);

impl Secrets for ChangedWhileSigning {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        let value = self.0.get(slot)?;
        if let SecretSlot::DkimKey(id) = slot
            && value.is_some()
        {
            self.1
                .clone()
                .update_identity(id, &fields(REPLACEMENT))
                .unwrap();
        }
        Ok(value)
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        self.0.set(slot, value)
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        self.0.delete(slot)
    }
}

#[test]
fn a_sender_changed_during_signing_never_enters_the_outbox() {
    let (fixture, account, smtp) = setup();
    let mut services = fixture.services();
    services.secrets = Box::new(ChangedWhileSigning(
        fixture.secrets.clone(),
        fixture.storage.clone(),
    ));
    services.submitter = Box::new(smtp.clone());
    let engine = Engine::new(services, manual_sync(50));
    sign_as(&engine, identity_of(&engine, ORIGINAL), "mail");
    assert!(matches!(
        engine.execute(Command::SendMessage {
            draft: draft(account),
            replaces: None
        }),
        Err(Error::OutgoingInvalid(_))
    ));
    assert_eq!(fixture.mail_auth.signed().len(), 1);
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}
