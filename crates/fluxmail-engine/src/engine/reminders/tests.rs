use std::time::Duration;

use fluxmail_proto::{
    AccountSync, Command, Event, FollowUp, MailboxRole, MessageId, Query, ReplyReminder, Response,
    SyncState,
};

use crate::engine::rig::{self, Rig, is_idle};
use crate::engine::snooze::pass;
use crate::testing::{seen, unseen};
use crate::{Clock, Error};

const PROPOSAL: &[u8] = b"Date: Sun, 30 Nov 2025 12:00:00 +0000\r\nFrom: Ada <ada@example.com>\r\n\
To: Bob <bob@example.org>\r\nSubject: Proposal\r\nMessage-ID: <a1@example.com>\r\n\r\nBody\r\n";

/// Bob's answer, in the conversation by `In-Reply-To` and `References`.
const ANSWER: &[u8] = b"Date: Sun, 30 Nov 2025 18:00:00 +0000\r\nFrom: Bob <bob@example.org>\r\n\
To: ada@example.com\r\nSubject: Re: Proposal\r\nMessage-ID: <b1@example.org>\r\n\
In-Reply-To: <a1@example.com>\r\nReferences: <a1@example.com>\r\n\r\nSure\r\n";

/// Ada's own second message in the same conversation.
const NUDGE: &[u8] = b"Date: Sun, 30 Nov 2025 19:00:00 +0000\r\nFrom: Ada <ada@example.com>\r\n\
To: Bob <bob@example.org>\r\nSubject: Re: Proposal\r\nMessage-ID: <a2@example.com>\r\n\
In-Reply-To: <a1@example.com>\r\nReferences: <a1@example.com>\r\n\r\nPing\r\n";

/// An account whose Sent folder holds the proposal, and whose inbox holds
/// `inbox`; the id of the proposal.
fn start(inbox: &[&[u8]]) -> (Rig, MessageId) {
    let fx = rig::server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw("Sent", PROPOSAL, seen());
    for raw in inbox {
        fx.server.deliver_raw("INBOX", raw, unseen());
    }
    let rig = Rig::new(fx);
    let sent = rig.id_of(rig.mailbox("Sent").id, "Proposal");
    (rig, sent)
}

fn set(rig: &Rig, message: MessageId, due: i64) -> Result<(), Error> {
    rig.engine
        .execute(Command::SetReplyReminder { message, due })
}

fn waiting(rig: &Rig) -> Vec<ReplyReminder> {
    let Response::ReplyReminders(found) = rig.engine.query(Query::ReplyReminders).unwrap() else {
        panic!("not reminders");
    };
    found
}

fn reminder(rig: &Rig, message: MessageId, due: i64, fired: bool) -> ReplyReminder {
    ReplyReminder {
        message,
        account: rig.account,
        due,
        fired,
    }
}

fn follow_up(due: i64) -> Option<FollowUp> {
    Some(FollowUp {
        due: Some(due),
        completed: None,
    })
}

/// Runs the timer's round, as it would at the current time.
fn tick(rig: &Rig) -> Option<Duration> {
    pass(&rig.engine.shared)
}

fn needed(events: &[Event]) -> Vec<MessageId> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::FollowUpNeeded { messages } => Some(messages.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// Every event of a full round of the worker.
fn sync_events(rig: &Rig) -> Vec<Event> {
    rig.drain();
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    let mut all = Vec::new();
    let mut started = false;
    loop {
        let event = rig.events.recv_blocking().unwrap();
        started |= matches!(
            &event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Syncing,
                ..
            })
        );
        let done = started && is_idle(&event);
        all.push(event);
        if done {
            return all;
        }
    }
}

#[test]
fn named_replies_ignore_cc_automatic_and_ambiguous_answers_and_keep_only_the_people_still_waiting()
{
    use crate::{
        Engine, NewMessage, Storage, ThreadLinks,
        testing::{Fixture, manual_sync},
    };
    use fluxmail_proto::{Correspondent, ReplyEvidence};
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account("ada@example.org").id;
    let sent = fx.storage.seed_mailbox(who, "Sent", MailboxRole::Sent, 1);
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let address = |name: &str| Correspondent {
        address: format!("{name}@example.org"),
        name: None,
    };
    let mut db = fx.storage.clone();
    let request = NewMessage {
        uid: 1,
        date: 900,
        from: Some(address("ada")),
        to: vec![
            address("bob"),
            address("alice"),
            address("ada"),
            address("BOB"),
        ],
        cc: vec![address("cc")],
        bcc: vec![address("secret")],
        links: ThreadLinks {
            message_id: Some("sent@example.org".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let id = db.insert_messages(sent, vec![request]).unwrap().added[0].id;
    let engine = Engine::new(fx.services(), manual_sync(50));
    let audience = || engine.reply_audience(id).unwrap();
    let data = audience();
    assert_eq!(data.recipients.len(), 2);
    let set = |required| {
        engine.execute(Command::SetReplyAudience {
            expected: Box::new(data.clone()),
            due: 1200,
            required,
        })
    };
    for excluded in ["cc", "secret", "ada", "unrelated"] {
        assert!(set(vec![address(excluded).address]).is_err());
    }
    let required = vec![address("bob").address, address("alice").address];
    set(required.clone()).unwrap();
    assert!(matches!(set(vec![]), Err(Error::RecordChanged)));
    let mut add = |uid, from: &str, more: &str| {
        let mail = NewMessage {
            uid,
            date: 1100,
            from: Some(address(from)),
            links: ThreadLinks {
                message_id: Some(format!("{uid}@example.org")),
                in_reply_to: vec!["sent@example.org".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let id = db.insert_messages(inbox, vec![mail]).unwrap().added[0].id;
        let raw = format!(
            "From: {from}@example.org\r\nMessage-ID: <{uid}@example.org>\r\nIn-Reply-To: <sent@example.org>\r\n{more}\r\nThanks."
        );
        db.set_message_body(id, raw.into_bytes(), String::new())
            .unwrap();
        id
    };
    add(1, "cc", "");
    let bob = add(2, "bob", "");
    add(3, "alice", "Auto-Submitted: auto-replied\r\n");
    let sibling = add(
        4,
        "alice",
        "References: <sent@example.org> <3@example.org>\r\n",
    );
    let waiting = audience();
    assert_eq!(waiting.required, required);
    assert_eq!(waiting.recipients[0].evidence, ReplyEvidence::Answered(bob));
    assert_eq!(
        waiting.recipients[1].evidence,
        ReplyEvidence::Check(sibling)
    );
    {
        let mut storage = engine.shared.lock().unwrap();
        let events = engine.subscribe();
        fx.clock.set(1300);
        super::check(&engine.shared, &mut storage).unwrap();
        assert_eq!(
            needed(&std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>()),
            [id]
        );
        assert_eq!(storage.required_replies(id).unwrap(), required);
    }
    let alice = add(5, "alice", "");
    assert_eq!(
        audience().recipients[1].evidence,
        ReplyEvidence::Answered(alice)
    );
    engine.set_reply_reminder(id, 1500).unwrap();
    assert_eq!(audience().required, required);
    let mut storage = engine.shared.lock().unwrap();
    fx.clock.set(1600);
    super::check(&engine.shared, &mut storage).unwrap();
    assert!(storage.reply_reminders().unwrap().is_empty());
    assert!(storage.required_replies(id).unwrap().is_empty());
}

#[test]
fn a_reply_reminder_missed_while_closed_waits_for_a_listener_and_fires_once() {
    use crate::Engine;
    use crate::testing::{Fixture, manual_sync};

    let fx = Fixture::new();
    fx.clock.set(1000);
    let account = fx.account("ada@example.org").id;
    let sent = fx
        .storage
        .seed_mailbox(account, "Sent", MailboxRole::Sent, 1);
    let message = fx.storage.seed_message(sent, 1, "Proposal", 900).id;
    {
        let engine = Engine::new(fx.services(), manual_sync(50));
        engine
            .execute(Command::SetReplyReminder { message, due: 1100 })
            .unwrap();
    }

    fx.clock.set(1200);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut storage = engine.shared.lock().unwrap();
    let pending = ReplyReminder {
        message,
        account,
        due: 1100,
        fired: false,
    };
    assert_eq!(storage.reply_reminders().unwrap(), [pending]);
    // A closed receiver left behind in the engine is not a listener.
    drop(engine.subscribe());
    assert_eq!(super::check(&engine.shared, &mut storage).unwrap(), None);
    assert_eq!(storage.reply_reminders().unwrap(), [pending]);
    let events = engine.subscribe();
    assert_eq!(super::check(&engine.shared, &mut storage).unwrap(), None);
    let fired = ReplyReminder {
        fired: true,
        ..pending
    };
    assert_eq!(
        events.try_recv().unwrap(),
        Event::ReplyRemindersChanged(vec![fired])
    );
    assert_eq!(
        events.try_recv().unwrap(),
        Event::FollowUpNeeded {
            messages: vec![message]
        }
    );
    assert_eq!(super::check(&engine.shared, &mut storage).unwrap(), None);
    assert!(events.try_recv().is_err());
    drop(storage);
    drop(engine);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut storage = engine.shared.lock().unwrap();
    let events = engine.subscribe();
    assert_eq!(super::check(&engine.shared, &mut storage).unwrap(), None);
    assert_eq!(storage.reply_reminders().unwrap(), [fired]);
    assert!(events.try_recv().is_err());
}

#[test]
fn a_reminder_fires_once_when_it_comes_due_without_an_answer() {
    let (rig, sent) = start(&[]);
    let due = rig.fx.clock.now() + 3600;
    rig.drain();

    set(&rig, sent, due).unwrap();

    let events = rig.drain();
    assert!(
        events.contains(&Event::ReplyRemindersChanged(vec![reminder(
            &rig, sent, due, false
        )])),
        "{events:?}"
    );
    assert_eq!(rig.stored(sent).follow_up, follow_up(due));
    assert_eq!(waiting(&rig), [reminder(&rig, sent, due, false)]);

    // Sync does not take the follow-up date away: the server has none.
    rig.sync();
    assert_eq!(rig.stored(sent).follow_up, follow_up(due));

    rig.fx.clock.set(due - 1);
    assert_eq!(tick(&rig), Some(Duration::from_secs(1)));
    assert!(needed(&rig.drain()).is_empty());

    rig.fx.clock.set(due);
    tick(&rig);
    let events = rig.drain();
    assert_eq!(needed(&events), [sent]);
    assert!(
        events.contains(&Event::ReplyRemindersChanged(vec![reminder(
            &rig, sent, due, true
        )])),
        "{events:?}"
    );
    assert_eq!(waiting(&rig), [reminder(&rig, sent, due, true)]);
    assert_eq!(rig.stored(sent).follow_up, follow_up(due));

    // Once only.
    rig.fx.clock.set(due + 3600);
    tick(&rig);
    assert!(needed(&rig.drain()).is_empty());
}

#[test]
fn an_answer_that_arrives_before_the_time_ends_the_reminder() {
    let (rig, sent) = start(&[]);
    let due = rig.fx.clock.now() + 3600;
    set(&rig, sent, due).unwrap();

    rig.fx.server.deliver_raw("INBOX", ANSWER, unseen());
    let events = sync_events(&rig);

    assert!(
        events.contains(&Event::ReplyRemindersChanged(Vec::new())),
        "{events:?}"
    );
    assert!(waiting(&rig).is_empty());
    assert_eq!(rig.stored(sent).follow_up, None);
    rig.fx.clock.set(due + 1);
    tick(&rig);
    assert!(needed(&rig.drain()).is_empty());
}

#[test]
fn an_answer_after_the_reminder_fired_ends_it_too() {
    let (rig, sent) = start(&[]);
    let due = rig.fx.clock.now() + 3600;
    set(&rig, sent, due).unwrap();
    rig.fx.clock.set(due);
    tick(&rig);
    assert_eq!(needed(&rig.drain()), [sent]);

    rig.fx.server.deliver_raw("INBOX", ANSWER, unseen());
    rig.sync();

    assert!(waiting(&rig).is_empty());
    assert_eq!(rig.stored(sent).follow_up, None);
}

#[test]
fn the_account_writing_again_is_not_an_answer() {
    let (rig, sent) = start(&[]);
    let due = rig.fx.clock.now() + 3600;
    set(&rig, sent, due).unwrap();

    rig.fx.server.deliver_raw("Sent", NUDGE, seen());
    rig.sync();
    assert_eq!(waiting(&rig), [reminder(&rig, sent, due, false)]);

    rig.fx.clock.set(due);
    tick(&rig);
    assert_eq!(needed(&rig.drain()), [sent]);
}

#[test]
fn an_answer_already_in_the_conversation_ends_the_reminder_when_it_comes_due() {
    let (rig, sent) = start(&[ANSWER]);
    let due = rig.fx.clock.now() + 3600;
    set(&rig, sent, due).unwrap();
    assert_eq!(rig.stored(sent).follow_up, follow_up(due));
    rig.drain();

    rig.fx.clock.set(due);
    tick(&rig);

    let events = rig.drain();
    assert!(needed(&events).is_empty(), "{events:?}");
    assert!(waiting(&rig).is_empty());
    assert_eq!(rig.stored(sent).follow_up, None);
}

#[test]
fn a_reminder_is_set_again_and_taken_back_by_message() {
    let (rig, sent) = start(&[ANSWER]);
    let now = rig.fx.clock.now();
    set(&rig, sent, now + 100).unwrap();
    set(&rig, sent, now + 200).unwrap();
    assert_eq!(waiting(&rig), [reminder(&rig, sent, now + 200, false)]);
    assert_eq!(rig.stored(sent).follow_up, follow_up(now + 200));
    rig.drain();

    rig.engine
        .execute(Command::CancelReplyReminder { message: sent })
        .unwrap();

    assert!(
        rig.drain()
            .contains(&Event::ReplyRemindersChanged(Vec::new()))
    );
    assert!(waiting(&rig).is_empty());
    assert_eq!(rig.stored(sent).follow_up, None);
    let again = rig
        .engine
        .execute(Command::CancelReplyReminder { message: sent })
        .unwrap_err();
    assert!(
        matches!(again, Error::ReminderNotFound(id) if id == sent),
        "{again:?}"
    );
}

#[test]
fn only_a_sent_message_with_a_future_time_gets_a_reminder() {
    let (rig, sent) = start(&[ANSWER]);
    let now = rig.fx.clock.now();
    let received = rig.id_of(rig.mailbox("INBOX").id, "Re: Proposal");

    let wrong_folder = set(&rig, received, now + 60).unwrap_err();
    assert!(
        matches!(wrong_folder, Error::InvalidReminder(_)),
        "{wrong_folder:?}"
    );
    for due in [now, now - 1] {
        let past = set(&rig, sent, due).unwrap_err();
        assert!(matches!(past, Error::InvalidReminder(_)), "{past:?}");
    }
    let unknown = set(&rig, MessageId::new(9999), now + 60).unwrap_err();
    assert!(matches!(unknown, Error::MessageNotFound(_)), "{unknown:?}");
    assert!(waiting(&rig).is_empty());
    assert_eq!(rig.stored(sent).follow_up, None);
}
