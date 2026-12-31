//! A DSN or MDN must not annotate another mailbox's local mailing journal.
use super::super::engine::{Envelope, NewMerge, NewOutbox, OutboxPhase};
use super::*;
use fluxmail_proto::{
    Auth, ComposeId, IdentityId, JmapSettings, MergeStatus, OutboxKind, ServerSettings,
};

fn sent(db: &mut impl Storage, who: AccountId, key: String) {
    let mail = NewOutbox {
        compose: ComposeId(1),
        account: who,
        kind: OutboxKind::Send,
        raw: b"Subject: Details\r\n\r\nbody\r\n".to_vec(),
        envelope: Envelope::new("ada@example.com", vec![EVE.to_owned()]),
        subject: "Details".into(),
        to: vec![Correspondent {
            name: None,
            address: EVE.to_owned(),
        }],
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at: 1000,
        phase: OutboxPhase::Ready,
        schedule: None,
    };
    let merge = NewMerge {
        first: None,
        mailbox: key,
        sender: "ada@example.com".into(),
        identity: IdentityId::new(1),
        message_id: "one@example.org".into(),
    };
    let id = db
        .enqueue_recorded(mail, vec![], None, None, None, Some(merge))
        .unwrap()
        .item
        .id;
    db.finish_outbox(id, MergeStatus::Sent).unwrap();
}

fn received(db: &impl Storage, who: AccountId, key: &str) -> bool {
    db.merge_history(who, key, None)
        .unwrap()
        .unwrap()
        .rows
        .first()
        .unwrap()
        .receipt
}

#[test]
fn default_jmap_evidence_applies_receipts_only_in_the_mailbox_that_received_them() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let settings = JmapSettings {
        session_url: "https://mail.example.org/jmap".into(),
        username: "ada".into(),
        auth: Auth::Token,
        account_id: None,
    };
    let configure = |db: &mut dyn Storage, selected: Option<&str>| {
        let mut s = settings.clone();
        s.account_id = selected.map(str::to_owned);
        db.switch_mailbox(who, &ServerSettings::Jmap(s), &[])
            .unwrap()
            .unwrap()
            .account
            .mailbox_fingerprint()
    };
    // Reuse the same Message-ID and recipient, including an old unbound
    // journal entry whose real mailbox cannot be recovered.
    let a = configure(&mut db, Some("A"));
    sent(&mut db, who, a.clone());
    let c = configure(&mut db, Some("C"));
    sent(&mut db, who, c.clone());
    let unknown = configure(&mut db, None);
    sent(&mut db, who, unknown.clone());
    let receipt = || {
        concat!(
        "Content-Type: multipart/report; boundary=x\r\n\r\n--x\r\n",
        "Content-Type: message/disposition-notification\r\n\r\n",
        "Original-Message-ID: <one@example.org>\r\nFinal-Recipient: rfc822; eve@example.org\r\n",
        "Disposition: manual-action/MDN-sent-manually; displayed\r\n\r\n--x--\r\n"
    ).as_bytes().to_vec()
    };
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, mail(1, "elsewhere", &[]));
    db.set_message_body(first, receipt(), String::new())
        .unwrap();
    assert!(!received(&db, who, &unknown));
    db.set_opened_mailbox(who, "https://mail.example.org/jmap\nsomeone-else\nA")
        .unwrap();
    let second = insert(&mut db, inbox, mail(2, "different-login", &[]));
    db.set_message_body(second, receipt(), String::new())
        .unwrap();
    assert!(!received(&db, who, &a));
    db.set_opened_mailbox(who, "https://mail.example.org/jmap\nada\nC")
        .unwrap();
    let third = insert(&mut db, inbox, mail(3, "current", &[]));
    db.set_message_body(third, receipt(), String::new())
        .unwrap();
    assert!(received(&db, who, &c));
    assert!(!received(&db, who, &a));
    configure(&mut db, Some("A"));
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    insert(
        &mut db,
        inbox,
        NewMessage {
            raw: Some(receipt()),
            ..mail(1, "back", &[])
        },
    );
    assert!(received(&db, who, &a));
    assert!(!received(&db, who, &unknown));
}
