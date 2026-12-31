use fluxmail_proto::{
    AccountId, AccountRemovalImpact, Command, ComposeId, Event, Failure, FailureKind, MailboxRole,
    OutboxId, OutboxKind, OutboxState, Query, Response,
};

use crate::testing::{Fixture, manual_sync};
use crate::{Engine, Envelope, Error, NewOutbox, OpKind, OutboxPhase, Storage};

fn queued(fx: &mut Fixture, account: AccountId, kind: OutboxKind, phase: OutboxPhase) -> OutboxId {
    fx.storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(1),
            account,
            kind,
            raw: b"Subject: Private\r\n\r\nDo not show".to_vec(),
            envelope: Envelope::new("ada@example.org", vec!["bob@example.org".into()]),
            subject: "Private".to_owned(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            phase,
            schedule: None,
        })
        .unwrap()
        .item
        .id
}

fn review(engine: &Engine, id: AccountId) -> AccountRemovalImpact {
    let response = engine.query(Query::AccountRemovalImpact(id)).unwrap();
    let Response::AccountRemovalImpact(impact) = response else {
        panic!("unexpected account removal response");
    };
    impact
}

#[test]
fn account_removal_distinguishes_unsent_unconfirmed_and_server_held_mail() {
    let mut fx = Fixture::new();
    let id = fx.account("ada@example.org").id;
    let other = fx.account("other@example.org").id;
    let engine = Engine::new(fx.services(), manual_sync(20));
    queued(&mut fx, id, OutboxKind::SaveDraft, OutboxPhase::Ready);
    let returned = queued(&mut fx, id, OutboxKind::Send, OutboxPhase::Ready);
    fx.storage
        .set_outbox_state(returned, &OutboxState::Returned)
        .unwrap();
    for phase in [
        OutboxPhase::Ready,
        OutboxPhase::Submitting,
        OutboxPhase::ServerPending {
            submission: "pending".into(),
            until: 2000,
            cancel: true,
            return_to_editor: false,
        },
        OutboxPhase::ServerHeld { until: 3000 },
        OutboxPhase::Submitted,
    ] {
        queued(&mut fx, id, OutboxKind::Send, phase);
    }
    let ignored = fx.storage.enqueue_op(id, OpKind::Move, vec![], 20).unwrap();
    fx.storage.discard_op(ignored.id).unwrap();
    fx.storage
        .enqueue_op(id, OpKind::Append, vec![], 21)
        .unwrap();
    let impact = review(&engine, id);
    assert_eq!(impact.unsent, 2);
    assert_eq!(impact.returned, 1);
    assert_eq!(impact.unconfirmed, 1);
    assert_eq!(impact.server_held, 2);
    assert_eq!(impact.unfinished, 1);
    assert_eq!(impact.operations, 1);
    assert_eq!(review(&engine, other).unsent, 0);
    let json = serde_json::to_string(&impact).unwrap();
    for private in ["example.org", "Private", "Do not show"] {
        assert!(!json.contains(private));
    }
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn checked_removal_rejects_another_account_or_replaced_draft_without_side_effects() {
    let mut fx = Fixture::new();
    let id = fx.account("ada@example.org").id;
    let other = fx.account("other@example.org").id;
    let engine = Engine::new(fx.services(), manual_sync(20));
    let events = engine.subscribe();
    let old = queued(&mut fx, id, OutboxKind::SaveDraft, OutboxPhase::Ready);
    let before = review(&engine, id);
    fx.storage.delete_outbox(old).unwrap();
    let new = queued(&mut fx, id, OutboxKind::SaveDraft, OutboxPhase::Ready);
    let fresh = review(&engine, id);
    assert_eq!(before.unsent, fresh.unsent);
    assert_ne!(before.version, fresh.version);
    for expected in [before, review(&engine, other)] {
        let error = engine
            .execute(Command::RemoveAccountChecked { id, expected })
            .unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
        assert!(fx.storage.outbox_entry(new).unwrap().is_some());
        assert!(events.try_recv().is_err());
        assert_eq!(fx.secrets.deletes(), 0);
    }
    // An unrelated account must not invalidate this confirmation.
    queued(&mut fx, other, OutboxKind::Send, OutboxPhase::Ready);
    engine
        .execute(Command::RemoveAccountChecked {
            id,
            expected: fresh,
        })
        .unwrap();
    assert_eq!(events.try_recv().unwrap(), Event::AccountRemoved { id });
    assert_eq!(review(&engine, other).unsent, 1);
    assert!(
        matches!(engine.query(Query::AccountRemovalImpact(id)), Err(Error::AccountNotFound(removed)) if removed == id)
    );
}

#[test]
fn local_mail_arriving_during_confirmation_stops_removal_even_at_the_same_count() {
    let mut fx = Fixture::new();
    let id = fx.account("ada@example.org").id;
    let engine = Engine::new(fx.services(), manual_sync(20));
    let folder = fx
        .storage
        .create_local_mailbox(id, vec!["Old".to_owned()], MailboxRole::Archive)
        .unwrap()
        .mailbox
        .id;
    let old = fx.storage.seed_message(folder, 1, "Original", 10);
    let expected = review(&engine, id);
    assert_eq!(expected.local.folder_messages, 1);
    fx.storage.delete_messages(&[old.id]).unwrap();
    let new = fx.storage.seed_message(folder, 2, "New", 11);
    let error = engine
        .execute(Command::RemoveAccountChecked { id, expected })
        .unwrap_err();
    assert!(matches!(error, Error::AccountRemovalChanged));
    assert!(fx.storage.message_location(new.id).unwrap().is_some());
}
