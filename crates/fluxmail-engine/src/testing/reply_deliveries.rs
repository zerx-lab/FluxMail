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

fn partner(db: &mut impl Storage) -> AccountId {
    db.insert_account(&NewAccount {
        display_name: "Partner".into(),
        address: EmailAddress::parse("partner@example.org").unwrap(),
    })
    .unwrap()
    .id
}

#[test]
fn only_accepted_local_cross_account_replies_survive_queue_removal() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let sender = partner(&mut db);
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

#[test]
fn archiving_into_an_existing_label_keeps_accepted_replies_on_both_copies() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let sender = partner(&mut db);
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let all = folder(&mut db, owner, MailboxRole::All);
    let mail = NewMessage {
        remote_id: Some("ticket".into()),
        ..mail(1, "case", &[])
    };
    let original = insert(&mut db, inbox, mail.clone());
    let archive = insert(&mut db, all, mail);
    let first = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
    let second = db.enqueue_outbox(reply(sender, archive)).unwrap().item.id;
    for id in [second, first] {
        assert!(db.finish_outbox(id, MergeStatus::Sent).unwrap());
    }
    assert_eq!(db.sent_elsewhere(archive).unwrap(), [second]);
    assert_eq!(
        db.move_messages(&[original], all, true).unwrap().dropped,
        [original]
    );
    assert!(db.sent_elsewhere(original).unwrap().is_empty());
    assert_eq!(db.sent_elsewhere(archive).unwrap(), [first, second]);
    db.delete_account(sender).unwrap();
    assert!(db.sent_elsewhere(archive).unwrap().is_empty());
}

#[test]
fn remote_archiving_preserves_pending_and_confirmed_replies_on_the_surviving_label() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let sender = partner(&mut db);
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let extra = folder(&mut db, owner, MailboxRole::Archive);
    let all = folder(&mut db, owner, MailboxRole::All);
    let other = folder(&mut db, sender, MailboxRole::Inbox);
    let mail = NewMessage {
        email_id: Some("stable".into()),
        ..mail(1, "case", &[])
    };
    let wrong = insert(&mut db, other, mail.clone());
    let original = insert(&mut db, inbox, mail.clone());
    let removed = insert(&mut db, extra, mail.clone());
    let held = insert(&mut db, all, mail);
    let pending = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
    let sent = db.enqueue_outbox(reply(sender, removed)).unwrap().item.id;
    assert!(db.finish_outbox(sent, MergeStatus::Sent).unwrap());
    let changed = db
        .remove_synced_copies(&[original, removed, original])
        .unwrap();
    assert_eq!(
        db.outbox_entry(pending).unwrap().unwrap().reply_of,
        Some(held)
    );
    assert_eq!(db.sent_elsewhere(held).unwrap(), [sent]);
    assert_eq!(ids(&changed), [held]);
    assert!(db.finish_outbox(pending, MergeStatus::Sent).unwrap());
    assert_eq!(db.sent_elsewhere(held).unwrap(), [pending, sent]);
    for id in [original, removed, wrong] {
        assert!(db.sent_elsewhere(id).unwrap().is_empty());
    }
}

#[test]
fn an_occupied_uid_or_the_same_message_id_cannot_inherit_reply_evidence() {
    for (old, new, object) in [
        (None, None, None),
        (Some("one"), Some("two"), Some("stable")),
        (None, Some("two"), Some("stable")),
        (Some(""), Some(""), None),
    ] {
        let mut db = empty_storage();
        let owner = account(&mut db);
        let sender = partner(&mut db);
        let inbox = folder(&mut db, owner, MailboxRole::Inbox);
        let all = folder(&mut db, owner, MailboxRole::All);
        let letter = |uid, remote: Option<&str>| NewMessage {
            remote_id: remote.map(str::to_owned),
            email_id: object.map(str::to_owned),
            ..mail(uid, "ticket", &[])
        };
        let original = insert(&mut db, inbox, letter(1, old));
        let held = insert(&mut db, all, letter(7, new));
        let accepted = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
        let pending = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
        assert!(db.finish_outbox(accepted, MergeStatus::Sent).unwrap());
        let done = db
            .relocate_messages(&[Relocation {
                id: original,
                mailbox: all,
                uid: Some(7),
                remote_id: new.map(str::to_owned),
            }])
            .unwrap();
        assert_eq!(done.dropped, [original]);
        assert_ne!(
            db.outbox_entry(pending).unwrap().unwrap().reply_of,
            Some(held)
        );
        assert!(db.finish_outbox(pending, MergeStatus::Sent).unwrap());
        for id in [original, held] {
            assert!(db.sent_elsewhere(id).unwrap().is_empty());
        }
    }
}

#[test]
fn a_real_delete_or_last_local_label_lost_never_moves_a_reply_to_another_account() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let sender = partner(&mut db);
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let all = folder(&mut db, owner, MailboxRole::All);
    let other = folder(&mut db, sender, MailboxRole::Inbox);
    let mail = NewMessage {
        remote_id: Some("stable".into()),
        ..mail(1, "case", &[])
    };
    let original = insert(&mut db, inbox, mail.clone());
    let held = insert(&mut db, all, mail.clone());
    let wrong = insert(&mut db, other, mail);
    let sent = db.enqueue_outbox(reply(sender, original)).unwrap().item.id;
    assert!(db.finish_outbox(sent, MergeStatus::Sent).unwrap());
    db.delete_messages(&[original]).unwrap();
    assert!(db.sent_elsewhere(held).unwrap().is_empty());
    let sent = db.enqueue_outbox(reply(sender, held)).unwrap().item.id;
    assert!(db.finish_outbox(sent, MergeStatus::Sent).unwrap());
    assert!(db.remove_synced_copies(&[held]).unwrap().is_empty());
    for id in [original, held, wrong] {
        assert!(db.sent_elsewhere(id).unwrap().is_empty());
    }
}
