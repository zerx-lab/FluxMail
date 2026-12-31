//! One login can receive the same team announcement in two mailboxes.
//! Neither identical headers nor a reused server ID make their marks shared.

use super::*;
use fluxmail_proto::{Auth, JmapSettings, MailTask, MessageRecord, ServerSettings};

fn switch(db: &mut impl Storage, who: AccountId, opened: &str) -> MailboxId {
    let settings = ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.org/.well-known/jmap".to_owned(),
        username: "ada".to_owned(),
        auth: Auth::Password,
        account_id: Some(opened.to_owned()),
    });
    db.switch_mailbox(who, &settings, &[]).unwrap().unwrap();
    db.set_opened_mailbox(who, opened).unwrap();
    folder(db, who, MailboxRole::Inbox)
}

fn announcement(remote: &str) -> NewMessage {
    NewMessage {
        remote_id: Some(remote.to_owned()),
        ..mail(1, "announcement", &[])
    }
}

fn mark(db: &mut impl Storage, id: MessageId, value: bool) {
    db.set_pinned(&[id], value).unwrap();
    db.set_aside(&[id], value).unwrap();
    mute(db, id, value);
    db.set_screening(
        &[id],
        if value {
            Screening::Held
        } else {
            Screening::Clear
        },
    )
    .unwrap();
}

fn assert_marks(db: &impl Storage, id: MessageId, value: bool) {
    let summary = row(db, id);
    assert_eq!(
        (summary.pinned, summary.set_aside, summary.muted),
        (value, value, value)
    );
    assert_eq!(
        summary.screening,
        if value {
            Screening::Held
        } else {
            Screening::Clear
        }
    );
}

#[test]
fn a_deleted_copy_leaves_marks_only_for_the_opened_mailbox_that_lost_it() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "A").unwrap();
    let a = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, a, announcement("m1"));
    mark(&mut db, first, true);
    // A regular sync removal already left a kept mark before the switch.
    db.delete_messages(&[first]).unwrap();
    let b = switch(&mut db, who, "B");
    let other = insert(&mut db, b, announcement("m1"));
    assert_marks(&db, other, false);
    assert!(
        db.reclaim_marks(b, &["announcement@x".into()])
            .unwrap()
            .is_empty()
    );
    mark(&mut db, other, false);
    let a = switch(&mut db, who, "A");
    let back = insert(&mut db, a, announcement("m1"));
    assert_marks(&db, back, true);
}

#[test]
fn live_announcement_marks_and_mutes_follow_only_their_original_delegated_mailbox() {
    for remote in ["m1", "different"] {
        let mut db = empty_storage();
        let who = account(&mut db);
        db.set_opened_mailbox(who, "A").unwrap();
        let a = folder(&mut db, who, MailboxRole::Inbox);
        let first = insert(&mut db, a, announcement("m1"));
        mark(&mut db, first, true);
        let b = switch(&mut db, who, "B");
        let other = insert(&mut db, b, announcement(remote));
        assert!(db.restore_parked(who).unwrap().is_empty());
        assert_marks(&db, other, false);
        mark(&mut db, other, false);
        db.set_pinned(&[other], true).unwrap();

        let a = switch(&mut db, who, "A");
        let back = insert(&mut db, a, announcement("m1"));
        let reply = insert(&mut db, a, mail(2, "decision", &["announcement"]));
        db.restore_parked(who).unwrap();
        assert_marks(&db, back, true);
        assert!(row(&db, reply).muted);
        assert!(db.restore_parked(who).unwrap().is_empty());

        let b = switch(&mut db, who, "B");
        let back = insert(&mut db, b, announcement(remote));
        db.restore_parked(who).unwrap();
        let other = row(&db, back);
        assert!(other.pinned && !other.set_aside && !other.muted);
        assert_eq!(other.screening, Screening::Clear);
    }
}

#[test]
fn a_server_id_alone_can_bring_back_an_aside_without_a_note_or_message_id() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "A").unwrap();
    let a = folder(&mut db, who, MailboxRole::Inbox);
    let mut message = announcement("only-id");
    message.links.message_id = None;
    let first = insert(&mut db, a, message.clone());
    db.set_aside(&[first], true).unwrap();
    let b = switch(&mut db, who, "B");
    let other = insert(&mut db, b, message.clone());
    db.restore_parked(who).unwrap();
    assert!(!row(&db, other).set_aside);
    let account = db.account(who).unwrap().unwrap();
    let (impact, _) = db.account_removal_data(&account).unwrap();
    assert!(impact.has_annotations);
    let a = switch(&mut db, who, "A");
    let back = insert(&mut db, a, message);
    let changed = db.restore_parked(who).unwrap();
    assert_eq!(ids(&changed), [back]);
    assert!(row(&db, back).set_aside);
    db.set_aside(&[back], false).unwrap();
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert!(!row(&db, back).set_aside);
    let account = db.account(who).unwrap().unwrap();
    let (impact, _) = db.account_removal_data(&account).unwrap();
    assert!(!impact.has_annotations);
}

#[test]
fn a_dropped_record_stays_with_the_delegated_mailbox_that_lost_the_message() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "A").unwrap();
    let a = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, a, announcement("m1"));
    let record = MessageRecord {
        task: Some(MailTask {
            note: "Ours".to_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    db.set_message_record(first, &record).unwrap();
    db.remove_synced_copies(&[first]).unwrap();
    let b = switch(&mut db, who, "B");
    let other = insert(&mut db, b, announcement("m1"));
    assert_eq!(db.message_record(other).unwrap(), Some(Default::default()));
    let a = switch(&mut db, who, "A");
    let back = insert(&mut db, a, announcement("m1"));
    assert_eq!(db.message_record(back).unwrap(), Some(record.clone()));

    // A switch parks the record: the folders it drops keep no second one,
    // which a resend with the same headers could take.
    switch(&mut db, who, "B");
    let a = switch(&mut db, who, "A");
    let resend = insert(&mut db, a, announcement("m2"));
    assert_eq!(db.message_record(resend).unwrap(), Some(Default::default()));
    let back = insert(&mut db, a, announcement("m1"));
    db.restore_parked(who).unwrap();
    assert_eq!(db.message_record(back).unwrap(), Some(record));
}

#[test]
fn a_resend_with_the_same_headers_cannot_take_the_originals_parked_marks() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "A").unwrap();
    let a = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, a, announcement("m1"));
    db.set_aside(&[first], true).unwrap();
    switch(&mut db, who, "B");
    let a = switch(&mut db, who, "A");
    let resend = insert(&mut db, a, announcement("m2"));
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert!(!row(&db, resend).set_aside);
    let mut original = announcement("m1");
    original.uid = 2;
    let back = insert(&mut db, a, original);
    db.set_pinned(&[back], true).unwrap();
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [back]);
    let returned = row(&db, back);
    assert!(returned.pinned && returned.set_aside);
    assert!(!row(&db, resend).set_aside);
}

#[test]
fn accepting_a_sender_also_releases_screening_while_the_mailbox_is_closed() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "A").unwrap();
    let a = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, a, announcement("m1"));
    db.set_screening(&[first], Screening::Held).unwrap();
    db.set_aside(&[first], true).unwrap();
    switch(&mut db, who, "B");
    db.rescreen(Screening::Held, Screening::Clear, Some(&[EVE.to_owned()]))
        .unwrap();
    let a = switch(&mut db, who, "A");
    let back = insert(&mut db, a, announcement("m1"));
    db.restore_parked(who).unwrap();
    assert!(row(&db, back).set_aside);
    assert_eq!(row(&db, back).screening, Screening::Clear);
}
