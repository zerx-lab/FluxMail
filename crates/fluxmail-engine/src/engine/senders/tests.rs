use fluxmail_proto::{
    Command, ContactEmail, ContactFields, Event, Failure, FailureKind, MailView, MailboxId,
    MailboxRole, MessageFlags, MessageId, MessageScope, Query, Response, ScreenedSender, Screening,
    SenderDecision, SenderPolicies,
};

use crate::engine::rig::{Rig, is_idle, new_mail, server};
use crate::ops::{Op, Sourced};
use crate::testing::{Call, seen, unseen};
use crate::{OpKind, Storage};

const OLD: &str = "Grace <grace@example.org>";
const EVE: &str = "Eve <Eve@Stranger.example>";
const EVE_KEY: &str = "eve@stranger.example";

fn raw(from: &str, subject: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: ada@example.com\r\nSubject: {subject}\r\n\r\nHello\r\n")
        .into_bytes()
}

/// An account whose inbox holds mail of an old sender.
fn rig(junk_folder: bool) -> Rig {
    let fx = server();
    if junk_folder {
        fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    }
    fx.server.deliver_raw("INBOX", &raw(OLD, "Old"), unseen());
    Rig::new(fx)
}

fn screen(rig: &Rig, enabled: bool) {
    rig.engine
        .execute(Command::SetSenderScreening { enabled })
        .unwrap();
}

fn decide(rig: &Rig, sender: &str, decision: SenderDecision) {
    rig.engine
        .execute(Command::DecideSenders {
            senders: vec![sender.to_owned()],
            decision,
        })
        .unwrap();
}

/// Delivers a message, syncs, and returns what the round announced.
fn arrive_with(rig: &Rig, from: &str, subject: &str, flags: MessageFlags) -> Vec<Event> {
    rig.fx
        .server
        .deliver_raw("INBOX", &raw(from, subject), flags);
    collect(rig)
}

fn arrive(rig: &Rig, from: &str, subject: &str) -> Vec<Event> {
    arrive_with(rig, from, subject, unseen())
}

fn collect(rig: &Rig) -> Vec<Event> {
    rig.drain();
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    let mut events = Vec::new();
    let mut started = false;
    loop {
        let event = rig.events.recv_blocking().unwrap();
        started |= matches!(
            &event,
            Event::SyncStateChanged(state) if state.state == fluxmail_proto::SyncState::Syncing
        );
        let done = started && is_idle(&event);
        events.push(event);
        if done {
            return events;
        }
    }
}

fn listed(rig: &Rig, scope: MessageScope) -> Vec<String> {
    rig.listed(scope)
        .into_iter()
        .map(|message| message.subject)
        .collect()
}

/// What the inbox lists, after checking that its counts agree.
fn inbox(rig: &Rig) -> Vec<String> {
    let mailbox = rig.mailbox("INBOX");
    let rows = rig.messages(mailbox.id);
    let unread = rows.iter().filter(|row| !row.flags.seen).count();
    assert_eq!(
        (mailbox.total, mailbox.unread),
        (
            u32::try_from(rows.len()).unwrap(),
            u32::try_from(unread).unwrap()
        ),
        "{rows:?}"
    );
    rows.into_iter().map(|message| message.subject).collect()
}

fn screened(rig: &Rig) -> Vec<ScreenedSender> {
    match rig.engine.query(Query::ScreenedSenders).unwrap() {
        Response::ScreenedSenders(senders) => senders,
        other => panic!("{other:?}"),
    }
}

fn waiting(rig: &Rig) -> Vec<String> {
    listed(rig, MessageScope::View(MailView::Screened))
}

fn policies(rig: &Rig) -> SenderPolicies {
    match rig.engine.query(Query::SenderPolicies).unwrap() {
        Response::SenderPolicies(policies) => policies,
        other => panic!("{other:?}"),
    }
}

fn told_screened(events: &[Event]) -> bool {
    events.contains(&Event::ScreenedSendersChanged)
}

/// The unread count of the inbox in the last event that tells it.
fn told_unread(events: &[Event]) -> Option<u32> {
    events.iter().rev().find_map(|event| match event {
        Event::MailboxesChanged { mailboxes, .. } => mailboxes
            .iter()
            .find(|mailbox| mailbox.role == MailboxRole::Inbox)
            .map(|mailbox| mailbox.unread),
        _ => None,
    })
}

#[test]
fn switching_on_moves_nothing_and_holds_only_strangers() {
    let rig = rig(true);
    assert_eq!(policies(&rig), SenderPolicies::default());
    assert_eq!(
        new_mail(&arrive(&rig, "x@before.example", "Before")).len(),
        1
    );
    rig.drain();
    screen(&rig, true);
    // The last round may still announce a row it stored, or that the body it
    // fetched for the preview has files to list. Any row the switch held
    // would fail here.
    let told: Vec<Event> = rig
        .drain()
        .into_iter()
        .filter(|event| {
            !matches!(event, Event::AttachmentIndexChanged)
                && !matches!(event, Event::MessagesUpserted(rows)
                    if rows.iter().all(|row| row.screening == Screening::Clear))
        })
        .collect();
    assert_eq!(
        told,
        [Event::SenderPoliciesChanged(SenderPolicies {
            screening: true,
            ..SenderPolicies::default()
        })]
    );
    assert_eq!(inbox(&rig), ["Before", "Old"]);

    assert_eq!(new_mail(&arrive(&rig, OLD, "Again")).len(), 1);
    let events = arrive(&rig, EVE, "Hi");
    assert!(new_mail(&events).is_empty(), "{events:?}");
    assert!(told_screened(&events));
    // Nobody ever hears of it as inbox mail.
    for event in &events {
        if let Event::MessagesUpserted(rows) = event {
            for row in rows.iter().filter(|row| row.subject == "Hi") {
                assert_eq!(row.screening, Screening::Held);
            }
        }
    }
    assert_eq!(told_unread(&events), Some(3));
    // Read elsewhere already, it waits just the same.
    arrive_with(&rig, EVE, "Hi again", seen());
    assert_eq!(inbox(&rig), ["Again", "Before", "Old"]);
    let senders = screened(&rig);
    assert_eq!(senders.len(), 1);
    assert_eq!(senders[0].address, EVE_KEY);
    assert_eq!((senders[0].name.as_str(), senders[0].count), ("Eve", 2));
    assert_eq!(senders[0].latest.subject, "Hi again");

    let rig = rig.restart();
    assert!(policies(&rig).screening);
    assert_eq!(waiting(&rig), ["Hi again", "Hi"]);
    assert_eq!(inbox(&rig), ["Again", "Before", "Old"]);
}

#[test]
fn accepting_a_sender_returns_its_mail_at_once_and_lets_later_mail_in() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    arrive(&rig, "mallory@other.example", "Me too");
    rig.drain();

    decide(
        &rig,
        &format!("  {} ", EVE_KEY.to_uppercase()),
        SenderDecision::Accept,
    );

    let events = rig.drain();
    assert!(told_screened(&events));
    assert_eq!(told_unread(&events), Some(2));
    assert_eq!(policies(&rig).accepted, [EVE_KEY]);
    assert_eq!(inbox(&rig), ["Hi", "Old"]);
    assert_eq!(waiting(&rig), ["Me too"]);
    assert_eq!(new_mail(&arrive(&rig, EVE, "Thanks")).len(), 1);
}

#[test]
fn blocking_a_sender_files_its_mail_as_junk_and_teaches_nothing() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");

    decide(&rig, EVE_KEY, SenderDecision::Block);
    assert!(waiting(&rig).is_empty());
    assert_eq!(inbox(&rig), ["Old"]);
    let junk = MessageScope::Role(MailboxRole::Junk);
    assert_eq!(listed(&rig, junk), ["Hi"]);
    rig.sync();
    assert_eq!(rig.mailbox("Junk").total, 1);

    // In force without screening, too.
    screen(&rig, false);
    let events = arrive(&rig, EVE, "Hi again");
    assert!(new_mail(&events).is_empty());
    rig.sync();
    assert_eq!(listed(&rig, junk), ["Hi again", "Hi"]);
    assert_eq!(inbox(&rig), ["Old"]);
    let filter = rig.fx.storage.junk_filter(rig.account, &[]).unwrap();
    assert_eq!((filter.junk_messages, filter.ham_messages), (0, 0));
    assert!(
        rig.listed(junk)
            .iter()
            .all(|message| message.keywords.is_empty())
    );
}

/// The moves to the junk folder the server was asked for: the uids of each.
fn junk_moves(rig: &Rig) -> Vec<Vec<u32>> {
    rig.fx
        .server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::Move { to, uids, .. } if to == "Junk" => Some(uids),
            _ => None,
        })
        .collect()
}

/// Several rounds, none of which may tell of a failure.
fn quiet_rounds(rig: &Rig) {
    for _ in 0..3 {
        let events = collect(rig);
        assert!(
            !events.iter().any(|event| matches!(
                event,
                Event::SyncStateChanged(state)
                    if matches!(state.state, fluxmail_proto::SyncState::Failed(_))
            )),
            "{events:?}"
        );
    }
}

fn junk(rig: &Rig) -> Vec<String> {
    listed(rig, MessageScope::Role(MailboxRole::Junk))
}

#[test]
fn blocked_mail_the_server_keeps_refusing_is_tried_again_ever_less_often_and_silently() {
    let start = 1_764_547_200;
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    rig.fx
        .server
        .refuse(|call| matches!(call, Call::Move { to, .. } if to == "Junk"));

    // Blocking is what the person asked for: that it failed is told, once.
    rig.drain();
    decide(&rig, EVE_KEY, SenderDecision::Block);
    rig.until_failed();
    quiet_rounds(&rig);
    assert_eq!(inbox(&rig), ["Old"]);
    let tried = junk_moves(&rig).len();
    assert_eq!(tried, 2);

    // Nothing more before a quarter of an hour, then half an hour.
    for (minutes, moves) in [(14, 0), (15, 1), (44, 1), (45, 2), (104, 2), (105, 3)] {
        rig.fx.clock.set(start + minutes * 60);
        quiet_rounds(&rig);
        assert_eq!(junk_moves(&rig).len(), tried + moves, "{minutes}");
    }

    // The folder has room again.
    rig.fx.server.refuse(|_| false);
    rig.fx.clock.set(start + 24 * 60 * 60);
    quiet_rounds(&rig);
    assert_eq!(junk(&rig), ["Hi"]);
    assert_eq!(rig.fx.server.uids_of("Junk").len(), 1);
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
    assert_eq!(inbox(&rig), ["Old"]);
}

#[test]
fn one_blocked_message_the_server_refuses_holds_no_other_back() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Too big");
    arrive(&rig, EVE, "Fine");
    let [_, big, _] = rig.fx.server.uids_of("INBOX")[..] else {
        panic!("not three messages");
    };
    assert_eq!(big, 2);
    rig.fx
        .server
        .refuse(|call| matches!(call, Call::Move { uids, .. } if uids.contains(&2)));

    rig.drain();
    decide(&rig, EVE_KEY, SenderDecision::Block);
    rig.until_failed();
    quiet_rounds(&rig);

    assert_eq!(junk(&rig), ["Fine"]);
    assert_eq!(rig.fx.server.uids_of("INBOX"), [1, big]);
    assert_eq!(inbox(&rig), ["Old"]);
}

#[test]
fn a_blocked_message_on_its_way_to_another_account_holds_no_other_back_and_follows() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Busy");
    let busy = rig.fx.storage.held_messages().unwrap()[0];
    arrive(&rig, EVE, "Fine");
    // Its copy waits for the server of the other account.
    let mut storage = rig.fx.storage.clone();
    let other = rig.fx.configured_account("bob@example.com").id;
    let transfer = Op::Append {
        mailbox: MailboxId::new(99),
        items: vec![MessageId::new(99)],
        sources: vec![Sourced {
            copy: MessageId::new(99),
            source: busy,
        }],
        started: None,
    };
    let payload = serde_json::to_vec(&transfer).unwrap();
    let transfer = storage
        .enqueue_op(other, OpKind::Append, payload, 0)
        .unwrap();

    decide(&rig, EVE_KEY, SenderDecision::Block);
    // At once, not only in the round that tries again.
    assert_eq!(junk(&rig), ["Fine"]);
    quiet_rounds(&rig);
    assert_eq!(junk(&rig), ["Fine"]);
    assert_eq!(rig.fx.server.uids_of("INBOX"), [1, 2]);

    // The person cancelled the transfer: the message stays, blocked.
    storage.finish_op(transfer.id).unwrap();
    quiet_rounds(&rig);
    assert_eq!(junk(&rig), ["Fine", "Busy"]);
    assert_eq!(rig.fx.server.uids_of("INBOX"), [1]);
}

#[test]
fn a_server_that_refuses_every_move_is_asked_about_a_few_messages_only() {
    let rig = rig(true);
    screen(&rig, true);
    for number in 0..30 {
        rig.fx
            .server
            .deliver_raw("INBOX", &raw(EVE, &format!("Hi {number}")), unseen());
    }
    collect(&rig);
    rig.fx
        .server
        .refuse(|call| matches!(call, Call::Move { .. }));
    rig.drain();
    decide(&rig, EVE_KEY, SenderDecision::Block);
    rig.until_failed();
    quiet_rounds(&rig);
    // The one of the whole batch, and then twenty of a message each.
    let moves = junk_moves(&rig);
    assert_eq!(moves[0].len(), 30);
    assert_eq!(moves.len(), 21);
    assert!(moves[1..].iter().all(|uids| uids.len() == 1));

    rig.fx.server.refuse(|_| false);
    rig.fx.clock.set(1_764_547_200 + 15 * 60);
    quiet_rounds(&rig);
    quiet_rounds(&rig);
    assert_eq!(junk(&rig).len(), 30);
}

#[test]
fn blocked_mail_moves_once_there_is_a_junk_folder() {
    let rig = rig(false);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    decide(&rig, EVE_KEY, SenderDecision::Block);
    quiet_rounds(&rig);
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 2);

    rig.fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    quiet_rounds(&rig);

    assert_eq!(junk(&rig), ["Hi"]);
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
}

#[test]
fn a_sender_blocked_offline_is_filed_as_junk_once_the_server_is_back() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    rig.fx.server.set_unreachable(true);
    decide(&rig, EVE_KEY, SenderDecision::Block);
    assert_eq!(junk(&rig), ["Hi"]);
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 2);

    let rig = {
        rig.fx.server.set_unreachable(false);
        rig.restart()
    };
    quiet_rounds(&rig);
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
    assert_eq!(rig.fx.server.uids_of("Junk").len(), 1);
    assert_eq!(junk(&rig), ["Hi"]);
    assert_eq!(junk_moves(&rig).len(), 1);
}

#[test]
fn without_a_junk_folder_blocked_mail_is_only_kept_out_of_the_inbox() {
    let rig = rig(false);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    decide(&rig, EVE_KEY, SenderDecision::Block);
    assert!(new_mail(&arrive(&rig, EVE, "Hi again")).is_empty());

    assert_eq!(inbox(&rig), ["Old"]);
    assert!(waiting(&rig).is_empty());
    assert_eq!(
        listed(&rig, MessageScope::View(MailView::Everything)).len(),
        3
    );

    rig.engine
        .execute(Command::ForgetSenders {
            senders: vec![EVE_KEY.to_owned()],
        })
        .unwrap();
    assert!(policies(&rig).blocked.is_empty());
    assert_eq!(inbox(&rig), ["Hi again", "Hi", "Old"]);
}

#[test]
fn switching_off_returns_all_held_mail_and_keeps_the_decisions() {
    let rig = rig(false);
    screen(&rig, true);
    arrive(&rig, EVE, "Hi");
    arrive(&rig, "mallory@other.example", "Bad");
    decide(&rig, "mallory@other.example", SenderDecision::Block);
    rig.drain();

    screen(&rig, false);

    let events = rig.drain();
    assert!(told_screened(&events) && told_unread(&events) == Some(2));
    assert_eq!(inbox(&rig), ["Hi", "Old"]);
    assert!(waiting(&rig).is_empty());
    assert_eq!(policies(&rig).blocked, ["mallory@other.example"]);
    assert_eq!(
        new_mail(&arrive(&rig, "new@third.example", "Open")).len(),
        1
    );
}

#[test]
fn an_address_of_ones_own_cannot_be_blocked() {
    let rig = rig(true);
    let error = rig
        .engine
        .execute(Command::DecideSenders {
            senders: vec![EVE_KEY.to_owned(), " ADA@example.com".to_owned()],
            decision: SenderDecision::Block,
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    assert!(policies(&rig).blocked.is_empty());
    let error = rig
        .engine
        .execute(Command::ForgetSenders {
            senders: vec![" ".to_owned()],
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);

    screen(&rig, true);
    assert_eq!(new_mail(&arrive(&rig, "Ada@Example.com", "Note")).len(), 1);
}

#[test]
fn people_in_the_address_book_or_written_to_are_no_strangers() {
    let fx = server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw(
        "Sent",
        b"From: ada@example.com\r\nTo: Eve@stranger.example\r\nSubject: Q\r\n\r\nHi\r\n",
        seen(),
    );
    let rig = Rig::new(fx);
    rig.engine
        .execute(Command::AddContact {
            fields: ContactFields {
                name: "Mallory".to_owned(),
                emails: vec![ContactEmail {
                    address: "mallory@other.example".to_owned(),
                    label: None,
                }],
                ..ContactFields::default()
            },
            account: None,
            group: None,
        })
        .unwrap();
    screen(&rig, true);

    assert_eq!(new_mail(&arrive(&rig, EVE, "A")).len(), 1);
    let events = arrive(&rig, "Mallory@Other.example", "B");
    assert_eq!(new_mail(&events).len(), 1);
    // Being collected from its own mail does not make a stranger known.
    for subject in ["C", "D"] {
        let events = arrive(&rig, "new@third.example", subject);
        assert!(new_mail(&events).is_empty(), "{subject}");
    }
    assert_eq!(waiting(&rig), ["D", "C"]);
}

#[test]
fn held_mail_the_person_or_the_server_takes_away_stops_waiting() {
    let rig = rig(true);
    screen(&rig, true);
    arrive(&rig, EVE, "Moved");
    let gone = rig
        .fx
        .server
        .deliver_raw("INBOX", &raw(EVE, "Gone"), unseen());
    collect(&rig);
    let id = |subject: &str| -> MessageId {
        rig.listed(MessageScope::View(MailView::Everything))
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap()
            .id
    };

    rig.fx.server.expunge("INBOX", gone);
    let events = collect(&rig);
    assert!(told_screened(&events));
    assert_eq!(told_unread(&events), Some(1));
    assert_eq!(screened(&rig)[0].count, 1);

    let moved = id("Moved");
    for to in ["Archive", "INBOX"] {
        rig.engine
            .execute(Command::MoveMessages {
                messages: vec![moved],
                to: rig.mailbox(to).id,
            })
            .unwrap();
        rig.sync();
        assert!(screened(&rig).is_empty(), "{to}");
    }
    assert_eq!(inbox(&rig).len(), 2);
}
