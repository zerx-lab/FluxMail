//! What every storage does with the marks of this device when messages are
//! dropped, stored again, moved and copied. The tests of the SQLite
//! implementation include this file, so that the in-memory one, which the
//! engine's tests run on, cannot drift from it. The module above names the
//! engine and makes the storage.

use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, Correspondent, EmailAddress, MailboxId, MailboxRole, MessageId, MessageSummary,
    NewAccount, Screening,
};

use super::empty_storage;
use super::engine::{MailboxRecord, NewMessage, Relocated, Relocation, Storage, ThreadLinks, Uid};

const EVE: &str = "eve@example.org";

fn account(storage: &mut impl Storage) -> AccountId {
    storage
        .insert_account(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.com").unwrap(),
        })
        .unwrap()
        .id
}

fn folder(storage: &mut impl Storage, account: AccountId, role: MailboxRole) -> MailboxId {
    let name = format!("{role:?}");
    storage
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: name.clone(),
                path: vec![name],
                role,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id
}

/// The message `name` under `uid`; its date is the same wherever it is.
fn mail(uid: Uid, name: &str, references: &[&str]) -> NewMessage {
    NewMessage {
        uid,
        subject: name.to_owned(),
        from: Some(Correspondent {
            name: None,
            address: EVE.to_owned(),
        }),
        date: 1_000 + name.bytes().map(i64::from).sum::<i64>(),
        links: ThreadLinks {
            message_id: Some(format!("{name}@x")),
            in_reply_to: Vec::new(),
            references: references.iter().map(|id| format!("{id}@x")).collect(),
            server_thread: None,
        },
        ..NewMessage::default()
    }
}

fn insert(storage: &mut impl Storage, mailbox: MailboxId, new: NewMessage) -> MessageId {
    storage.insert_messages(mailbox, vec![new]).unwrap().added[0].id
}

fn row(storage: &impl Storage, id: MessageId) -> MessageSummary {
    storage.summaries(&[id]).unwrap().remove(0)
}

fn ids(rows: &[MessageSummary]) -> Vec<MessageId> {
    rows.iter().map(|row| row.id).collect()
}

fn mute(storage: &mut impl Storage, id: MessageId, muted: bool) {
    let thread = row(storage, id).thread;
    storage.set_muted(&[thread], muted).unwrap();
}

#[test]
fn a_copy_without_the_marks_does_not_lose_them_for_the_message() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let all = folder(&mut storage, account, MailboxRole::All);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    let copy = insert(&mut storage, all, mail(1, "a", &[]));
    storage.set_pinned(&[id], true).unwrap();
    storage.set_aside(&[id], true).unwrap();
    // The copy has one of the two: that is not enough either.
    storage.set_pinned(&[copy], true).unwrap();

    storage.reset_mailbox(inbox, 2).unwrap();
    let again = insert(&mut storage, inbox, mail(9, "a", &[]));

    let again = row(&storage, again);
    assert!(again.pinned && again.set_aside, "{again:?}");
}

#[test]
fn marks_that_another_copy_carries_are_not_kept_beside_it() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let archive = folder(&mut storage, account, MailboxRole::Archive);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    storage.set_pinned(&[id], true).unwrap();
    // Another client moved it, and the target synced first.
    let moved = insert(&mut storage, archive, mail(5, "a", &[]));
    assert!(row(&storage, moved).pinned);
    storage.delete_messages(&[id]).unwrap();

    storage.set_pinned(&[moved], false).unwrap();
    storage.reset_mailbox(archive, 2).unwrap();
    let again = insert(&mut storage, archive, mail(6, "a", &[]));
    assert!(!row(&storage, again).pinned);
}

#[test]
fn a_mark_taken_off_does_not_return_with_a_dropped_copy() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let all = folder(&mut storage, account, MailboxRole::All);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    let copy = insert(&mut storage, all, mail(1, "a", &[]));
    storage.set_pinned(&[id], true).unwrap();
    storage.set_aside(&[id], true).unwrap();
    storage.set_screening(&[id], Screening::Held).unwrap();
    storage.delete_messages(&[id]).unwrap();

    storage.set_pinned(&[copy], false).unwrap();
    storage.set_screening(&[copy], Screening::Clear).unwrap();

    let again = insert(&mut storage, inbox, mail(9, "a", &[]));
    let again = row(&storage, again);
    assert!(!again.pinned && again.set_aside, "{again:?}");
    assert_eq!(again.screening, Screening::Clear);
}

#[test]
fn a_message_dropped_at_a_taken_place_leaves_its_marks_to_the_holder() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let all = folder(&mut storage, account, MailboxRole::All);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    let held = insert(&mut storage, all, mail(7, "a", &[]));
    let reply = insert(&mut storage, all, mail(8, "b", &["a"]));
    storage.set_pinned(&[id], true).unwrap();
    storage.set_aside(&[id], true).unwrap();

    // The archived message, and the uid the server says it has now.
    storage.move_messages(&[id], all, true).unwrap();
    let done = storage
        .relocate_messages(&[Relocation {
            id,
            mailbox: all,
            uid: Some(7),
            remote_id: None,
        }])
        .unwrap();

    assert_eq!((done.dropped, ids(&done.marked)), (vec![id], vec![held]));
    assert!(done.marked[0].pinned && done.marked[0].set_aside);
    let kept = row(&storage, held);
    assert!(kept.pinned && kept.set_aside, "{kept:?}");
    assert!(!row(&storage, reply).pinned);

    // The same where a server names messages by an id of its own.
    let remote = |uid, name| NewMessage {
        remote_id: Some("r1".to_owned()),
        ..mail(uid, name, &[])
    };
    let id = insert(&mut storage, inbox, remote(1, "c"));
    let held = insert(&mut storage, all, remote(1, "c"));
    storage.set_pinned(&[id], true).unwrap();
    let done = storage.move_messages(&[id], all, false).unwrap();
    assert_eq!((done.dropped, ids(&done.marked)), (vec![id], vec![held]));
    assert!(row(&storage, held).pinned);
}

#[test]
fn a_message_that_was_there_already_takes_back_what_was_kept() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let all = folder(&mut storage, account, MailboxRole::All);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    let held = insert(&mut storage, all, mail(7, "a", &[]));
    let other = insert(&mut storage, all, mail(8, "b", &[]));
    storage.set_pinned(&[id], true).unwrap();
    storage.delete_messages(&[id]).unwrap();
    assert!(!row(&storage, held).pinned);

    let names = |name: &str| [format!("{name}@x")];
    assert!(storage.reclaim_marks(all, &names("b")).unwrap().is_empty());
    assert!(
        storage
            .reclaim_marks(inbox, &names("a"))
            .unwrap()
            .is_empty()
    );
    let marked = storage.reclaim_marks(all, &names("a")).unwrap();
    assert_eq!(ids(&marked), [held]);
    assert!(marked[0].pinned && !row(&storage, other).pinned);
    // Once.
    storage.set_pinned(&[held], false).unwrap();
    assert!(storage.reclaim_marks(all, &names("a")).unwrap().is_empty());
}

#[test]
fn an_unmuted_conversation_stays_so_when_its_older_mail_returns() {
    // The newest names all before it, or only the one before.
    for (newest, middle) in [(&["old", "mid"][..], &["old"][..]), (&["mid"], &["old"])] {
        let mut storage = empty_storage();
        let account = account(&mut storage);
        let inbox = folder(&mut storage, account, MailboxRole::Inbox);
        let conversation = || {
            [
                mail(1, "old", &[]),
                mail(2, "mid", middle),
                mail(3, "new", newest),
            ]
        };
        let other = insert(&mut storage, inbox, mail(4, "other", &[]));
        mute(&mut storage, other, true);
        let added = storage
            .insert_messages(inbox, conversation().into())
            .unwrap()
            .added;
        mute(&mut storage, added[0].id, true);
        assert!(row(&storage, added[2].id).muted);

        // The server renumbers the folder, and its newest mail comes first.
        storage.reset_mailbox(inbox, 2).unwrap();
        let [old, mid, new] = conversation();
        let new = insert(&mut storage, inbox, new);
        assert!(row(&storage, new).muted);
        mute(&mut storage, new, false);
        let older = storage.insert_messages(inbox, vec![old, mid]).unwrap();

        assert!(older.added.iter().all(|row| !row.muted), "{older:?}");
        assert!(!row(&storage, new).muted);
        // Another conversation that was muted still is.
        let other = insert(&mut storage, inbox, mail(4, "other", &[]));
        assert!(row(&storage, other).muted);
    }
}

#[test]
fn an_unmuted_conversation_that_only_its_subject_holds_together_stays_so() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let conversation = || {
        let first = NewMessage {
            subject: "Plans".to_owned(),
            date: 1_000,
            ..mail(1, "first", &[])
        };
        let reply = NewMessage {
            subject: "Re: Plans".to_owned(),
            date: 2_000,
            ..mail(2, "reply", &[])
        };
        [first, reply]
    };
    let added = storage
        .insert_messages(inbox, conversation().into())
        .unwrap()
        .added;
    assert_eq!(added[0].thread, added[1].thread);
    mute(&mut storage, added[0].id, true);

    storage.reset_mailbox(inbox, 2).unwrap();
    let [first, reply] = conversation();
    let reply = insert(&mut storage, inbox, reply);
    assert!(row(&storage, reply).muted);
    mute(&mut storage, reply, false);
    let first = insert(&mut storage, inbox, first);

    assert!(!row(&storage, first).muted && !row(&storage, reply).muted);
}

#[test]
fn a_copy_is_muted_with_its_conversation_and_gets_no_other_mark() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let other = folder(&mut storage, account, MailboxRole::Other);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    storage.set_pinned(&[id], true).unwrap();
    storage.set_aside(&[id], true).unwrap();
    mute(&mut storage, id, true);

    let copies = storage.copy_messages(&[id], other, true).unwrap();
    let copy = copies[0].1.id;
    let stored = row(&storage, copy);
    assert!(copies[0].1.muted && stored.muted);
    assert!(!stored.pinned && !stored.set_aside, "{stored:?}");

    // The original goes for good: the conversation is still muted.
    storage.delete_messages(&[id]).unwrap();
    let reply = insert(&mut storage, inbox, mail(2, "b", &["a"]));
    assert!(row(&storage, reply).muted);
}

#[test]
fn a_copy_that_sync_brings_is_only_muted_and_leaves_the_rest_to_the_message() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let other = folder(&mut storage, account, MailboxRole::Other);
    let id = insert(&mut storage, inbox, mail(1, "a", &[]));
    storage.set_pinned(&[id], true).unwrap();
    storage.set_aside(&[id], true).unwrap();
    mute(&mut storage, id, true);
    let copied = HashSet::from([5]);
    let bring = |storage: &mut dyn Storage| {
        storage
            .insert_arrivals(other, vec![mail(5, "a", &[])], &copied)
            .unwrap()
            .added
            .remove(0)
    };

    let copy = bring(&mut storage);
    assert!(copy.muted && !copy.pinned && !copy.set_aside, "{copy:?}");
    storage.delete_messages(&[copy.id]).unwrap();

    // The message itself is gone just then.
    storage.reset_mailbox(inbox, 2).unwrap();
    let copy = bring(&mut storage);
    assert!(copy.muted && !copy.pinned && !copy.set_aside, "{copy:?}");
    let again = insert(&mut storage, inbox, mail(9, "a", &[]));
    let again = row(&storage, again);
    assert!(again.pinned && again.set_aside && again.muted, "{again:?}");
}

#[test]
fn screening_counts_only_in_an_inbox_and_returns_with_the_message() {
    let mut storage = empty_storage();
    let account = account(&mut storage);
    let inbox = folder(&mut storage, account, MailboxRole::Inbox);
    let junk = folder(&mut storage, account, MailboxRole::Junk);
    let blocked = insert(&mut storage, inbox, mail(1, "a", &[]));
    let held = insert(&mut storage, inbox, mail(2, "b", &[]));
    storage
        .set_screening(&[blocked], Screening::Blocked)
        .unwrap();
    storage.set_screening(&[held], Screening::Held).unwrap();
    assert_eq!(storage.blocked_messages(account).unwrap(), [blocked]);
    assert_eq!(storage.held_messages().unwrap(), [held]);

    let moved = storage.move_messages(&[blocked], junk, true).unwrap().moved;
    assert_eq!(moved[0].screening, Screening::Clear);
    assert!(storage.blocked_messages(account).unwrap().is_empty());
    assert!(
        storage
            .blocked_messages(AccountId::new(99))
            .unwrap()
            .is_empty()
    );

    // The server refused the move.
    let back = storage
        .relocate_messages(&[Relocation {
            id: blocked,
            mailbox: inbox,
            uid: Some(1),
            remote_id: None,
        }])
        .unwrap()
        .moved;
    assert_eq!(back[0].screening, Screening::Blocked);
    assert_eq!(storage.blocked_messages(account).unwrap(), [blocked]);

    // A decision reaches what was dropped, too.
    storage.reset_mailbox(inbox, 2).unwrap();
    storage
        .rescreen(Screening::Held, Screening::Blocked, Some(&[EVE.to_owned()]))
        .unwrap();
    let again = insert(&mut storage, inbox, mail(9, "b", &[]));
    assert_eq!(row(&storage, again).screening, Screening::Blocked);
}

#[path = "organizer_semantics.rs"]
mod organizer;

#[path = "parked_semantics.rs"]
mod parked;

#[path = "calendar_sources.rs"]
mod calendar_sources;

#[path = "delegated_marks.rs"]
mod delegated_marks;

#[path = "merge_notices.rs"]
mod merge_notices;

#[path = "reply_deliveries.rs"]
mod reply_deliveries;

#[path = "removal_semantics.rs"]
mod removal;

#[path = "synced_copies.rs"]
mod synced_copies;
