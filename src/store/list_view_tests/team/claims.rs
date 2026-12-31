//! Exercise delivery updates with the editor's real sender and the ordered
//! application event path. The fixture does not deliver any real message.
use super::*;
use crate::store::claims::{Line, Stage};
use fluxmail_proto::{
    Expense, Failure, FailureKind, OutboxId, OutboxItem, OutboxKind, OutboxState,
};

mod capacity;
mod month;
mod retry;
pub(super) use month::before_page;

static CHECKED: AtomicBool = AtomicBool::new(false);

pub(super) fn fixture(store: Store) {
    on_host_event("review-queue", move |_| {
        store.run_operation(async move {
            let stage = review_queue_restart(store).await;
            REVIEW_STAGE.store(
                match stage {
                    Stage::Canceled => 1,
                    Stage::Queued => 2,
                    _ => 3,
                },
                Ordering::SeqCst,
            );
        });
    });
    capacity::fixture(store);
    retry::fixture(store);
    month::fixture(store);
    on_host_event("verify-reimbursement-log", move |_| {
        store.run_operation(async move {
            verify(store).await;
            CHECKED.store(true, Ordering::SeqCst);
        });
    });
}

async fn start_batch(store: Store) -> (ComposeSender, crate::store::claims::Tracking) {
    let sender = store
        .compose_senders()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.account == ACCOUNT)
        .unwrap();
    let track = store
        .create_claim(
            ACCOUNT,
            100,
            vec![Line {
                message: MESSAGE,
                date: 90,
                invoice_count: 1,
                receipt: Expense {
                    hundredths: Some(53),
                    currency: "USD".into(),
                    number: "Test invoice".into(),
                    ..Default::default()
                },
                returned: false,
                payments: Vec::new(),
            }],
        )
        .unwrap();
    (sender, track)
}

fn queued(
    store: Store,
    track: &crate::store::claims::Tracking,
    sender: &ComposeSender,
    id: i64,
) -> OutboxItem {
    let mut draft = crate::nav::new_draft(next_compose_id(), ACCOUNT);
    draft.subject = "Local report".into();
    store.start_claim_delivery(track.clone(), &draft, sender);
    let item = OutboxItem {
        id: OutboxId::new(id),
        compose: draft.compose,
        account: ACCOUNT,
        kind: OutboxKind::Send,
        subject: draft.subject,
        to: Vec::new(),
        queued_at: 101,
        state: OutboxState::Queued,
        undo: None,
        scheduled: None,
        accepted: false,
        partial: false,
        invitation_reply: None,
        meeting_notice: None,
        undelivered: Vec::new(),
    };
    store.apply(Event::OutboxChanged(vec![item.clone()]));
    item
}

async fn verify(store: Store) {
    let (sender, track) = start_batch(store).await;
    let send = |id| queued(store, &track, &sender, id);
    let latest = || {
        store
            .claim_batches(ACCOUNT)
            .unwrap()
            .first()
            .unwrap()
            .clone()
    };
    let stage = || latest().deliveries.last().unwrap().stage;
    let positive = latest().lines.first().unwrap().clone();
    let mut zero = positive.clone();
    zero.receipt.hundredths = Some(0);
    assert!(
        store
            .create_claim(ACCOUNT, 101, vec![positive, zero])
            .is_err()
    );
    assert_eq!(store.claim_batches(ACCOUNT).unwrap().len(), 1);
    let item = send(91);
    assert!(stage() == Stage::Queued);
    assert_eq!(
        latest().deliveries.last().unwrap().from,
        sender.address.as_str()
    );
    store.apply(Event::OutboxChanged(Vec::new()));
    store.apply(Event::MessageSent {
        id: item.id,
        account: OTHER,
    });
    assert!(stage() == Stage::Queued);
    store.apply(Event::OutgoingCanceled {
        id: item.id,
        account: ACCOUNT,
    });
    assert!(stage() == Stage::Canceled);
    let mut retry = send(96);
    retry.state = OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "refused"));
    store.apply(Event::OutboxChanged(vec![retry.clone()]));
    assert!(stage() == Stage::Failed);
    retry.state = OutboxState::Failed(Failure::new(FailureKind::Unconfirmed, "answer lost"));
    store.apply(Event::OutboxChanged(vec![retry.clone()]));
    assert!(stage() == Stage::Unconfirmed);
    store.apply(Event::OutboxChanged(Vec::new()));
    assert!(stage() == Stage::Unconfirmed);
    retry.state = OutboxState::Queued;
    store.apply(Event::OutboxChanged(vec![retry.clone()]));
    retry.state = OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "retry refused"));
    store.apply(Event::OutboxChanged(vec![retry.clone()]));
    assert!(stage() == Stage::Unconfirmed);
    retry.accepted = true;
    store.apply(Event::OutboxChanged(vec![retry.clone()]));
    assert!(stage() == Stage::Accepted);
    store.apply(Event::MessageSent {
        id: retry.id,
        account: ACCOUNT,
    });
    assert!(stage() == Stage::Sent);
    let mut second = send(92);
    second.partial = true;
    store.apply(Event::OutboxChanged(vec![second.clone()]));
    assert!(stage() == Stage::Partial);
    second.partial = false;
    second.accepted = true;
    store.apply(Event::OutboxChanged(vec![second.clone()]));
    assert!(stage() == Stage::Accepted);
    store.apply(Event::AccountUpdated(mailbox("first", "Renamed")));
    store.apply(Event::MessageSent {
        id: second.id,
        account: ACCOUNT,
    });
    assert!(stage() == Stage::Sent);
    // The same local row number can be reused when switching databases.
    // A saved draft is not the send we previously verified.
    let fourth = send(94);
    let mut saved = fourth.clone();
    saved.kind = OutboxKind::SaveDraft;
    store.apply(Event::OutboxChanged(vec![saved]));
    store.apply(Event::OutgoingCanceled {
        id: fourth.id,
        account: ACCOUNT,
    });
    assert!(stage() == Stage::Queued);

    // Even within one batch the terminal event belongs to the specific
    // queued version we last saw, not the newest reuse of its row id.
    let prior = send(95);
    store.apply(Event::OutboxChanged(Vec::new()));
    let recent = send(95);
    assert_ne!(prior.compose, recent.compose);
    store.apply(Event::OutboxChanged(vec![prior]));
    store.apply(Event::MessageSent {
        id: recent.id,
        account: ACCOUNT,
    });
    let log = latest();
    assert!(log.deliveries.iter().rev().nth(1).unwrap().stage == Stage::Sent);
    assert!(stage() == Stage::Queued);
    let third = send(93);
    let mut replacement = third.clone();
    replacement.queued_at += 1;
    store.apply(Event::OutboxChanged(vec![replacement]));
    store.apply(Event::MessageSent {
        id: third.id,
        account: ACCOUNT,
    });
    assert!(stage() == Stage::Queued);
    store.apply(Event::OutboxChanged(vec![third.clone()]));
    store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    assert!(store.claim_batches(ACCOUNT).unwrap().is_empty());
    store.apply(Event::MessageSent {
        id: third.id,
        account: ACCOUNT,
    });
    store.apply(Event::AccountUpdated(mailbox("first", "Ada")));
    assert!(stage() == Stage::Queued);
    store.apply(Event::AccountRemoved { id: ACCOUNT });
    store.apply(Event::AccountAdded(mailbox("first", "Ada")));
    assert!(store.claim_batches(ACCOUNT).unwrap().is_empty());
}

#[test]
fn old_claim_stages_still_load_and_lost_answers_survive_a_restart() {
    for (stage, name) in [
        (Stage::Queued, "Queued"),
        (Stage::Failed, "Failed"),
        (Stage::Accepted, "Accepted"),
        (Stage::Partial, "Partial"),
        (Stage::Sent, "Sent"),
        (Stage::Canceled, "Canceled"),
        (Stage::Returned, "Returned"),
        (Stage::Unconfirmed, "Unconfirmed"),
    ] {
        assert!(serde_json::from_value::<Stage>(json!(name)).unwrap() == stage);
        assert_eq!(serde_json::to_value(stage).unwrap(), json!(name));
    }
}

#[test]
fn claim_log_needs_the_same_outbox_attempt_and_mailbox_before_recording_delivery() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    update(&mut app, "first", "Ada");
    CHECKED.store(false, Ordering::SeqCst);
    app.send_host_event("verify-reimbursement-log", json!(null))
        .unwrap();
    app.wait_until("verified claim delivery", GONE, |_| {
        CHECKED.load(Ordering::SeqCst)
    })
    .unwrap();
}

static REVIEW_STAGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

async fn review_queue_restart(store: Store) -> Stage {
    let (sender, track) = start_batch(store).await;
    let send = |id| queued(store, &track, &sender, id);
    let mut changed = send(92);
    changed.queued_at += 1;
    let gone = send(93);
    let other = send(94);
    let item = send(91);
    let stage = |id| {
        store
            .claim_batches(ACCOUNT)
            .unwrap()
            .first()
            .unwrap()
            .deliveries
            .iter()
            .find(|entry| entry.outbox == id)
            .unwrap()
            .stage
    };
    assert!(stage(item.id) == Stage::Queued);

    // Simulate a fresh launch using the same mailbox as a JMAP default.
    // The initial snapshot precedes Store::transfer_mailbox.
    let mut owner = mailbox("first", "Ada");
    if let Some(ServerSettings::Jmap(s)) = &mut owner.settings {
        s.account_id = None;
    }
    store.retire_senders(ACCOUNT);
    store.accounts.update(|accounts| {
        *accounts.iter_mut().find(|a| a.id == ACCOUNT).unwrap() = owner;
    });
    assert!(store.task_scope(ACCOUNT).is_none());
    store.update_outbox(vec![item.clone(), changed.clone()]);
    store.bind_primary(ACCOUNT, "first");
    assert!(stage(item.id) == Stage::Queued);
    store.apply(Event::OutboxChanged(Vec::new()));
    for id in [item.id, changed.id, gone.id] {
        store.apply(Event::OutgoingCanceled {
            id,
            account: ACCOUNT,
        });
    }
    assert!(stage(changed.id) == Stage::Queued);
    assert!(stage(gone.id) == Stage::Queued);

    // A different actual default cannot claim the previous mailbox's
    // delivery, even with an identical queue row and cancellation.
    store.retire_senders(ACCOUNT);
    store.update_outbox(vec![other.clone()]);
    store.bind_primary(ACCOUNT, "second");
    assert!(store.claim_batches(ACCOUNT).unwrap().is_empty());
    store.apply(Event::OutboxChanged(Vec::new()));
    store.apply(Event::OutgoingCanceled {
        id: other.id,
        account: ACCOUNT,
    });
    store.bind_primary(ACCOUNT, "first");
    assert!(stage(other.id) == Stage::Queued);
    stage(item.id)
}

#[test]
fn review_probe_default_mailbox_claim_when_canceled_after_binding() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    update(&mut app, "first", "Ada");
    REVIEW_STAGE.store(0, Ordering::SeqCst);
    app.send_host_event("review-queue", json!(null)).unwrap();
    app.wait_until("verified claim delivery", GONE, |_| {
        REVIEW_STAGE.load(Ordering::SeqCst) != 0
    })
    .unwrap();
    assert_eq!(
        REVIEW_STAGE.load(Ordering::SeqCst),
        1,
        "Expected Canceled (1), got Queued (2) or other (3)"
    );
}

#[test]
fn review_probe_zero_invoice() {
    let mut line = Line {
        message: MESSAGE,
        date: 1,
        invoice_count: 1,
        receipt: Expense {
            hundredths: Some(0),
            currency: "USD".into(),
            ..Default::default()
        },
        returned: false,
        payments: vec![],
    };
    assert_eq!(line.outstanding(), 0);
    assert!(line.pay(1, 2).is_err());
    assert!(line.pay(0, 2).is_err());
    assert!(
        line.completed(),
        "An accepted claim with nothing due stays unpaid forever"
    );
    line.returned = true;
    assert!(!line.needs_supplement());
    line.receipt.hundredths = None;
    assert!(!line.completed());
}
