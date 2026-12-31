//! What every storage does when an account goes and its id is given out
//! again. The tests of the SQLite implementation include this file, so that
//! the in-memory one, which the engine's tests run on, cannot drift from it.
//! The module above names the engine and makes the storage.

use fluxmail_proto::{
    AccountId, CalendarEvent, CalendarEventId, CalendarKind, EmailAddress, EventStatus, EventTime,
    EventZone, KeywordHue, MailboxRole, MessageId, NewAccount, ReplyReminder, Search,
    SearchCriteria, SearchScope,
};

use super::empty_storage;
use super::engine::{MailboxRecord, NewMessage, Storage, ThreadLinks};

fn account(storage: &mut impl Storage, address: &str) -> AccountId {
    storage
        .insert_account(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .id
}

/// The same message in a new inbox of the account.
fn mail(storage: &mut impl Storage, account: AccountId) -> MessageId {
    let inbox = storage
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    let message = NewMessage {
        uid: 1,
        date: 1_000,
        links: ThreadLinks {
            message_id: Some("a@x".to_owned()),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    };
    storage.insert_messages(inbox, vec![message]).unwrap().added[0].id
}

/// An event in a new invitation calendar of the account.
fn invited(storage: &mut impl Storage, account: AccountId) -> CalendarEventId {
    let calendar = storage
        .insert_calendar(
            "Invitations",
            KeywordHue::Blue,
            CalendarKind::Invitations,
            Some(account),
            true,
        )
        .unwrap();
    let at = EventTime {
        seconds: 1_000,
        zone: EventZone::Utc,
        all_day: false,
    };
    storage
        .insert_calendar_event(&CalendarEvent {
            schedule: None,
            transparent: false,
            id: CalendarEventId::new(0),
            calendar: calendar.id,
            uid: "meet@example.org".to_owned(),
            summary: "Meet".to_owned(),
            description: None,
            location: None,
            start: at.clone(),
            end: at,
            recurrence: None,
            exdates: Vec::new(),
            overrides: Vec::new(),
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            reminders: Vec::new(),
            message: None,
            created: 10,
            updated: 10,
        })
        .unwrap()
        .id
}

#[test]
fn an_account_given_a_deleted_ones_id_inherits_none_of_its_state() {
    let mut storage = empty_storage();
    let ada = account(&mut storage, "ada@example.com");
    let bob = account(&mut storage, "bob@example.com");
    for (name, scope) in [
        ("ada", SearchScope::Account(ada)),
        ("bob", SearchScope::Account(bob)),
        ("inboxes", SearchScope::Role(MailboxRole::Inbox)),
    ] {
        let search = Search {
            scope,
            criteria: SearchCriteria::default(),
            remote: false,
            limit: 30,
            cursor: None,
        };
        storage.insert_saved_search(name, &search).unwrap();
    }
    let message = mail(&mut storage, bob);
    storage.set_receipt_answered(message, true).unwrap();
    storage
        .put_reply_reminder(&ReplyReminder {
            message,
            account: bob,
            due: 10,
            fired: false,
        })
        .unwrap();
    storage.set_contact_scan_cursor(bob, message).unwrap();
    assert!(storage.set_autocrypt_prefer_encrypt(bob, true).unwrap());
    let event = invited(&mut storage, bob);
    storage
        .record_calendar_reminder(event, 1_000, 10, 900)
        .unwrap();

    assert!(storage.delete_account(bob).unwrap());

    let carol = account(&mut storage, "carol@example.com");
    assert_eq!(carol, bob, "the id is given out again");
    let searches: Vec<String> = storage
        .saved_searches()
        .unwrap()
        .into_iter()
        .map(|saved| saved.name)
        .collect();
    assert_eq!(searches, ["ada", "inboxes"]);
    let again = mail(&mut storage, carol);
    assert!(!storage.receipt_answered(again).unwrap());
    assert!(storage.reply_reminders().unwrap().is_empty());
    assert_eq!(
        storage.contact_scan_cursor(carol).unwrap(),
        MessageId::new(0)
    );
    assert!(!storage.autocrypt_prefer_encrypt(carol).unwrap());
    let fresh = invited(&mut storage, carol);
    assert_eq!(fresh, event, "the event's id is given out again");
    assert_eq!(storage.calendars().unwrap().len(), 1);
    assert!(!storage.calendar_reminder_fired(fresh, 1_000, 10).unwrap());
}
