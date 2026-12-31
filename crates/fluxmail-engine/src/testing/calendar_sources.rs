//! Invitation sources belong to the original server copy. They can return
//! at different times, independently of tags and follow-up records.

use super::*;
use fluxmail_proto::{
    Auth, CalendarEvent, CalendarEventId, CalendarKind, EventOverride, EventStatus, EventTime,
    EventZone, JmapSettings, KeywordHue, MailTask, MessageRecord, ServerSettings, TaskStatus,
};

fn switch(db: &mut impl Storage, who: AccountId, name: &str) {
    let settings = ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.org/jmap".to_owned(),
        username: "ada".to_owned(),
        auth: Auth::Password,
        account_id: Some(name.to_owned()),
    });
    db.switch_mailbox(who, &settings, &[]).unwrap().unwrap();
    db.set_opened_mailbox(who, name).unwrap();
}

/// Deliberately identical Message-ID, subject, sender and date.
fn item(uid: Uid, remote: &str) -> NewMessage {
    NewMessage {
        remote_id: Some(remote.to_owned()),
        ..mail(uid, "review", &[])
    }
}

fn series(
    db: &mut impl Storage,
    who: AccountId,
    main: MessageId,
    separate: MessageId,
) -> CalendarEvent {
    let calendar = db
        .insert_calendar(
            "Work",
            KeywordHue::Blue,
            CalendarKind::Invitations,
            Some(who),
            true,
        )
        .unwrap();
    let at = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let exception = |day: i64, message| EventOverride {
        transparent: None,
        recurrence_id: at(3600 + 86_400 * day),
        start: Some(at(7200 + 86_400 * day)),
        end: None,
        summary: Some(format!("Weekday {day}")),
        location: Some("Room 2".to_owned()),
        description: None,
        reminders: None,
        cancelled: false,
        attendees: Vec::new(),
        replace_attendees: false,
        inherit_answers: false,
        invited_addresses: Vec::new(),
        message,
    };
    db.insert_calendar_event(&CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: calendar.id,
        uid: "daily@example.org".to_owned(),
        summary: "Review".to_owned(),
        description: None,
        location: None,
        start: at(3600),
        end: at(5400),
        recurrence: Some("FREQ=DAILY;COUNT=4".to_owned()),
        exdates: Vec::new(),
        overrides: vec![
            exception(1, Some(main)),
            exception(2, Some(separate)),
            exception(3, None),
        ],
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: Vec::new(),
        reminders: Vec::new(),
        message: Some(main),
        created: 23,
        updated: 42,
    })
    .unwrap()
}

#[test]
fn calendar_sources_return_per_mailbox_folder_and_version_without_touching_follow_ups() {
    let mut db = empty_storage();
    let who = account(&mut db);
    assert_eq!(db.opened_mailbox(who).unwrap(), None);
    db.set_opened_mailbox(who, "personal").unwrap();
    assert_eq!(db.opened_mailbox(who).unwrap().as_deref(), Some("personal"));
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let main = insert(&mut db, inbox, item(1, "master"));
    let separate = insert(&mut db, inbox, item(2, "update"));
    let mut expected = series(&mut db, who, main, separate);
    let saved = MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Open,
            note: "Private agenda".to_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    db.set_message_record(separate, &saved).unwrap();
    switch(&mut db, who, "team");
    assert_eq!(db.opened_mailbox(who).unwrap().as_deref(), Some("team"));
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    insert(&mut db, inbox, item(1, "master"));
    assert!(!db.restore_calendar_sources(who).unwrap());
    assert!(db.calendar_event(expected.id).unwrap().is_none());

    switch(&mut db, who, "personal");
    let archive = folder(&mut db, who, MailboxRole::Archive);
    insert(&mut db, archive, item(1, "master"));
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    insert(&mut db, inbox, item(1, "resend"));
    assert!(!db.restore_calendar_sources(who).unwrap());
    assert_eq!(
        db.calendar_event(expected.id).unwrap().as_ref(),
        Some(&expected)
    );
    let first = insert(&mut db, inbox, item(2, "master"));
    assert!(db.restore_calendar_sources(who).unwrap());
    expected.message = Some(first);
    let [embedded, _, _] = expected.overrides.as_mut_slice() else {
        panic!("expected the embedded and detached changes");
    };
    embedded.message = Some(first);
    assert_eq!(
        db.calendar_event(expected.id).unwrap().as_ref(),
        Some(&expected)
    );

    // Switch again while the separate update has yet to return.
    switch(&mut db, who, "team");
    switch(&mut db, who, "personal");
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let master = insert(&mut db, inbox, item(1, "master"));
    let moved = insert(&mut db, inbox, item(2, "update"));
    let mut current = saved.clone();
    current.task.as_mut().unwrap().note = "New agenda".to_owned();
    db.set_message_record(moved, &current).unwrap();
    db.restore_parked(who).unwrap();
    let merged = db.message_record(moved).unwrap().unwrap();
    assert_eq!(merged.task, current.task);
    assert_eq!(merged.other_tasks, [saved.task.unwrap()]);
    assert!(db.restore_calendar_sources(who).unwrap());
    expected.message = Some(master);
    let [embedded, detached, _] = expected.overrides.as_mut_slice() else {
        panic!("expected the embedded and detached changes");
    };
    embedded.message = Some(master);
    detached.message = Some(moved);
    assert_eq!(
        db.calendar_event(expected.id).unwrap().as_ref(),
        Some(&expected)
    );
    assert_eq!(db.message_record(moved).unwrap(), Some(merged));
    assert!(!db.restore_calendar_sources(who).unwrap());
}

#[test]
fn invitations_follow_the_copy_that_stays_when_their_mail_is_dropped() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let main = insert(&mut db, inbox, item(1, "master"));
    // Only an occurrence names this one.
    let separate = insert(&mut db, inbox, item(2, "update"));
    let mut expected = series(&mut db, who, main, separate);
    let main_copy = insert(&mut db, all, item(1, "master"));
    let separate_copy = insert(&mut db, all, item(2, "update"));
    db.remove_synced_copies(&[separate]).unwrap();
    assert!(db.move_messages(&[main], all, false).unwrap().relinked);
    expected.message = Some(main_copy);
    expected.overrides[0].message = Some(main_copy);
    expected.overrides[1].message = Some(separate_copy);
    assert_eq!(db.calendar_event(expected.id).unwrap(), Some(expected));
}

#[test]
fn calendar_sources_never_guess_from_headers_or_replace_a_newer_invitation() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "personal").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let main = insert(&mut db, inbox, item(1, "master"));
    let separate = insert(&mut db, inbox, item(2, "update"));
    let mut expected = series(&mut db, who, main, separate);
    switch(&mut db, who, "team");
    switch(&mut db, who, "personal");
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mut wrong_id = item(1, "master");
    wrong_id.links.message_id = Some("different@example.org".to_owned());
    let wrong_id = insert(&mut db, inbox, wrong_id);
    let mut wrong_sender = item(2, "update");
    wrong_sender.from = None;
    let wrong_sender = insert(&mut db, inbox, wrong_sender);
    assert!(!db.restore_calendar_sources(who).unwrap());
    // A remote ID is unique within its folder. Let the bad copies leave
    // before reusing the same IDs for the next sync.
    db.delete_messages(&[wrong_id, wrong_sender]).unwrap();
    let mut wrong_date = item(3, "master");
    wrong_date.date += 300;
    let wrong_date = insert(&mut db, inbox, wrong_date);
    assert!(!db.restore_calendar_sources(who).unwrap());
    db.delete_messages(&[wrong_date]).unwrap();
    assert_eq!(
        db.calendar_event(expected.id).unwrap().as_ref(),
        Some(&expected)
    );

    let latest = insert(&mut db, inbox, item(4, "newer"));
    expected.message = Some(latest);
    let [_, detached, _] = expected.overrides.as_mut_slice() else {
        panic!("expected the detached change");
    };
    detached.message = Some(latest);
    assert!(db.update_calendar_event(&expected).unwrap());
    let main = insert(&mut db, inbox, item(5, "master"));
    insert(&mut db, inbox, item(6, "update"));
    assert!(db.restore_calendar_sources(who).unwrap());
    let [embedded, _, _] = expected.overrides.as_mut_slice() else {
        panic!("expected the embedded change");
    };
    embedded.message = Some(main);
    assert_eq!(db.calendar_event(expected.id).unwrap(), Some(expected));
    assert!(!db.restore_calendar_sources(who).unwrap());
}
