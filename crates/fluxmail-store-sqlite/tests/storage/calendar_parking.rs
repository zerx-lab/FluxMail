//! Shared mailboxes often receive the same meeting. Preserve both sets of
//! answers and defer times across a restart, even with a matching UID.
use super::*;
use fluxmail_proto::{
    Calendar, CalendarEvent, CalendarEventId, CalendarKind, EventReminder, EventStatus, EventTime,
    EventZone,
};

fn calendar(db: &mut SqliteStorage, account: AccountId, name: &str) -> Calendar {
    db.insert_calendar(
        name,
        KeywordHue::Blue,
        CalendarKind::Invitations,
        Some(account),
        true,
    )
    .unwrap()
}

fn meeting(cal: &Calendar, summary: &str) -> CalendarEvent {
    let at = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: cal.id,
        uid: "event-1@example.org".into(),
        summary: summary.into(),
        description: Some("Private notes".into()),
        location: Some("Room 5".into()),
        start: at(2_000),
        end: at(3_000),
        recurrence: Some("FREQ=DAILY;COUNT=2".into()),
        exdates: Vec::new(),
        overrides: Vec::new(),
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: Vec::new(),
        reminders: vec![EventReminder { minutes_before: 10 }],
        message: None,
        created: 10,
        updated: 11,
    }
}

fn fire(token: &str) -> engine::CalendarReminderFire {
    engine::CalendarReminderFire {
        occurrence: 2_000,
        minutes_before: 10,
        fired_at: 1_400,
        instance_start: Some(2_000),
        notice_token: Some(token.into()),
        snoozed_until: Some(1_700),
    }
}

fn closed(db: &mut SqliteStorage, cal: &Calendar, event: &CalendarEvent, token: &str) {
    assert!(!db.calendars().unwrap().contains(cal));
    assert!(db.calendar_event(event.id).unwrap().is_none());
    assert!(
        db.calendar_event_by_uid(cal.id, &event.uid)
            .unwrap()
            .is_none()
    );
    assert!(!db.calendar_events(0, 9_000).unwrap().contains(event));
    assert!(db.calendar_reminder_by_token(token).unwrap().is_none());
    assert!(
        !db.snoozed_calendar_reminders()
            .unwrap()
            .iter()
            .any(|(id, _)| *id == event.id)
    );
    assert!(!db.calendar_reminder_fired(event.id, 2_000, 10).unwrap());
    assert!(
        !db.save_calendar_reminder(event.id, fire("replaced"), Some(token))
            .unwrap()
    );
    assert!(!db.update_calendar(cal).unwrap());
    assert!(!db.update_calendar_event(event).unwrap());
    assert!(!db.delete_calendar_event(event.id).unwrap());
    assert!(!db.delete_calendar(cal.id).unwrap());
    let mut invalid = event.clone();
    invalid.uid = "other".into();
    assert!(db.insert_calendar_event(&invalid).is_err());
}

#[test]
fn parked_invitation_ids_answers_proofs_and_reminders_follow_the_actual_mailbox() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("delegates.sqlite");
    let mut db = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let ada = db
        .insert_account(&new_account("Ada", "ada@example.org"))
        .unwrap();
    let who = ada.id;
    let personal = db
        .insert_calendar("Local", KeywordHue::Blue, CalendarKind::Local, None, true)
        .unwrap();
    let local = db
        .insert_calendar_event(&meeting(&personal, "Local event"))
        .unwrap();
    assert!(!db.set_opened_mailbox(who, "A").unwrap());
    let a = calendar(&mut db, who, "First");
    let event_a = db.insert_calendar_event(&meeting(&a, "Finance")).unwrap();
    let record = invitation_record(who, "");
    let second = invitation_record(who, "second");
    for item in [&record, &second] {
        assert!(db.put_invitation(item).unwrap());
    }
    let proof = engine::InvitationProof {
        identity: IdentityId::new(2),
        digest: [9; 32],
        origin: None,
        revision: None,
    };
    assert!(db.confirm_invitation(&record, proof).unwrap());
    assert!(
        db.save_calendar_reminder(event_a.id, fire("first"), None)
            .unwrap()
    );

    let next = settings("incoming.example.org", Security::Tls, Security::StartTls);
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    closed(&mut db, &a, &event_a, "first");
    assert!(db.invitation(who, &record.uid, "").unwrap().is_none());
    assert!(db.invitation_proof(who, &record.uid, "").unwrap().is_none());
    assert!(!db.confirm_invitation(&record, proof).unwrap());
    assert!(!db.set_opened_mailbox(who, "B").unwrap());

    let b = calendar(&mut db, who, "Second");
    let event_b = db.insert_calendar_event(&meeting(&b, "Support")).unwrap();
    let mut other = record.clone();
    other.response = Some(InvitationResponse::Declined);
    assert!(db.put_invitation(&other).unwrap());
    assert!(db.invitation_proof(who, &record.uid, "").unwrap().is_none());
    assert_ne!(event_a.id, event_b.id);
    assert!(
        db.save_calendar_reminder(event_b.id, fire("second"), None)
            .unwrap()
    );
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    drop(db);

    let mut db = SqliteStorage::open(&path).unwrap();
    // The account is online again but the server has not yet said which
    // mailbox it opened. Loading calendars meanwhile creates an empty one.
    let placeholder = calendar(&mut db, who, "Default");
    assert_eq!(
        db.calendar_events(0, 9_000).unwrap().as_slice(),
        std::slice::from_ref(&local)
    );
    assert!(db.set_opened_mailbox(who, "A").unwrap());
    assert!(!db.set_opened_mailbox(who, "A").unwrap());
    assert!(!db.calendars().unwrap().contains(&placeholder));
    closed(&mut db, &b, &event_b, "second");
    assert_eq!(
        db.calendar_event(event_a.id).unwrap().as_ref(),
        Some(&event_a)
    );
    assert_eq!(
        db.invitation(who, &record.uid, "").unwrap().as_ref(),
        Some(&record)
    );
    assert_eq!(
        db.invitation(who, &record.uid, "second").unwrap(),
        Some(second)
    );
    assert_eq!(
        db.invitation_proof(who, &record.uid, "").unwrap(),
        Some(proof)
    );
    assert_eq!(
        db.snoozed_calendar_reminders().unwrap(),
        [(event_a.id, fire("first"))]
    );
    assert_eq!(
        db.calendar_reminder_by_token("first").unwrap(),
        Some((event_a.id, fire("first")))
    );

    // The preferred id can also change on reconnect without a settings edit.
    assert!(db.set_opened_mailbox(who, "B").unwrap());
    closed(&mut db, &a, &event_a, "first");
    assert_eq!(
        db.calendar_event(event_b.id).unwrap(),
        Some(event_b.clone())
    );
    assert_eq!(db.invitation(who, &other.uid, "").unwrap(), Some(other));
    assert_eq!(
        db.snoozed_calendar_reminders().unwrap(),
        [(event_b.id, fire("second"))]
    );
    let (impact, _) = db.account_removal_data(&ada).unwrap();
    assert_eq!(impact.invitations, 2);
    assert!(db.delete_account(who).unwrap());
    assert_eq!(db.calendars().unwrap(), [personal]);
    assert_eq!(db.calendar_events(0, 9_000).unwrap(), [local]);
    assert!(db.snoozed_calendar_reminders().unwrap().is_empty());
    drop(db);
    let sql = Connection::open(&path).unwrap();
    for table in ["calendar_parking", "invitations", "calendar_reminder_fires"] {
        let n: i64 = sql
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn parked_invitations_are_never_guessed_or_merged_with_new_edits() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let who = db
        .insert_account(&new_account("Ada", "ada@example.org"))
        .unwrap()
        .id;
    let next = settings("incoming.example.org", Security::Tls, Security::StartTls);
    let old = calendar(&mut db, who, "Unknown");
    let first = db.insert_calendar_event(&meeting(&old, "No name")).unwrap();
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    assert!(!db.set_opened_mailbox(who, "A").unwrap());
    assert!(db.calendar_event(first.id).unwrap().is_none());

    let known = calendar(&mut db, who, "Known");
    let second = db.insert_calendar_event(&meeting(&known, "Known")).unwrap();
    db.switch_mailbox(who, &next, &[]).unwrap().unwrap();
    let active = calendar(&mut db, who, "Active");
    let third = db
        .insert_calendar_event(&meeting(&active, "Fresh"))
        .unwrap();
    assert!(!db.set_opened_mailbox(who, "A").unwrap());
    assert!(db.calendar_event(second.id).unwrap().is_none());
    assert_eq!(db.calendar_events(0, 9_000).unwrap(), [third]);
}
