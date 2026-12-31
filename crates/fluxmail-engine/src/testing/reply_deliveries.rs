//! Run the same cross-account delivery checks with both stores.
use super::super::engine::{Envelope, NewOutbox, OutboxPhase};
use super::*;
use fluxmail_proto::{ComposeId, MergeStatus, OutboxKind};

fn reply(sender: AccountId, original: MessageId) -> NewOutbox {
    NewOutbox {
        compose: ComposeId(7),
        account: sender,
        kind: OutboxKind::Send,
        raw: b"Subject: Re: Help\r\n\r\nOK".to_vec(),
        envelope: Envelope::new("partner@example.org", vec![EVE.to_owned()]),
        subject: "Re: Help".to_owned(),
        to: vec![],
        replaces: None,
        reply_of: Some(original),
        forward_of: None,
        receipt_for: None,
        queued_at: 1000,
        phase: OutboxPhase::Ready,
        schedule: None,
    }
}

#[test]
fn only_accepted_local_cross_account_replies_survive_queue_removal() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let sender = db
        .insert_account(&NewAccount {
            display_name: "Partner".into(),
            address: EmailAddress::parse("partner@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let original = insert(&mut db, inbox, mail(1, "ticket", &[]));
    let other = insert(&mut db, inbox, mail(2, "ticket", &[]));
    let mut draft = reply(sender, original);
    draft.kind = OutboxKind::SaveDraft;
    let mut receipt = reply(sender, original);
    receipt.receipt_for = Some(original);
    for (item, status) in [
        (reply(sender, original), MergeStatus::Canceled),
        (reply(sender, original), MergeStatus::Unknown),
        (reply(owner, original), MergeStatus::Sent),
        (draft, MergeStatus::Sent),
        (receipt, MergeStatus::Sent),
    ] {
        let id = db.enqueue_outbox(item).unwrap().item.id;
        assert!(db.finish_outbox(id, status).unwrap());
        assert!(!db.finish_outbox(id, MergeStatus::Sent).unwrap());
        assert!(db.sent_elsewhere(original).unwrap().is_empty());
    }

    let first = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
    let second = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
    for id in [second, first] {
        assert!(db.finish_outbox(id, MergeStatus::Sent).unwrap());
        assert!(!db.finish_outbox(id, MergeStatus::Sent).unwrap());
    }
    assert_eq!(db.sent_elsewhere(original).unwrap(), [first, second]);
    assert!(db.sent_elsewhere(other).unwrap().is_empty());
    let gone = db.enqueue_outbox(reply(sender, other)).unwrap().item.id;
    db.delete_messages(&[original, other]).unwrap();
    assert!(db.finish_outbox(gone, MergeStatus::Sent).unwrap());
    assert!(db.sent_elsewhere(original).unwrap().is_empty());
    assert!(db.sent_elsewhere(other).unwrap().is_empty());
    let active = insert(&mut db, inbox, mail(3, "ticket", &[]));
    let id = db.enqueue_outbox(reply(sender, active)).unwrap().item.id;
    assert!(db.finish_outbox(id, MergeStatus::Sent).unwrap());
    assert_eq!(db.sent_elsewhere(active).unwrap(), [id]);
    db.delete_account(sender).unwrap();
    assert!(db.sent_elsewhere(active).unwrap().is_empty());
}
