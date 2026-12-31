use super::*;
use crate::Storage;
use crate::testing::MemoryStorage;
use fluxmail_proto::{
    Auth, EmailAddress, IdentityId, JmapSettings, KeywordHue, NewAccount, ServerSettings,
};

fn account(db: &mut MemoryStorage) -> AccountId {
    db.insert_account_with_identity(&NewAccount {
        display_name: "Ada".to_owned(),
        address: EmailAddress::parse("ada@example.org").unwrap(),
    })
    .unwrap()
    .0
    .id
}

fn switch(db: &mut MemoryStorage, id: AccountId) {
    let settings = ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.org/jmap".to_owned(),
        username: "ada".to_owned(),
        auth: Auth::Password,
        account_id: None,
    });
    db.switch_mailbox(id, &settings, &[]).unwrap().unwrap();
}

fn calendar(db: &mut MemoryStorage, id: AccountId) -> Calendar {
    db.insert_calendar(
        "Meetings",
        KeywordHue::Blue,
        CalendarKind::Invitations,
        Some(id),
        true,
    )
    .unwrap()
}

fn remember(db: &mut MemoryStorage, account: AccountId, version: u8) -> InvitationProof {
    let record = InvitationRecord {
        account,
        uid: "same@example.org".to_owned(),
        instance: String::new(),
        sequence: 0,
        cancelled: false,
        organizer: Some("ada@example.org".to_owned()),
        sent_by: None,
        sender: None,
        stamp: Some(i64::from(version)),
        response: None,
        attendees: Vec::new(),
    };
    let proof = InvitationProof {
        identity: IdentityId::new(1),
        digest: [version; 32],
        origin: None,
        revision: None,
    };
    assert!(db.put_invitation(&record).unwrap());
    assert!(db.confirm_invitation(&record, proof).unwrap());
    proof
}

#[test]
fn a_first_mailbox_name_does_not_claim_unnamed_work_from_before_a_switch() {
    let mut db = MemoryStorage::default();
    let id = account(&mut db);
    calendar(&mut db, id);
    remember(&mut db, id, 1);
    switch(&mut db, id);
    assert!(!db.set_opened_mailbox(id, "own").unwrap());
    assert!(db.calendars().unwrap().is_empty());
    assert!(db.invitation(id, "same@example.org", "").unwrap().is_none());
    assert!(
        db.invitation_proof(id, "same@example.org", "")
            .unwrap()
            .is_none()
    );
    assert_eq!(super::super::locked(&db.0).parked_calendars.len(), 1);
    assert!(db.delete_account(id).unwrap());
    assert!(super::super::locked(&db.0).parked_calendars.is_empty());
}

#[test]
fn returning_never_replaces_new_invitation_records_or_merges_organizer_proofs() {
    let mut db = MemoryStorage::default();
    let id = account(&mut db);
    assert!(!db.set_opened_mailbox(id, "A").unwrap());
    let original = calendar(&mut db, id);
    let proof = remember(&mut db, id, 1);
    assert!(db.set_opened_mailbox(id, "B").unwrap());
    assert!(db.calendars().unwrap().is_empty());
    assert!(
        db.invitation_proof(id, "same@example.org", "")
            .unwrap()
            .is_none()
    );
    switch(&mut db, id);
    let placeholder = calendar(&mut db, id);
    assert_ne!(placeholder.id, original.id);
    assert!(db.set_opened_mailbox(id, "A").unwrap());
    assert_eq!(db.calendars().unwrap(), [original]);
    assert_eq!(
        db.invitation_proof(id, "same@example.org", "").unwrap(),
        Some(proof)
    );

    switch(&mut db, id);
    let new_calendar = calendar(&mut db, id);
    let new_proof = remember(&mut db, id, 2);
    assert!(!db.set_opened_mailbox(id, "A").unwrap());
    assert_eq!(
        db.calendars().unwrap().as_slice(),
        std::slice::from_ref(&new_calendar)
    );
    assert_eq!(
        db.invitation_proof(id, "same@example.org", "").unwrap(),
        Some(new_proof)
    );
    switch(&mut db, id);
    assert!(db.set_opened_mailbox(id, "A").unwrap());
    assert_eq!(db.calendars().unwrap(), [new_calendar]);
    assert_eq!(
        db.invitation_proof(id, "same@example.org", "").unwrap(),
        Some(new_proof)
    );
    assert!(!db.set_opened_mailbox(id, "A").unwrap());
    let held = super::super::locked(&db.0);
    let [older] = held.parked_calendars.as_slice() else {
        panic!("the previous copy should remain parked");
    };
    assert!(older.opened.is_none());
    assert!(older.proofs.values().any(|saved| *saved == proof));
}
