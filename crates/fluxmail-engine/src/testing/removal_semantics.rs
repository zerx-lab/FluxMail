//! The confirmation must describe the same deletion boundary on either store.

use super::super::engine::{ContactLink, ContactState, StoredContact};
use super::*;
use fluxmail_proto::{
    AccountRemovalData, Auth, CalendarEvent, CalendarEventId, CalendarKind, Contact, ContactFields,
    ContactId, ContactSource, Endpoint, EventStatus, EventTime, EventZone, Expense, ExpenseStatus,
    JmapSettings, KeywordHue, MailTask, MessageFlags, MessageRecord, Pop3Retention, Pop3Settings,
    ReplyReminder, Security, ServerSettings, TaskStatus,
};

#[test]
fn removal_counts_pop_downloads_separately_from_local_folders_and_pending_copies() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let address = db.account(who).unwrap().unwrap();
    assert_eq!(
        db.account_removal_data(&address).unwrap(),
        (AccountRemovalData::default(), None)
    );
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let saved = db
        .create_local_mailbox(who, vec!["Saved".into()], MailboxRole::Other)
        .unwrap();
    let received = insert(&mut db, inbox, mail(1, "Received", &[]));
    db.set_message_body(received, vec![1], "Preview".into())
        .unwrap();
    insert(&mut db, inbox, mail(2, "Headers", &[]));
    insert(&mut db, saved.mailbox.id, mail(1, "Private", &[]));
    let one = db.account_removal_data(&address).unwrap().0;
    assert_eq!(
        (one.folders, one.folder_messages, one.pop3_originals),
        (1, 1, 0)
    );
    let endpoint = |port| Endpoint {
        host: "mail.example.org".into(),
        port,
        security: Security::Tls,
    };
    for retention in [Pop3Retention::Keep, Pop3Retention::DeleteAfterDownload] {
        let settings = ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint(995),
            outgoing: endpoint(465),
            username: "ada".into(),
            auth: Auth::Password,
            retention,
            sieve: None,
        });
        let (pop, _) = db.set_account_settings(who, &settings).unwrap().unwrap();
        let covered = db.account_removal_data(&pop).unwrap().0;
        assert_eq!(covered.pop3_originals, 1);
        assert_eq!(covered.folder_messages, 1);
    }
    db.set_flags(
        &[(
            received,
            MessageFlags {
                flagged: true,
                ..Default::default()
            },
        )],
        true,
    )
    .unwrap();
    let mut incoming = mail(1, "Import", &[]);
    incoming.pending = true;
    let pending = insert(&mut db, archive, incoming);
    let (data, newest) = db
        .account_removal_data(&db.account(who).unwrap().unwrap())
        .unwrap();
    assert_eq!((data.pending_messages, data.edited_messages), (1, 1));
    assert_eq!(newest, Some(pending));
}

#[test]
fn removal_includes_parked_reminders_and_each_preserved_record_version_once() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let held = insert(&mut db, inbox, mail(1, "Shared", &[]));
    let task = |note: &str| MailTask {
        status: TaskStatus::Open,
        note: note.into(),
        due: None,
        remind_at: None,
        ..Default::default()
    };
    let expense = |number: &str| Expense {
        number: number.into(),
        note: String::new(),
        hundredths: None,
        currency: "USD".into(),
        status: ExpenseStatus::Pending,
        ..Expense::default()
    };
    db.set_message_record(
        held,
        &MessageRecord {
            task: Some(task("Original")),
            expense: Some(expense("First")),
            other_tasks: vec![task("Other")],
            other_expenses: vec![expense("Second"), expense("Third")],
        },
    )
    .unwrap();
    db.set_snoozed(&[held], Some(6000)).unwrap();
    db.put_reply_reminder(&ReplyReminder {
        account: who,
        message: held,
        due: 6600,
        fired: false,
    })
    .unwrap();
    db.record_unsubscribe(held, 3500).unwrap();
    let check = |db: &dyn Storage| {
        let (local, _) = db
            .account_removal_data(&db.account(who).unwrap().unwrap())
            .unwrap();
        assert_eq!((local.tasks, local.expenses, local.reminders), (2, 3, 2));
        assert!(local.has_annotations);
    };
    check(&db);
    let replacement = ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.org/session".into(),
        username: "ada".into(),
        auth: Auth::Password,
        account_id: Some("shared".into()),
    });
    db.switch_mailbox(who, &replacement, &[]).unwrap().unwrap();
    check(&db);
}

#[test]
fn removal_excludes_personal_cards_and_local_calendars_and_counts_pending_deletions() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            address: EmailAddress::parse("other@example.org").unwrap(),
            display_name: String::new(),
        })
        .unwrap();
    let card = |owner: Option<AccountId>, uid: &str, state| StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name: uid.into(),
                ..Default::default()
            },
            uid: uid.into(),
            collected: false,
            uses: 0,
            last_used: None,
            source: owner.map(|account| ContactSource {
                account,
                addressbook: "People".into(),
            }),
        },
        link: owner.map(|_| ContactLink {
            book: "/people/".into(),
            href: format!("/people/{uid}"),
            etag: None,
        }),
        vcard: None,
        members: None,
        state,
    };
    let local_card = db
        .insert_contact(&card(None, "device", ContactState::Clean))
        .unwrap();
    let other_card = db
        .insert_contact(&card(Some(other.id), "other", ContactState::Created))
        .unwrap();
    for (name, state) in [
        ("saved", ContactState::Clean),
        ("new", ContactState::Created),
        ("edited", ContactState::Modified),
        ("gone", ContactState::Deleted),
    ] {
        db.insert_contact(&card(Some(who), name, state)).unwrap();
    }
    for (kind, owner) in [
        (CalendarKind::Local, None),
        (CalendarKind::Invitations, Some(who)),
        (CalendarKind::Invitations, Some(other.id)),
    ] {
        meeting(&mut db, kind, owner);
    }
    let data = db
        .account_removal_data(&db.account(who).unwrap().unwrap())
        .unwrap()
        .0;
    assert_eq!((data.contacts, data.contact_changes), (3, 3));
    assert_eq!((data.invitation_calendars, data.invitations), (1, 1));
    assert!(db.delete_account(who).unwrap());
    assert!(db.contact(local_card).unwrap().is_some());
    assert!(db.contact(other_card).unwrap().is_some());
    assert_eq!(db.calendars().unwrap().len(), 2);
    assert_eq!(db.calendar_events(0, 4000).unwrap().len(), 2);
}

fn meeting(db: &mut impl Storage, kind: CalendarKind, owner: Option<AccountId>) -> CalendarEvent {
    let time = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    let calendar = db
        .insert_calendar("Meetings", KeywordHue::Blue, kind, owner, false)
        .unwrap();
    db.insert_calendar_event(&CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: calendar.id,
        uid: "team".into(),
        summary: "Meeting".into(),
        description: None,
        location: None,
        start: time(3000),
        end: time(3600),
        recurrence: Some("FREQ=WEEKLY".into()),
        exdates: vec![],
        overrides: vec![],
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: vec![],
        reminders: vec![],
        message: None,
        created: 1,
        updated: 2,
    })
    .unwrap()
}

#[test]
fn removal_counts_the_active_and_parked_invitation_calendars_once_each() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let address = db.account(who).unwrap().unwrap();
    db.set_opened_mailbox(who, "personal").unwrap();
    let private = meeting(&mut db, CalendarKind::Invitations, Some(who));
    assert!(db.set_opened_mailbox(who, "team").unwrap());
    let shared = meeting(&mut db, CalendarKind::Invitations, Some(who));
    assert_eq!(private.uid, shared.uid);
    assert_ne!(private.calendar, shared.calendar);
    let local = meeting(&mut db, CalendarKind::Local, None);
    for (name, open, closed) in [
        ("team", &shared, &private),
        ("personal", &private, &shared),
        ("team", &shared, &private),
    ] {
        db.set_opened_mailbox(who, name).unwrap();
        assert_eq!(db.calendar_event(open.id).unwrap().as_ref(), Some(open));
        assert!(db.calendar_event(closed.id).unwrap().is_none());
        let data = db.account_removal_data(&address).unwrap().0;
        assert_eq!((data.invitation_calendars, data.invitations), (2, 2));
    }
    assert!(db.delete_account(who).unwrap());
    assert_eq!(db.calendar_events(0, 4000).unwrap(), [local]);
}
