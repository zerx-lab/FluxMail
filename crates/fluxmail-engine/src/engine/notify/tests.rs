use fluxmail_proto::{Command, EmailAddress, Event, MessageId, SyncState};

use crate::engine::rig::{Rig, is_idle, new_mail, server};
use crate::testing::unseen;

/// Every event of one full sync round.
fn round(rig: &Rig) -> Vec<Event> {
    rig.drain();
    rig.engine
        .execute(Command::Sync {
            account: Some(rig.account),
        })
        .unwrap();
    let mut seen = Vec::new();
    let mut started = false;
    loop {
        let event = rig.events.recv_blocking().unwrap();
        started |= matches!(
            &event,
            Event::SyncStateChanged(sync) if sync.state == SyncState::Syncing
        );
        let done = started && is_idle(&event);
        seen.push(event);
        if done {
            return seen;
        }
    }
}

/// The VIP senders `NewMail` events marked, in order.
fn marked(events: &[Event]) -> Vec<MessageId> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::NewMail { vip, .. } => Some(vip.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

#[test]
fn only_an_inbox_announces_until_a_folder_is_configured() {
    let rig = Rig::new(server());
    rig.fx.server.deliver("Archive", "Filed", unseen());
    let first = round(&rig);
    assert!(new_mail(&first).is_empty(), "{first:?}");

    let archive = rig.mailbox("Archive").id;
    rig.engine
        .execute(Command::SetMailboxNotify {
            mailbox: archive,
            notify: Some(true),
        })
        .unwrap();
    rig.fx.server.deliver("Archive", "Announced", unseen());
    let events = round(&rig);
    let announced = new_mail(&events);
    assert_eq!(announced.len(), 1, "{events:?}");
    assert_eq!(rig.stored(announced[0]).subject, "Announced");

    // A folder can also be silenced; the inbox announces by default.
    let inbox = rig.mailbox("INBOX").id;
    rig.engine
        .execute(Command::SetMailboxNotify {
            mailbox: inbox,
            notify: Some(false),
        })
        .unwrap();
    rig.fx.server.deliver("INBOX", "Quiet", unseen());
    assert!(new_mail(&round(&rig)).is_empty());
    rig.engine
        .execute(Command::SetMailboxNotify {
            mailbox: inbox,
            notify: None,
        })
        .unwrap();
    rig.fx.server.deliver("INBOX", "Loud", unseen());
    assert_eq!(new_mail(&round(&rig)).len(), 1);
}

#[test]
fn a_vip_sender_is_marked_in_the_event() {
    let rig = Rig::new(server());
    // The fixture's messages come from `sender<uid>@example.org`.
    let uid = rig.fx.server.deliver("INBOX", "From a friend", unseen());
    rig.engine
        .execute(Command::SetVipSenders {
            addresses: vec![EmailAddress::parse(&format!("Sender{uid}@Example.org")).unwrap()],
        })
        .unwrap();
    rig.fx.server.deliver("INBOX", "From someone", unseen());
    let events = round(&rig);
    let all = new_mail(&events);
    let vip = marked(&events);
    assert_eq!(all.len(), 2, "{events:?}");
    assert_eq!(vip.len(), 1, "{events:?}");
    assert_eq!(rig.stored(vip[0]).subject, "From a friend");
}
