use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fluxmail_proto::{
    Command, Event, Failure, FailureKind, MailboxRole, MessageId, MessageScope, MessageSummary,
    Query, Response, Search, SearchCriteria, SearchScope,
};

use super::{MAX_WAIT, Tick, round, run};
use crate::engine::rig::{Rig, new_mail, server};
use crate::testing::{seen, unseen};
use crate::{Clock, Error, Storage};

/// The inbox holds, newest last: a read newsletter, an unread invoice and an
/// unread lunch invitation.
fn inbox_of_three() -> (Rig, [MessageId; 3]) {
    let fx = server();
    fx.server.deliver("INBOX", "Newsletter", seen());
    fx.server.deliver("INBOX", "Invoice", unseen());
    fx.server.deliver("INBOX", "Lunch", unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let ids = ["Newsletter", "Invoice", "Lunch"].map(|subject| rig.id_of(inbox, subject));
    (rig, ids)
}

fn snooze(rig: &Rig, messages: &[MessageId], until: Option<i64>) {
    rig.engine
        .execute(Command::Snooze {
            messages: messages.to_vec(),
            until,
        })
        .unwrap();
}

fn subjects(messages: &[MessageSummary]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message.subject.as_str())
        .collect()
}

/// The summaries of `id` that events announce, in order.
fn announced(events: &[Event], id: MessageId) -> Vec<MessageSummary> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::MessagesUpserted(rows) => rows.iter().find(|row| row.id == id).cloned(),
            _ => None,
        })
        .collect()
}

#[test]
fn a_snoozed_message_leaves_the_lists_but_not_its_conversation_or_search() {
    let (rig, [_, invoice, _]) = inbox_of_three();
    let inbox = rig.mailbox("INBOX").id;
    let until = rig.fx.clock.now() + 3600;
    rig.drain();

    snooze(&rig, &[invoice], Some(until));

    let events = rig.drain();
    let rows = announced(&events, invoice);
    assert_eq!(rows.last().unwrap().snoozed_until, Some(until));
    assert!(new_mail(&events).is_empty(), "{events:?}");
    for scope in [
        MessageScope::Mailbox(inbox),
        MessageScope::Role(MailboxRole::Inbox),
    ] {
        assert_eq!(subjects(&rig.listed(scope)), ["Lunch", "Newsletter"]);
        let threads = rig.threads(scope);
        let latest: Vec<&str> = threads
            .iter()
            .map(|thread| thread.latest.subject.as_str())
            .collect();
        assert_eq!(latest, ["Lunch", "Newsletter"]);
    }
    // The conversation and a search still show it, marked.
    let thread = rig.stored(invoice).thread;
    let Response::Thread(conversation) = rig.engine.query(Query::Thread { id: thread }).unwrap()
    else {
        panic!("not a conversation");
    };
    assert_eq!(conversation.len(), 1);
    assert_eq!(conversation[0].message.snoozed_until, Some(until));
    let found = rig
        .engine
        .query(Query::Search(Search {
            scope: SearchScope::All,
            criteria: SearchCriteria {
                text: Some("Invoice".to_owned()),
                ..SearchCriteria::default()
            },
            remote: false,
            limit: 10,
            cursor: None,
        }))
        .unwrap();
    let Response::Search(found) = found else {
        panic!("not a search result");
    };
    assert_eq!(subjects(&found.messages), ["Invoice"]);
    assert_eq!(found.messages[0].snoozed_until, Some(until));
}

#[test]
fn an_unknown_message_refuses_the_whole_snooze() {
    let (rig, [newsletter, ..]) = inbox_of_three();
    let until = rig.fx.clock.now() + 3600;

    let error = rig
        .engine
        .execute(Command::Snooze {
            messages: vec![newsletter, MessageId::new(9_999)],
            until: Some(until),
        })
        .unwrap_err();

    assert!(matches!(error, Error::MessageNotFound(_)), "{error:?}");
    assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    assert_eq!(rig.stored(newsletter).snoozed_until, None);
    assert_eq!(rig.fx.storage.next_snooze().unwrap(), None);
}

#[test]
fn a_snooze_ends_at_its_time_with_the_message_back_unread_and_announced() {
    let (rig, [newsletter, ..]) = inbox_of_three();
    let uid = rig.fx.server.uids_of("INBOX")[0];
    assert_eq!(rig.mailbox("INBOX").unread, 2);
    assert!(rig.stored(newsletter).flags.seen);
    let until = rig.fx.clock.now() + 3600;
    snooze(&rig, &[newsletter], Some(until));
    // The timer looks again at least every `MAX_WAIT`, whatever is left.
    assert_eq!(round(&rig.engine.shared).unwrap(), Some(MAX_WAIT));

    rig.fx.clock.set(until - 1);
    assert_eq!(
        round(&rig.engine.shared).unwrap(),
        Some(Duration::from_secs(1))
    );
    assert_eq!(rig.stored(newsletter).snoozed_until, Some(until));
    assert!(!subjects(&rig.messages(rig.mailbox("INBOX").id)).contains(&"Newsletter"));

    rig.drain();
    rig.fx.clock.set(until);
    assert_eq!(round(&rig.engine.shared).unwrap(), None);

    let events = rig.drain();
    let rows = announced(&events, newsletter);
    let [listed, unread] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    // First it is listed again, as it was; then it is unread.
    assert_eq!(listed.snoozed_until, None);
    assert!(listed.flags.seen);
    assert!(!unread.flags.seen && unread.snoozed_until.is_none());
    assert_eq!(new_mail(&events), [newsletter]);
    let last_upsert = events
        .iter()
        .rposition(|event| matches!(event, Event::MessagesUpserted(_)))
        .unwrap();
    let news = events
        .iter()
        .position(|event| matches!(event, Event::NewMail { .. }))
        .unwrap();
    assert!(last_upsert < news, "{events:?}");
    assert_eq!(rig.mailbox("INBOX").unread, 3);
    assert_eq!(
        subjects(&rig.messages(rig.mailbox("INBOX").id)),
        ["Lunch", "Invoice", "Newsletter"]
    );

    // The server learns of it like any flag change.
    rig.sync();
    assert!(!rig.fx.server.flags_of("INBOX", uid).unwrap().seen);
}

#[test]
fn bringing_a_message_back_early_keeps_it_as_it_was_and_announces_no_news() {
    let (rig, [newsletter, ..]) = inbox_of_three();
    let until = rig.fx.clock.now() + 3600;
    snooze(&rig, &[newsletter], Some(until));
    rig.drain();

    snooze(&rig, &[newsletter], None);

    let events = rig.drain();
    let rows = announced(&events, newsletter);
    assert_eq!(rows.last().unwrap().snoozed_until, None);
    assert!(rows.last().unwrap().flags.seen, "it was read, and still is");
    assert!(new_mail(&events).is_empty(), "{events:?}");
    assert_eq!(rig.fx.storage.next_snooze().unwrap(), None);
    assert_eq!(rig.mailbox("INBOX").unread, 2);
    assert!(subjects(&rig.messages(rig.mailbox("INBOX").id)).contains(&"Newsletter"));
}

#[test]
fn a_time_that_has_passed_ends_the_snooze_at_once() {
    let (rig, [newsletter, ..]) = inbox_of_three();
    rig.drain();

    snooze(&rig, &[newsletter], Some(rig.fx.clock.now() - 1));

    let events = rig.drain();
    assert_eq!(new_mail(&events), [newsletter]);
    let stored = rig.stored(newsletter);
    assert_eq!(stored.snoozed_until, None);
    assert!(!stored.flags.seen);
    assert_eq!(rig.fx.storage.next_snooze().unwrap(), None);
}

#[test]
fn a_snooze_follows_the_message_to_another_folder() {
    let (rig, [_, invoice, _]) = inbox_of_three();
    let archive = rig.mailbox("Archive").id;
    let until = rig.fx.clock.now() + 600;
    snooze(&rig, &[invoice], Some(until));

    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![invoice],
            to: archive,
        })
        .unwrap();
    rig.sync();

    // The server holds the message in its new folder and knows nothing of
    // the snooze; the folder does not list it yet.
    assert_eq!(rig.fx.server.uids_of("Archive").len(), 1);
    assert_eq!(rig.stored(invoice).snoozed_until, Some(until));
    assert!(rig.messages(archive).is_empty());

    rig.drain();
    rig.fx.clock.set(until);
    round(&rig.engine.shared).unwrap();
    assert_eq!(subjects(&rig.messages(archive)), ["Invoice"]);
    assert_eq!(new_mail(&rig.drain()), [invoice]);
}

#[test]
fn a_snooze_that_ends_in_the_trash_or_junk_folder_brings_no_news() {
    for (folder, role) in [("Trash", MailboxRole::Trash), ("Junk", MailboxRole::Junk)] {
        let fx = server();
        fx.server.add_mailbox(folder, Some(role));
        fx.server.deliver("INBOX", "Newsletter", seen());
        let rig = Rig::new(fx);
        let newsletter = rig.id_of(rig.mailbox("INBOX").id, "Newsletter");
        let until = rig.fx.clock.now() + 600;
        snooze(&rig, &[newsletter], Some(until));
        rig.engine
            .execute(Command::MoveMessages {
                messages: vec![newsletter],
                to: rig.mailbox(folder).id,
            })
            .unwrap();
        rig.sync();

        rig.drain();
        rig.fx.clock.set(until);
        assert_eq!(round(&rig.engine.shared).unwrap(), None);

        assert!(new_mail(&rig.drain()).is_empty(), "{folder}");
        let stored = rig.stored(newsletter);
        assert_eq!(stored.snoozed_until, None, "{folder}");
        assert!(stored.flags.seen, "{folder}");
    }
}

#[test]
fn a_snooze_goes_with_the_message_when_it_is_deleted() {
    let (rig, [_, invoice, _]) = inbox_of_three();
    snooze(&rig, &[invoice], Some(rig.fx.clock.now() + 3600));
    assert!(rig.fx.storage.next_snooze().unwrap().is_some());

    rig.engine
        .execute(Command::DeleteMessages {
            messages: vec![invoice],
            permanently: true,
        })
        .unwrap();
    rig.sync();

    assert_eq!(rig.fx.storage.next_snooze().unwrap(), None);
    assert_eq!(round(&rig.engine.shared).unwrap(), None);
    assert!(new_mail(&rig.drain()).is_empty());
}

#[test]
fn a_snooze_survives_a_restart_and_one_that_ended_meanwhile_ends_as_the_engine_starts() {
    let (rig, [newsletter, invoice, lunch]) = inbox_of_three();
    let uid = rig.fx.server.uids_of("INBOX")[0];
    let now = rig.fx.clock.now();
    snooze(&rig, &[newsletter, invoice], Some(now + 3600));
    snooze(&rig, &[lunch], Some(now + 86_400));
    let rig = rig.restart_after(|fx| fx.clock.set(now + 7_200));

    // The two that were due while nobody ran are back and unread; the third
    // waits for its time.
    for id in [newsletter, invoice] {
        let stored = rig.stored(id);
        assert_eq!(stored.snoozed_until, None);
        assert!(!stored.flags.seen);
    }
    assert_eq!(rig.stored(lunch).snoozed_until, Some(now + 86_400));
    assert_eq!(rig.fx.storage.next_snooze().unwrap(), Some(now + 86_400));
    let inbox = rig.mailbox("INBOX").id;
    assert_eq!(subjects(&rig.messages(inbox)), ["Invoice", "Newsletter"]);
    rig.sync();
    assert!(!rig.fx.server.flags_of("INBOX", uid).unwrap().seen);
    // Snoozed or not, the server counts what is unread.
    assert_eq!(rig.mailbox("INBOX").unread, 3);

    // The one that waits ends when the restarted engine's clock gets there.
    rig.drain();
    rig.fx.clock.set(now + 86_400);
    round(&rig.engine.shared).unwrap();
    assert_eq!(new_mail(&rig.drain()), [lunch]);
}

#[test]
fn the_timer_thread_ends_a_snooze_when_it_is_told_the_clock_moved() {
    let (rig, [_, invoice, _]) = inbox_of_three();
    let until = rig.fx.clock.now() + 60;
    snooze(&rig, &[invoice], Some(until));
    rig.drain();

    rig.fx.clock.set(until);
    assert!(rig.engine.shared.wake_snooze_timer());

    let news = rig.until(|event| matches!(event, Event::NewMail { .. }));
    assert!(matches!(
        news,
        Event::NewMail { messages, .. } if messages == [invoice]
    ));
    assert_eq!(rig.stored(invoice).snoozed_until, None);
}

#[test]
fn the_timer_thread_ends_when_told_to_even_while_it_waits_for_hours() {
    let (rig, _) = inbox_of_three();
    let (stop, inbox) = mpsc::channel();
    let shared = Arc::clone(&rig.engine.shared);
    let waiting = thread::spawn(move || run(&shared, &inbox, Some(Duration::from_secs(10 * 3600))));
    stop.send(Tick::Stop).unwrap();
    waiting.join().unwrap();

    // With nothing to wait for it ends when the engine lets go of it.
    let (lost, inbox) = mpsc::channel::<Tick>();
    let shared = Arc::clone(&rig.engine.shared);
    let idle = thread::spawn(move || run(&shared, &inbox, None));
    drop(lost);
    idle.join().unwrap();
}
