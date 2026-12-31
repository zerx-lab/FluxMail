use fluxmail_proto::{
    Command, Event, MailView, MailboxRole, MessageFlags, MessageId, MessageScope, ThreadId,
};

use crate::engine::rig::{Rig, new_mail, server, undo};
use crate::testing::{Fixture, seen, unseen};
use crate::{Error, Storage};

fn raw(name: &str, answers: &[&str]) -> Vec<u8> {
    let references: Vec<String> = answers.iter().map(|id| format!("<{id}@x>")).collect();
    let references = references.join(" ");
    format!(
        "From: grace@example.org\r\nTo: ada@example.com\r\nSubject: {name}\r\n\
         Message-ID: <{name}@x>\r\nReferences: {references}\r\n\r\nHello\r\n"
    )
    .into_bytes()
}

fn rig(mail: &[(&str, MessageFlags)]) -> (Rig, Vec<MessageId>) {
    let fx = server();
    for (name, flags) in mail {
        fx.server.deliver_raw("INBOX", &raw(name, &[]), *flags);
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let ids = mail
        .iter()
        .map(|(name, _)| rig.id_of(inbox, name))
        .collect();
    (rig, ids)
}

fn view(rig: &Rig, view: MailView) -> Vec<MessageId> {
    rig.listed(MessageScope::View(view))
        .iter()
        .map(|message| message.id)
        .collect()
}

/// The unread counts of the inbox that events tell, in order.
fn told_unread(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::MailboxesChanged { mailboxes, .. } => mailboxes
                .iter()
                .find(|mailbox| mailbox.role == MailboxRole::Inbox)
                .map(|mailbox| mailbox.unread),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_set_aside_leaves_the_inbox_and_its_count_and_returns() {
    let (rig, ids) = rig(&[("One", unseen()), ("Two", unseen()), ("Three", seen())]);
    let aside = |aside| {
        rig.drain();
        rig.engine
            .execute(Command::SetAside {
                messages: vec![ids[0]],
                aside,
            })
            .unwrap();
        rig.drain()
    };
    let inbox = rig.mailbox("INBOX").id;

    let events = aside(true);
    assert!(matches!(&events[0], Event::MessagesUpserted(rows) if rows[0].set_aside));
    assert_eq!(told_unread(&events), [1]);
    let shown = rig.mailbox("INBOX");
    assert_eq!((shown.total, shown.unread), (2, 1));
    assert!(rig.messages(inbox).iter().all(|row| row.id != ids[0]));
    assert_eq!(view(&rig, MailView::SetAside), [ids[0]]);
    assert_eq!(view(&rig, MailView::Everything).len(), 3);

    // Reading it does not move the count of the inbox, which leaves it out.
    let read = |seen| Command::SetFlags {
        messages: vec![ids[0]],
        change: fluxmail_proto::FlagChange {
            seen: Some(seen),
            ..Default::default()
        },
    };
    rig.engine.execute(read(true)).unwrap();
    assert_eq!(rig.mailbox("INBOX").unread, 1);
    assert_eq!(told_unread(&rig.drain()).last(), Some(&1));
    rig.engine.execute(read(false)).unwrap();
    rig.sync();
    assert_eq!(rig.mailbox("INBOX").unread, 1);

    assert_eq!(told_unread(&aside(false)), [2]);
    assert_eq!(rig.messages(inbox).len(), 3);
    assert!(view(&rig, MailView::SetAside).is_empty());
}

#[test]
fn marks_survive_a_restart_and_a_move() {
    let (rig, ids) = rig(&[("One", unseen()), ("Two", unseen())]);
    rig.engine
        .execute(Command::SetPinned {
            messages: vec![ids[0]],
            pinned: true,
        })
        .unwrap();
    rig.engine
        .execute(Command::SetAside {
            messages: vec![ids[1]],
            aside: true,
        })
        .unwrap();
    let rig = rig.restart();
    assert_eq!(rig.mailbox("INBOX").unread, 1);
    assert_eq!(view(&rig, MailView::SetAside), [ids[1]]);

    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![ids[0]],
            to: rig.mailbox("Archive").id,
        })
        .unwrap();
    rig.sync();
    assert_eq!(view(&rig, MailView::Pinned), [ids[0]]);
    rig.engine
        .execute(Command::SetPinned {
            messages: vec![ids[0]],
            pinned: false,
        })
        .unwrap();
    assert!(view(&rig, MailView::Pinned).is_empty());
}

#[test]
fn mail_in_a_muted_conversation_stays_unread_and_is_not_news() {
    let (rig, ids) = rig(&[("One", seen()), ("Two", seen())]);
    let thread = rig.stored(ids[0]).thread;
    let mute = |thread: ThreadId, muted| {
        rig.engine
            .execute(Command::MuteThreads {
                threads: vec![thread],
                muted,
            })
            .unwrap();
    };
    let arrive = |name: &str, answers: &[&str]| {
        rig.fx
            .server
            .deliver_raw("INBOX", &raw(name, answers), unseen());
        rig.drain();
        rig.engine
            .execute(Command::Sync {
                account: Some(rig.account),
            })
            .unwrap();
        let mut events = Vec::new();
        loop {
            let event = rig.events.recv_blocking().unwrap();
            let done = crate::engine::rig::is_idle(&event);
            events.push(event);
            if done
                && events
                    .iter()
                    .any(|event| matches!(event, Event::MessagesUpserted(_)))
            {
                return events;
            }
        }
    };
    mute(thread, true);
    assert!(rig.stored(ids[0]).muted);

    let events = arrive("Reply", &["One"]);
    assert!(new_mail(&events).is_empty(), "{events:?}");
    let reply = rig.id_of(rig.mailbox("INBOX").id, "Reply");
    assert!(rig.stored(reply).muted && !rig.stored(reply).flags.seen);
    assert_eq!(rig.mailbox("INBOX").unread, 1);

    // A message that joins another conversation to it mutes that one too.
    assert!(new_mail(&arrive("Join", &["One", "Two"])).is_empty());
    assert!(rig.stored(ids[1]).muted);
    assert!(new_mail(&arrive("Later", &["Two"])).is_empty());

    mute(rig.stored(ids[1]).thread, false);
    assert_eq!(new_mail(&arrive("Loud", &["Two"])).len(), 1);
}

/// Gmail over IMAP: the message is in the inbox and in All Mail, and nothing
/// but its headers tells that the two are one.
fn gmail(uidplus: bool) -> (Rig, MessageId) {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = uidplus);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("All", Some(MailboxRole::All));
    fx.server.hold_once("All");
    for folder in ["INBOX", "All"] {
        fx.server.deliver_raw(folder, &raw("One", &[]), unseen());
    }
    let rig = Rig::new(fx);
    let id = rig.id_of(rig.mailbox("INBOX").id, "One");
    for command in [
        Command::SetPinned {
            messages: vec![id],
            pinned: true,
        },
        Command::SetAside {
            messages: vec![id],
            aside: true,
        },
    ] {
        rig.engine.execute(command).unwrap();
    }
    (rig, id)
}

/// The one message of the folder as storage has it, set aside or not.
fn only(rig: &Rig, folder: &str) -> fluxmail_proto::MessageSummary {
    let mailbox = rig.mailbox(folder).id;
    let refs = rig.fx.storage.newest_refs(mailbox, 10).unwrap();
    assert_eq!(refs.len(), 1, "{folder}: {refs:?}");
    rig.stored(refs[0].id)
}

#[test]
fn archiving_into_all_mail_that_has_the_message_keeps_its_marks_and_so_does_undoing_it() {
    for uidplus in [true, false] {
        let (rig, id) = gmail(uidplus);
        let (inbox, all) = (rig.mailbox("INBOX").id, rig.mailbox("All").id);
        rig.engine
            .execute(Command::MoveMessages {
                messages: vec![id],
                to: all,
            })
            .unwrap();
        rig.sync();
        rig.sync();

        assert!(rig.fx.server.uids_of("INBOX").is_empty());
        let archived = only(&rig, "All");
        assert!(archived.pinned && archived.set_aside, "{uidplus}");
        assert_eq!(view(&rig, MailView::SetAside), [archived.id]);

        let undone = undo(
            &rig.engine,
            vec![fluxmail_proto::MessageMove {
                message: archived.id,
                from: inbox,
                to: all,
                junk_keywords: None,
            }],
        );
        assert_eq!(undone, [fluxmail_proto::UndoOutcome::Undone], "{uidplus}");
        rig.sync();
        rig.sync();
        assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
        let back = only(&rig, "INBOX");
        assert!(back.pinned && back.set_aside, "{uidplus}");
    }
}

#[test]
fn a_move_the_server_does_not_number_keeps_the_record() {
    let (rig, id) = gmail(false);
    let all = rig.mailbox("All").id;
    let record = fluxmail_proto::MessageRecord {
        task: Some(fluxmail_proto::MailTask {
            note: "Call".to_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    rig.engine
        .set_message_record(id, &Default::default(), &record)
        .unwrap();
    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: all,
        })
        .unwrap();
    rig.sync();
    rig.sync();
    let archived = only(&rig, "All");
    assert_eq!(rig.engine.message_record(archived.id).unwrap(), record);
}

#[test]
fn undoing_an_archive_the_server_has_not_heard_of_keeps_the_marks() {
    let (rig, id) = gmail(true);
    let (inbox, all) = (rig.mailbox("INBOX").id, rig.mailbox("All").id);
    rig.fx.server.set_unreachable(true);
    // With a session still open the worker may have the move in hand, which
    // then cannot be taken back.
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    rig.until_failed();
    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: all,
        })
        .unwrap();
    let undone = undo(
        &rig.engine,
        vec![fluxmail_proto::MessageMove {
            message: id,
            from: inbox,
            to: all,
            junk_keywords: None,
        }],
    );
    assert_eq!(undone, [fluxmail_proto::UndoOutcome::Undone]);
    rig.fx.server.set_unreachable(false);
    rig.sync();
    rig.sync();

    let back = only(&rig, "INBOX");
    assert!(back.pinned && back.set_aside);
}

#[test]
fn a_conversation_unmuted_after_a_renumbering_stays_so_when_older_mail_is_fetched() {
    let rig = Rig::new(server());
    let deliver = |name: &str, answers: &[&str]| {
        rig.fx
            .server
            .deliver_raw("INBOX", &raw(name, answers), seen());
    };
    let deliver_later_mail = || {
        for filler in 0..49 {
            deliver(&format!("Filler{filler}"), &[]);
        }
        deliver("Two", &["One"]);
    };
    deliver("One", &[]);
    rig.sync();
    deliver_later_mail();
    rig.sync();
    let inbox = rig.mailbox("INBOX").id;
    let mute = |id: MessageId, muted| {
        rig.engine
            .execute(Command::MuteThreads {
                threads: vec![rig.stored(id).thread],
                muted,
            })
            .unwrap();
    };
    let one = rig.id_of(inbox, "One");
    mute(one, true);

    // The window holds 50 messages: the oldest does not come back with them.
    rig.fx.server.renumber("INBOX", 7);
    deliver("One", &[]);
    deliver_later_mail();
    rig.sync();
    let two = rig.id_of(inbox, "Two");
    assert!(rig.stored(two).muted);
    assert!(rig.messages(inbox).iter().all(|row| row.subject != "One"));
    mute(two, false);

    rig.drain();
    rig.engine
        .execute(Command::FetchOlder {
            mailbox: inbox,
            count: 10,
        })
        .unwrap();
    rig.until(|event| {
        matches!(event, Event::MessagesUpserted(rows)
            if rows.iter().any(|row| row.subject == "One"))
    });
    let one = rig.id_of(inbox, "One");
    assert_eq!(rig.stored(one).thread, rig.stored(two).thread);
    assert!(!rig.stored(one).muted && !rig.stored(two).muted);
}

#[test]
fn a_copy_of_a_message_set_aside_is_listed_where_it_was_copied_to() {
    // The server tells the copy's uid, or it is looked up, or the lookup does
    // not show the copy yet and the sync after it brings it.
    for (uidplus, hidden) in [(true, false), (false, false), (false, true)] {
        let fx = server();
        fx.server.offer(|features| features.uidplus = uidplus);
        fx.server.add_mailbox("Work", None);
        fx.server.deliver_raw("INBOX", &raw("One", &[]), unseen());
        let rig = Rig::new(fx);
        let id = rig.id_of(rig.mailbox("INBOX").id, "One");
        if hidden {
            rig.fx.server.hide_next_fetch_from("Work");
        }
        for command in [
            Command::SetPinned {
                messages: vec![id],
                pinned: true,
            },
            Command::SetAside {
                messages: vec![id],
                aside: true,
            },
            Command::MuteThreads {
                threads: vec![rig.stored(id).thread],
                muted: true,
            },
            Command::CopyMessages {
                messages: vec![id],
                to: rig.mailbox("Work").id,
            },
        ] {
            rig.engine.execute(command).unwrap();
        }
        rig.sync();
        rig.sync();

        let copy = only(&rig, "Work");
        assert!(copy.muted && !copy.set_aside && !copy.pinned, "{copy:?}");
        let listed = rig.messages(rig.mailbox("Work").id);
        assert_eq!(listed.len(), 1, "{uidplus} {hidden}");
        let original = rig.stored(id);
        assert!(original.set_aside && original.pinned && original.muted);
    }
}

#[test]
fn an_unknown_message_or_conversation_refuses_the_whole_command() {
    let (rig, ids) = rig(&[("One", unseen())]);
    let unknown = MessageId::new(9_999);
    let error = rig
        .engine
        .execute(Command::SetPinned {
            messages: vec![ids[0], unknown],
            pinned: true,
        })
        .unwrap_err();
    assert!(matches!(error, Error::MessageNotFound(id) if id == unknown));
    assert!(!rig.stored(ids[0]).pinned);
    let error = rig
        .engine
        .execute(Command::MuteThreads {
            threads: vec![rig.stored(ids[0]).thread, ThreadId::new(9_999)],
            muted: true,
        })
        .unwrap_err();
    assert!(matches!(error, Error::ThreadNotFound(_)));
    assert!(!rig.stored(ids[0]).muted);
}
