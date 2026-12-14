use async_channel::Receiver;
use fluxmail_proto::{AccountId, Mailbox, MailboxRole, MessageId, MessageSummary};

use super::super::prefetch::{self, BATCH, PASS};
use super::*;
use crate::shared::{Shared, Signals};
use crate::testing::{Call, Fixture, PASSWORD, imap_settings, manual_sync, person, seen, unseen};
use crate::{Connector, Credential, EngineOptions, Login, Storage};

/// An account and its server, synced by hand: no worker thread, no timing.
struct Rig {
    fx: Fixture,
    shared: Shared,
    signals: Signals,
    session: Box<dyn MailSession>,
    account: AccountId,
    events: Receiver<Event>,
}

impl Rig {
    fn new(sync_window: u32) -> Self {
        Self::with(manual_sync(sync_window))
    }

    fn with(options: EngineOptions) -> Self {
        let fx = Fixture::new();
        let account = fx.configured_account("ada@example.com").id;
        let shared = Shared::new(fx.services(), options);
        let session = fx
            .server
            .connector()
            .connect(
                &imap_settings().incoming,
                &Login {
                    username: "ada@example.com",
                    credential: Credential::Password(PASSWORD),
                },
            )
            .unwrap();
        let events = shared.subscribe();
        Self {
            fx,
            shared,
            signals: Signals::default(),
            session,
            account,
            events,
        }
    }

    fn sync(&mut self) -> Result<(), Error> {
        self.run(&Scope::Full {
            flag_check: false,
            force_fetch: false,
        })
    }

    /// A round that also compares the flags of mailboxes whose status did
    /// not change.
    fn sync_checking_flags(&mut self) -> Result<(), Error> {
        self.run(&Scope::Full {
            flag_check: true,
            force_fetch: false,
        })
    }

    /// A manual refresh round: forces flag and arrival checks even if status
    /// and select counters lag behind.
    fn sync_forced(&mut self) -> Result<(), Error> {
        self.run(&Scope::Full {
            flag_check: true,
            force_fetch: true,
        })
    }
    fn sync_only(&mut self, mailboxes: &[&str]) -> Result<(), Error> {
        let ids = mailboxes.iter().map(|name| self.mailbox(name).id).collect();
        self.run(&Scope::Only(ids))
    }

    fn run(&mut self, scope: &Scope) -> Result<(), Error> {
        self.run_between(scope, &mut |_| ControlFlow::Continue(()))
    }

    fn run_between(&mut self, scope: &Scope, between: &mut Between<'_>) -> Result<(), Error> {
        let ctx = Ctx {
            shared: &self.shared,
            account: self.account,
            signals: &self.signals,
        };
        sync_account(&ctx, self.session.as_mut(), scope, between)
    }

    /// One pass of downloads ahead of being asked.
    fn prefetch(&mut self, between: &mut Between<'_>) -> Result<(), Error> {
        let ctx = Ctx {
            shared: &self.shared,
            account: self.account,
            signals: &self.signals,
        };
        prefetch::run(&ctx, self.session.as_mut(), between)
    }

    fn stored_mailbox(&self, name: &str) -> StoredMailbox {
        self.fx
            .storage
            .mailboxes(Some(self.account))
            .unwrap()
            .into_iter()
            .find(|stored| stored.mailbox.name() == name)
            .unwrap_or_else(|| panic!("no stored mailbox {name}"))
    }

    /// What the storage recorded of the mailbox's status.
    fn status_of(&self, name: &str) -> MailboxStatus {
        self.stored_mailbox(name)
            .status
            .unwrap_or_else(|| panic!("no stored status of {name}"))
    }

    /// The events since the last call.
    fn events(&self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    fn mailbox(&self, name: &str) -> Mailbox {
        self.fx
            .storage
            .mailbox_list(self.account)
            .into_iter()
            .find(|mailbox| mailbox.name() == name)
            .unwrap_or_else(|| panic!("no stored mailbox {name}"))
    }

    /// The subjects stored for the mailbox, newest first.
    fn subjects(&self, name: &str) -> Vec<String> {
        self.fx
            .storage
            .listing(self.mailbox(name).id)
            .into_iter()
            .map(|message| message.subject)
            .collect()
    }

    fn message(&self, mailbox: &str, subject: &str) -> MessageSummary {
        self.fx
            .storage
            .listing(self.mailbox(mailbox).id)
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap_or_else(|| panic!("no stored message {subject}"))
    }
}

fn upserted(events: &[Event]) -> Vec<MessageSummary> {
    events
        .iter()
        .flat_map(|event| match event {
            Event::MessagesUpserted(messages) => messages.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn removed(events: &[Event]) -> Vec<MessageId> {
    events
        .iter()
        .flat_map(|event| match event {
            Event::MessagesRemoved { ids } => ids.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn subjects_of(messages: &[MessageSummary]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message.subject.as_str())
        .collect()
}

fn inbox_with(rig: &Rig, subjects: &[&str]) {
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in subjects {
        rig.fx.server.deliver("INBOX", subject, unseen());
    }
}

#[test]
fn the_first_sync_stores_the_newest_window_and_the_servers_counts() {
    let mut rig = Rig::new(3);
    inbox_with(&rig, &["m1", "m2", "m3", "m4", "m5"]);
    rig.fx.server.set_flags("INBOX", 1, seen());

    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["m5", "m4", "m3"]);
    let events = rig.events();
    assert_eq!(events.len(), 2, "{events:?}");
    let arrived = upserted(&events);
    assert_eq!(subjects_of(&arrived), ["m3", "m4", "m5"]);
    let first = arrived.first().unwrap();
    assert_eq!(first.date, 1_764_583_380);
    assert_eq!(
        first.from,
        Some(person(Some("Sender 3"), "sender3@example.org"))
    );
    assert_eq!(first.to, vec![person(Some("Ada"), "ada@example.com")]);
    assert_eq!(first.account, rig.account);
    assert_eq!(first.preview, None);
    let Some(Event::MailboxesChanged { account, mailboxes }) = events.last() else {
        panic!("the round ends with the mailboxes: {events:?}");
    };
    assert_eq!(*account, rig.account);
    let [inbox] = mailboxes.as_slice() else {
        panic!("one mailbox: {mailboxes:?}");
    };
    assert_eq!(inbox.role, MailboxRole::Inbox);
    assert_eq!(inbox.path, ["INBOX"]);
    assert_eq!((inbox.total, inbox.unread), (5, 4));
}

#[test]
fn later_syncs_fetch_everything_that_arrived_since() {
    let mut rig = Rig::new(3);
    inbox_with(&rig, &["m1", "m2", "m3"]);
    rig.sync().unwrap();
    let before = rig.message("INBOX", "m3").id;
    rig.events();

    // More than the window arrives: none of it may be skipped.
    for subject in ["m4", "m5", "m6", "m7", "m8"] {
        rig.fx.server.deliver("INBOX", subject, unseen());
    }
    rig.sync().unwrap();

    let events = rig.events();
    assert_eq!(
        subjects_of(&upserted(&events)),
        ["m4", "m5", "m6", "m7", "m8"]
    );
    assert_eq!(rig.subjects("INBOX").len(), 8);
    assert_eq!(
        rig.message("INBOX", "m3").id,
        before,
        "stored messages keep their ids"
    );
    assert_eq!(rig.mailbox("INBOX").total, 8);

    rig.sync().unwrap();
    assert!(
        upserted(&rig.events()).is_empty(),
        "nothing arrived, nothing to announce"
    );
}

#[test]
fn messages_expunged_on_the_server_are_deleted() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1", "m2", "m3", "m4"]);
    rig.sync().unwrap();
    let doomed = rig.message("INBOX", "m2").id;
    rig.events();

    rig.fx.server.expunge("INBOX", 2);
    rig.sync().unwrap();

    let events = rig.events();
    assert_eq!(removed(&events), [doomed]);
    assert!(upserted(&events).is_empty());
    assert_eq!(rig.subjects("INBOX"), ["m4", "m3", "m1"]);
    assert_eq!(rig.mailbox("INBOX").total, 3);
}

#[test]
fn flags_changed_on_the_server_replace_the_stored_ones() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1", "m2"]);
    rig.sync().unwrap();
    assert_eq!(rig.mailbox("INBOX").unread, 2);
    rig.events();

    rig.fx.server.set_flags("INBOX", 2, seen());
    rig.sync().unwrap();

    let events = rig.events();
    let changed = upserted(&events);
    assert_eq!(subjects_of(&changed), ["m2"]);
    assert!(changed.first().unwrap().flags.seen);
    assert!(rig.message("INBOX", "m2").flags.seen);
    assert!(!rig.message("INBOX", "m1").flags.seen);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
}

#[test]
fn flags_changed_here_reach_the_server_before_it_can_overwrite_them() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1", "m2"]);
    rig.sync().unwrap();
    rig.events();

    // The person reads m2 here; meanwhile the server flags m1.
    let read = rig.message("INBOX", "m2");
    rig.fx
        .storage
        .clone()
        .set_flags(&[(read.id, seen())], true)
        .unwrap();
    rig.fx.server.set_flags(
        "INBOX",
        1,
        fluxmail_proto::MessageFlags {
            flagged: true,
            ..unseen()
        },
    );

    rig.sync().unwrap();

    assert_eq!(rig.fx.server.pushed(), [("INBOX".to_owned(), 2, seen())]);
    assert_eq!(rig.fx.server.flags_of("INBOX", 2), Some(seen()));
    assert!(
        rig.message("INBOX", "m2").flags.seen,
        "the server did not undo the read"
    );
    assert!(
        rig.message("INBOX", "m1").flags.flagged,
        "the server's change came in"
    );
    assert!(rig.fx.storage.dirty_ids(rig.account).is_empty());
    let changed = upserted(&rig.events());
    assert_eq!(
        subjects_of(&changed),
        ["m1"],
        "m2 never changed, so it is not announced"
    );
}

#[test]
fn a_new_uid_validity_replaces_everything_stored() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["old1", "old2", "old3"]);
    rig.sync().unwrap();
    let old_ids: Vec<_> = ["old1", "old2", "old3"]
        .iter()
        .map(|subject| rig.message("INBOX", subject).id)
        .collect();
    rig.events();

    rig.fx.server.renumber("INBOX", 2);
    rig.fx.server.deliver("INBOX", "new1", unseen());
    rig.fx.server.deliver("INBOX", "new2", unseen());
    rig.sync().unwrap();

    let events = rig.events();
    let mut gone = removed(&events);
    gone.sort();
    assert_eq!(gone, old_ids);
    let removal = events
        .iter()
        .position(|event| matches!(event, Event::MessagesRemoved { .. }))
        .unwrap();
    let arrival = events
        .iter()
        .position(|event| matches!(event, Event::MessagesUpserted(_)))
        .unwrap();
    assert!(
        removal < arrival,
        "stale messages go before the new ones come: {events:?}"
    );
    assert_eq!(rig.subjects("INBOX"), ["new2", "new1"]);
    assert!(rig.message("INBOX", "new1").id > *old_ids.last().unwrap());
    assert_eq!(rig.mailbox("INBOX").total, 2);

    // The new validity is remembered: the next round is incremental again.
    rig.fx.server.deliver("INBOX", "new3", unseen());
    rig.sync().unwrap();
    assert_eq!(subjects_of(&upserted(&rig.events())), ["new3"]);
}

#[test]
fn status_from_an_old_uid_epoch_cannot_seed_the_new_cursor() {
    let mut rig = Rig::new(10);
    rig.fx.server.set_list_status(false);
    rig.fx.server.offer(|features| {
        features.condstore = true;
        features.qresync = true;
    });
    inbox_with(&rig, &["old1", "old2", "old3"]);
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");

    rig.fx.server.renumber("INBOX", 2);
    rig.fx.server.deliver("INBOX", "new1", seen());
    rig.fx.server.lag_next_status("INBOX", before);
    rig.fx.server.lag_next_select("INBOX", 1, None);
    rig.sync_forced().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["new1"]);
    let stored = rig.stored_mailbox("INBOX");
    assert_eq!(stored.uid_validity, Some(2));
    assert_eq!(stored.status, None);

    rig.sync().unwrap();
    let recovered = rig.status_of("INBOX");
    assert_eq!(recovered.uid_validity, 2);
    assert_eq!(recovered.uid_next, Some(2));
    assert_eq!((recovered.exists, recovered.unseen), (1, 0));

    rig.fx.server.deliver("INBOX", "new2", unseen());
    rig.sync().unwrap();
    assert_eq!(rig.subjects("INBOX"), ["new2", "new1"]);
    assert_eq!(rig.status_of("INBOX").uid_next, Some(3));
}

#[test]
fn flags_changed_here_are_not_sent_to_a_mailbox_the_server_renumbered() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["old1", "old2"]);
    rig.fx.server.add_mailbox("Receipts", None);
    rig.fx.server.deliver("Receipts", "r1", unseen());
    // The session ends this round on Receipts: the push selects the inbox
    // again and learns its UIDVALIDITY.
    rig.sync().unwrap();
    let read = rig.message("INBOX", "old2");
    rig.fx
        .storage
        .clone()
        .set_flags(&[(read.id, seen())], true)
        .unwrap();
    rig.fx.server.renumber("INBOX", 2);
    rig.fx.server.deliver("INBOX", "new1", unseen());
    rig.fx.server.deliver("INBOX", "new2", unseen());
    rig.fx.server.clear_calls();

    rig.sync().unwrap();

    assert!(
        rig.fx.server.pushed().is_empty(),
        "uid 2 is another message since the renumbering: {:?}",
        rig.fx.server.pushed()
    );
    assert_eq!(rig.fx.server.flags_of("INBOX", 2), Some(unseen()));
    assert!(
        rig.fx.storage.dirty_ids(rig.account).is_empty(),
        "the stale change went with the stale messages"
    );
    assert_eq!(rig.subjects("INBOX"), ["new2", "new1"]);
}

#[test]
fn mailboxes_gone_from_the_server_are_deleted_with_their_messages() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["keep"]);
    rig.fx.server.add_mailbox("Old", None);
    rig.fx.server.deliver("Old", "a", unseen());
    rig.fx.server.deliver("Old", "b", unseen());
    rig.sync().unwrap();
    let doomed: Vec<_> = ["a", "b"]
        .iter()
        .map(|subject| rig.message("Old", subject).id)
        .collect();
    rig.events();

    rig.fx.server.remove_mailbox("Old");
    rig.sync().unwrap();

    let events = rig.events();
    let mut gone = removed(&events);
    gone.sort();
    assert_eq!(gone, doomed);
    let Some(Event::MailboxesChanged { mailboxes, .. }) = events.last() else {
        panic!("the round ends with the mailboxes: {events:?}");
    };
    assert_eq!(mailboxes.len(), 1);
    assert_eq!(rig.fx.storage.mailbox_list(rig.account).len(), 1);
    assert_eq!(rig.subjects("INBOX"), ["keep"]);
}

#[test]
fn roles_come_from_the_server_else_from_the_folder_name() {
    let mut rig = Rig::new(10);
    let server = &rig.fx.server;
    server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    server.add_container("[Gmail]");
    // An attribute wins over a name that says otherwise.
    server.add_mailbox("[Gmail]/Spam", Some(MailboxRole::Junk));
    server.add_mailbox("Archive", Some(MailboxRole::Trash));
    server.add_mailbox("Sent Items", None);
    server.add_mailbox("草稿箱", None);
    server.add_mailbox("已发送", None);
    server.add_mailbox("INBOX/deleted messages", None);
    server.add_mailbox("Receipts", None);

    rig.sync().unwrap();

    let roles: Vec<_> = rig
        .fx
        .storage
        .mailbox_list(rig.account)
        .into_iter()
        .map(|mailbox| (mailbox.path.join("/"), mailbox.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("INBOX", MailboxRole::Inbox),
            ("[Gmail]", MailboxRole::Other),
            ("[Gmail]/Spam", MailboxRole::Junk),
            ("Archive", MailboxRole::Trash),
            ("Sent Items", MailboxRole::Sent),
            ("草稿箱", MailboxRole::Drafts),
            ("已发送", MailboxRole::Sent),
            ("INBOX/deleted messages", MailboxRole::Trash),
            ("Receipts", MailboxRole::Other),
        ]
        .map(|(path, role)| (path.to_owned(), role))
    );
    assert!(
        !rig.fx.server.selected().contains(&"[Gmail]".to_owned()),
        "a folder that only holds others cannot be selected"
    );
}

#[test]
fn a_name_the_server_lists_twice_is_one_mailbox_and_shifts_none_after_it() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    // The inbox again, then a folder that cannot be selected, then a
    // mailbox: paired by position, each would take its predecessor's
    // listing.
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.add_container("Folders");
    rig.fx.server.add_mailbox("Receipts", None);
    rig.fx.server.deliver("Receipts", "r1", unseen());

    rig.sync().unwrap();

    let paths: Vec<_> = rig
        .fx
        .storage
        .mailbox_list(rig.account)
        .into_iter()
        .map(|mailbox| mailbox.path.join("/"))
        .collect();
    assert_eq!(paths, ["INBOX", "Folders", "Receipts"]);
    assert_eq!(rig.subjects("INBOX"), ["m1"]);
    assert_eq!(rig.subjects("Receipts"), ["r1"]);
    assert_eq!(rig.fx.server.selected(), ["INBOX", "Receipts"]);
}

#[test]
fn a_mailbox_the_server_refuses_does_not_stop_the_others() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["first"]);
    rig.fx.server.add_mailbox("Broken", None);
    rig.fx.server.add_mailbox("Later", None);
    rig.fx.server.deliver("Later", "after", unseen());
    rig.fx.server.refuse_select("Broken");

    let error = rig.sync().unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Protocol),
        "{error:?}"
    );
    assert_eq!(rig.subjects("INBOX"), ["first"]);
    assert_eq!(rig.subjects("Later"), ["after"]);
    assert!(
        matches!(rig.events().last(), Some(Event::MailboxesChanged { .. })),
        "what was synced is announced"
    );
}

#[test]
fn an_unreachable_server_ends_the_round_and_changes_nothing() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    rig.sync().unwrap();
    rig.events();

    rig.fx.server.deliver("INBOX", "m2", unseen());
    rig.fx.server.set_unreachable(true);
    let error = rig.sync().unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable),
        "{error:?}"
    );
    assert!(rig.events().is_empty());
    assert_eq!(rig.subjects("INBOX"), ["m1"]);
}

#[test]
fn a_failure_after_list_status_leaves_the_cursor_for_retry() {
    let mut rig = Rig::new(10);
    rig.fx.server.set_list_status(true);
    inbox_with(&rig, &["m1"]);
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");
    rig.events();

    rig.fx.server.deliver("INBOX", "m2", unseen());
    rig.fx.server.break_after_listing();
    let error = rig.sync().unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable),
        "{error:?}"
    );
    assert_eq!(rig.status_of("INBOX"), before);
    assert_eq!(rig.subjects("INBOX"), ["m1"]);

    rig.fx.server.set_unreachable(false);
    rig.sync_only(&["INBOX"]).unwrap();
    assert_eq!(rig.subjects("INBOX"), ["m2", "m1"]);
    assert_eq!(rig.status_of("INBOX").uid_next, Some(3));
}

#[test]
fn a_round_that_fails_midway_still_announces_the_mailboxes_it_stored() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    rig.fx.server.break_after_listing();

    let error = rig.sync().unwrap_err();

    assert!(matches!(&error, Error::Remote(_)), "{error:?}");
    let events = rig.events();
    let [Event::MailboxesChanged { mailboxes, .. }] = events.as_slice() else {
        panic!("the mailbox list went out: {events:?}");
    };
    assert_eq!(mailboxes.len(), 1);
}

#[test]
fn an_empty_listing_is_a_failed_answer_not_a_reason_to_delete() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    rig.sync().unwrap();
    rig.events();

    rig.fx.server.remove_mailbox("INBOX");
    let error = rig.sync().unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Protocol),
        "{error:?}"
    );
    assert_eq!(rig.subjects("INBOX"), ["m1"]);
    assert!(rig.events().is_empty());
}

#[test]
fn a_stopped_account_stores_and_announces_nothing() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    rig.signals.stop();

    let error = rig.sync().unwrap_err();

    assert!(matches!(error, Error::SyncStopped), "{error:?}");
    assert!(rig.fx.storage.mailbox_list(rig.account).is_empty());
    assert!(rig.events().is_empty());
}

/// Every combination of what a server may offer for telling a mailbox
/// changed: (LIST-STATUS, CONDSTORE).
const SERVERS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

fn flagged() -> MessageFlags {
    MessageFlags {
        flagged: true,
        ..unseen()
    }
}

/// An account with an inbox of `m1` and `m2` and a folder `Receipts` of
/// `r1`, synced once; what that round said and did is forgotten.
fn settled(list_status: bool, condstore: bool) -> Rig {
    let mut rig = Rig::new(10);
    rig.fx.server.set_list_status(list_status);
    rig.fx.server.set_condstore(condstore);
    inbox_with(&rig, &["m1", "m2"]);
    rig.fx.server.add_mailbox("Receipts", None);
    rig.fx.server.deliver("Receipts", "r1", unseen());
    rig.sync().unwrap();
    rig.events();
    rig.fx.server.clear_calls();
    rig
}

fn count(calls: &[Call], wanted: impl Fn(&Call) -> bool) -> usize {
    calls.iter().filter(|call| wanted(call)).count()
}

#[test]
fn mailboxes_whose_status_did_not_change_cost_no_selection_and_no_write() {
    for (list_status, condstore) in SERVERS {
        let mut rig = settled(list_status, condstore);
        let writes = rig.fx.storage.writes();

        rig.sync().unwrap();

        let calls = rig.fx.server.calls();
        let server = format!("LIST-STATUS {list_status}, CONDSTORE {condstore}: {calls:?}");
        // Without LIST-STATUS each mailbox's status is asked for; with it
        // the listing carries them.
        let statuses = count(&calls, |call| matches!(call, Call::Status(_)));
        assert_eq!(statuses, if list_status { 0 } else { 2 }, "{server}");
        assert_eq!(
            calls.len(),
            1 + statuses,
            "the listing and the statuses, nothing else: {server}"
        );
        assert!(
            rig.events().is_empty(),
            "nothing changed, nothing announced: {server}"
        );
        assert_eq!(rig.fx.storage.writes(), writes, "{server}");
    }
}

#[test]
fn only_the_mailbox_that_changed_is_selected() {
    for (list_status, condstore) in SERVERS {
        let mut rig = settled(list_status, condstore);
        rig.fx.server.deliver("Receipts", "r2", unseen());

        rig.sync().unwrap();

        let server = format!("LIST-STATUS {list_status}, CONDSTORE {condstore}");
        assert_eq!(rig.fx.server.selected(), ["Receipts"], "{server}");
        let events = rig.events();
        assert_eq!(subjects_of(&upserted(&events)), ["r2"], "{server}");
        let Some(Event::MailboxesChanged { mailboxes, .. }) = events.last() else {
            panic!("the new count is announced: {events:?}");
        };
        let totals: Vec<_> = mailboxes
            .iter()
            .map(|mailbox| (mailbox.name(), mailbox.total))
            .collect();
        assert_eq!(totals, [("INBOX", 2), ("Receipts", 2)], "{server}");
    }
}

#[test]
fn without_condstore_a_flag_only_change_waits_for_the_flag_check_round() {
    for list_status in [false, true] {
        let mut rig = settled(list_status, false);
        // `\Flagged` moves no count and no uid: no status shows it.
        rig.fx.server.set_flags("INBOX", 1, flagged());

        rig.sync().unwrap();

        assert!(
            !rig.message("INBOX", "m1").flags.flagged,
            "LIST-STATUS {list_status}"
        );
        assert!(rig.fx.server.selected().is_empty());

        rig.sync_checking_flags().unwrap();

        assert!(
            rig.message("INBOX", "m1").flags.flagged,
            "LIST-STATUS {list_status}"
        );
        assert_eq!(rig.fx.server.selected(), ["INBOX", "Receipts"]);
        let events = rig.events();
        assert_eq!(subjects_of(&upserted(&events)), ["m1"]);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::MailboxesChanged { .. })),
            "no count moved: {events:?}"
        );
        assert_eq!(
            count(&rig.fx.server.calls(), |call| matches!(
                call,
                Call::FetchFrom(_) | Call::FetchNewest(_)
            )),
            0,
            "the next uid says nothing arrived"
        );
    }
}

#[test]
fn with_condstore_a_flag_change_shows_in_an_ordinary_round_and_fetches_only_changes() {
    for list_status in [false, true] {
        let mut rig = settled(list_status, true);
        let since = rig.status_of("INBOX").highest_mod_seq.unwrap();
        rig.fx.server.set_flags("INBOX", 1, flagged());

        rig.sync().unwrap();

        let calls = rig.fx.server.calls();
        assert_eq!(rig.fx.server.selected(), ["INBOX"], "{calls:?}");
        assert!(
            calls.contains(&Call::FetchFlags {
                uids: 1..=2,
                changed_since: Some(since)
            }),
            "{calls:?}"
        );
        assert_eq!(
            count(&calls, |call| matches!(
                call,
                Call::FetchFrom(_) | Call::FetchNewest(_) | Call::SearchUids(_)
            )),
            0,
            "nothing arrived and nothing was expunged: {calls:?}"
        );
        assert!(rig.message("INBOX", "m1").flags.flagged);
        assert_eq!(subjects_of(&upserted(&rig.events())), ["m1"]);
        assert!(
            rig.status_of("INBOX").highest_mod_seq > Some(since),
            "the new mod-sequence is what the next round compares with"
        );
    }
}

#[test]
fn condstore_rechecks_unseen_even_when_the_mod_sequence_matches() {
    let mut rig = settled(false, true);
    let before = rig.status_of("INBOX");
    rig.fx.server.set_flags("INBOX", 1, seen());
    // STATUS precedes the change in this observation, but SELECT and FETCH
    // see it. The stored UNSEEN still comes from STATUS.
    rig.fx.server.lag_next_status("INBOX", before);
    rig.sync_forced().unwrap();
    let mixed = rig.status_of("INBOX");
    assert!(mixed.highest_mod_seq > before.highest_mod_seq);
    assert_eq!(mixed.unseen, 2);
    assert!(rig.message("INBOX", "m1").flags.seen);
    rig.fx.server.clear_calls();

    rig.sync().unwrap();

    assert_eq!(rig.fx.server.selected(), ["INBOX"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
    rig.fx.server.clear_calls();
    rig.sync().unwrap();
    assert!(rig.fx.server.selected().is_empty());
}

#[test]
fn a_status_mod_sequence_ahead_of_select_does_not_commit_a_checkpoint() {
    for qresync in [false, true] {
        let mut rig = settled(false, true);
        rig.fx.server.offer(|features| features.qresync = qresync);
        let before = rig.status_of("INBOX");
        rig.fx.server.set_flags("INBOX", 1, flagged());
        rig.fx.server.lag_next_status(
            "INBOX",
            MailboxStatus {
                highest_mod_seq: Some(u64::MAX),
                ..before
            },
        );

        rig.sync().unwrap();

        assert_eq!(rig.status_of("INBOX"), before);
        assert!(rig.message("INBOX", "m1").flags.flagged);
        assert!(rig.fx.server.calls().contains(&Call::FetchFlags {
            uids: 1..=2,
            changed_since: None,
        }));

        rig.sync().unwrap();
        assert!(rig.status_of("INBOX").highest_mod_seq > before.highest_mod_seq);
    }
}

#[test]
fn condstore_matches_keyword_case_and_repairs_legacy_duplicates() {
    let mut rig = settled(false, true);
    let update = |add: &[&str], remove: &[&str]| FlagUpdate {
        uid: 1,
        add_keywords: add.iter().map(|name| (*name).to_owned()).collect(),
        remove_keywords: remove.iter().map(|name| (*name).to_owned()).collect(),
        ..FlagUpdate::default()
    };
    rig.session.enter("INBOX").unwrap();
    let search = fluxmail_proto::SearchCriteria {
        keyword: Some("$JUNK".to_owned()),
        ..fluxmail_proto::SearchCriteria::default()
    };
    rig.session.store_flags(&[update(&["$junk"], &[])]).unwrap();
    assert_eq!(rig.session.search(&search).unwrap(), [1]);
    rig.sync().unwrap();
    let message = rig.message("INBOX", "m1");
    assert_eq!(message.keywords, ["$junk"]);
    rig.events();

    rig.session.enter("INBOX").unwrap();
    rig.session
        .store_flags(&[update(&[], &["$junk"]), update(&["$Junk"], &[])])
        .unwrap();
    rig.sync().unwrap();
    assert!(upserted(&rig.events()).is_empty());
    assert_eq!(rig.message("INBOX", "m1").keywords, ["$junk"]);

    rig.fx
        .storage
        .set_keywords(
            &[(message.id, ["$junk", "$Junk"].map(str::to_owned).into())],
            true,
        )
        .unwrap();
    rig.fx
        .storage
        .set_flags(&[(message.id, flagged())], true)
        .unwrap();
    rig.fx.server.set_flags("INBOX", 1, flagged());
    rig.fx.server.clear_calls();
    rig.sync().unwrap();
    assert!(rig.fx.storage.dirty_ids(rig.account).is_empty());
    assert_eq!(rig.message("INBOX", "m1").keywords, ["$Junk"]);
    assert!(rig.message("INBOX", "m1").flags.flagged);
    assert!(
        rig.fx
            .server
            .calls()
            .iter()
            .all(|call| !matches!(call, Call::Keywords { .. })),
        "a settled keyword must not be cleared and re-added"
    );
}

#[test]
fn with_condstore_arrivals_and_flag_changes_need_no_search_for_expunges() {
    let mut rig = settled(false, true);
    let since = rig.status_of("INBOX").highest_mod_seq.unwrap();
    rig.fx.server.deliver("INBOX", "m3", unseen());
    rig.fx.server.set_flags("INBOX", 1, flagged());

    rig.sync().unwrap();

    let calls = rig.fx.server.calls();
    assert!(calls.contains(&Call::FetchFrom(3)), "{calls:?}");
    assert!(
        calls.contains(&Call::FetchFlags {
            uids: 1..=2,
            changed_since: Some(since)
        }),
        "{calls:?}"
    );
    assert_eq!(
        count(&calls, |call| matches!(call, Call::SearchUids(_))),
        0,
        "{calls:?}"
    );
    assert_eq!(subjects_of(&upserted(&rig.events())), ["m3", "m1"]);
}

#[test]
fn with_condstore_an_expunge_is_found_by_searching_the_window() {
    let mut rig = settled(false, true);
    let doomed = rig.message("INBOX", "m1").id;
    rig.fx.server.expunge("INBOX", 1);

    rig.sync().unwrap();

    let calls = rig.fx.server.calls();
    assert!(calls.contains(&Call::SearchUids(1..=2)), "{calls:?}");
    assert_eq!(removed(&rig.events()), [doomed]);
    assert_eq!(rig.subjects("INBOX"), ["m2"]);
}

#[test]
fn with_condstore_an_expunge_hidden_by_an_arrival_of_the_same_count_is_still_found() {
    let mut rig = settled(true, true);
    let doomed = rig.message("INBOX", "m1").id;
    rig.fx.server.expunge("INBOX", 1);
    rig.fx.server.deliver("INBOX", "m3", unseen());
    assert_eq!(rig.status_of("INBOX").exists, 2, "the count did not move");

    rig.sync().unwrap();

    let events = rig.events();
    assert_eq!(removed(&events), [doomed]);
    assert_eq!(subjects_of(&upserted(&events)), ["m3"]);
    assert_eq!(rig.subjects("INBOX"), ["m3", "m2"]);
}

#[test]
fn with_condstore_a_message_that_arrived_during_a_round_does_not_hide_a_later_expunge() {
    let mut rig = settled(false, true);
    let doomed = rig.message("INBOX", "m1").id;
    rig.fx.server.deliver("INBOX", "m3", unseen());
    // m4 comes after the round selected the inbox and before it fetches the
    // new messages: the count the selection reported lacks it.
    rig.fx
        .server
        .deliver_after_next_select("INBOX", "m4", unseen());
    rig.sync().unwrap();
    assert_eq!(rig.subjects("INBOX"), ["m4", "m3", "m2", "m1"]);
    rig.events();

    rig.fx.server.expunge("INBOX", 1);
    rig.sync().unwrap();

    assert_eq!(removed(&rig.events()), [doomed]);
    assert_eq!(rig.subjects("INBOX"), ["m4", "m3", "m2"]);
}

#[test]
fn flags_changed_here_go_out_in_one_store_per_mailbox() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1", "m2", "m3"]);
    rig.fx.server.add_mailbox("Receipts", None);
    rig.fx.server.deliver("Receipts", "r1", unseen());
    rig.fx.server.deliver("Receipts", "r2", unseen());
    rig.sync().unwrap();
    let read: Vec<_> = [
        ("INBOX", "m1"),
        ("INBOX", "m3"),
        ("Receipts", "r1"),
        ("Receipts", "r2"),
    ]
    .map(|(mailbox, subject)| (rig.message(mailbox, subject).id, seen()))
    .to_vec();
    rig.fx.storage.clone().set_flags(&read, true).unwrap();
    rig.fx.server.clear_calls();

    rig.sync().unwrap();

    let stores: Vec<_> = rig
        .fx
        .server
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::Store { .. }))
        .collect();
    assert_eq!(
        stores,
        [
            Call::Store {
                remote: "INBOX".to_owned(),
                changes: vec![(1, seen()), (3, seen())],
            },
            Call::Store {
                remote: "Receipts".to_owned(),
                changes: vec![(1, seen()), (2, seen())],
            },
        ]
    );
    assert!(rig.fx.storage.dirty_ids(rig.account).is_empty());
}

#[test]
fn what_was_pushed_is_not_announced_back_and_settles_the_mailbox() {
    for condstore in [false, true] {
        let mut rig = settled(false, condstore);
        let read = rig.message("INBOX", "m2");
        rig.fx
            .storage
            .clone()
            .set_flags(&[(read.id, seen())], true)
            .unwrap();

        rig.sync().unwrap();

        assert_eq!(rig.fx.server.flags_of("INBOX", 2), Some(seen()));
        assert!(
            upserted(&rig.events()).is_empty(),
            "CONDSTORE {condstore}: the server echoes the stored flags"
        );
        rig.fx.server.clear_calls();
        rig.sync().unwrap();
        assert!(
            rig.fx.server.selected().is_empty(),
            "CONDSTORE {condstore}: the push moved the status, and the round recorded it"
        );
    }
}

#[test]
fn a_mailbox_round_syncs_that_mailbox_without_listing_the_others() {
    let mut rig = settled(true, false);
    rig.fx.server.deliver("INBOX", "m3", unseen());
    rig.fx.server.deliver("Receipts", "r2", unseen());

    rig.sync_only(&["INBOX"]).unwrap();

    let calls = rig.fx.server.calls();
    assert_eq!(count(&calls, |call| *call == Call::List), 0, "{calls:?}");
    assert_eq!(rig.fx.server.selected(), ["INBOX"]);
    assert_eq!(subjects_of(&upserted(&rig.events())), ["m3"]);
    assert_eq!(rig.subjects("Receipts"), ["r1"]);
    assert_eq!(rig.mailbox("INBOX").total, 3);

    // The other mailbox is still found changed by the next full round.
    rig.sync().unwrap();
    assert_eq!(rig.subjects("Receipts"), ["r2", "r1"]);
}

#[test]
fn a_push_round_sends_the_flags_and_asks_nothing_else() {
    let mut rig = settled(false, true);
    let read = rig.message("INBOX", "m1");
    rig.fx
        .storage
        .clone()
        .set_flags(&[(read.id, seen())], true)
        .unwrap();

    rig.run(&Scope::Only(Vec::new())).unwrap();

    assert_eq!(
        rig.fx.server.calls(),
        [
            Call::Select("INBOX".to_owned()),
            Call::FetchFlags {
                uids: 1..=1,
                changed_since: None,
            },
            Call::Store {
                remote: "INBOX".to_owned(),
                changes: vec![(1, seen())],
            },
        ]
    );
    assert!(rig.fx.storage.dirty_ids(rig.account).is_empty());
    assert!(rig.events().is_empty());
}

#[test]
fn a_round_the_caller_ends_stops_between_mailboxes_and_still_announces() {
    let mut rig = Rig::new(10);
    inbox_with(&rig, &["m1"]);
    rig.fx.server.add_mailbox("Receipts", None);
    rig.fx.server.deliver("Receipts", "r1", unseen());
    let mut pauses = 0;

    let outcome = rig.run_between(
        &Scope::Full {
            flag_check: false,
            force_fetch: false,
        },
        &mut |_| {
            pauses += 1;
            // Before the listing, the inbox and the folder.
            if pauses > 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    );

    outcome.unwrap();
    assert_eq!(rig.subjects("INBOX"), ["m1"]);
    assert!(rig.subjects("Receipts").is_empty());
    assert!(
        matches!(rig.events().last(), Some(Event::MailboxesChanged { .. })),
        "what was stored is announced"
    );
}

fn with_prefetch(sync_window: u32) -> Rig {
    Rig::with(EngineOptions {
        prefetch_bytes: 1_000,
        ..manual_sync(sync_window)
    })
}

/// The uids the server was asked to hand over whole, in order.
fn downloaded(rig: &Rig) -> Vec<Uid> {
    rig.fx
        .server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::FetchRaw(uid) => Some(uid),
            _ => None,
        })
        .collect()
}

#[test]
fn a_prefetch_pass_previews_light_messages_newest_first_and_marks_nothing_seen() {
    let mut rig = with_prefetch(10);
    inbox_with(&rig, &["m1", "m2", "m3"]);
    let heavy = format!("Subject: heavy\r\n\r\n{}", "x".repeat(2_000));
    rig.fx
        .server
        .deliver_raw("INBOX", heavy.as_bytes(), unseen());
    rig.sync().unwrap();
    rig.events();
    assert_eq!(rig.message("INBOX", "m1").preview, None);

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();

    assert_eq!(
        downloaded(&rig),
        [3, 2, 1],
        "the heavy one stays on the server"
    );
    for (uid, subject) in [(1, "m1"), (2, "m2"), (3, "m3")] {
        let message = rig.message("INBOX", subject);
        assert_eq!(
            message.preview.as_deref(),
            Some(format!("Body of {subject}").as_str())
        );
        assert!(!message.flags.seen);
        assert_eq!(rig.fx.server.flags_of("INBOX", uid), Some(unseen()));
    }
    assert_eq!(rig.message("INBOX", "heavy").preview, None);
    let announced = upserted(&rig.events());
    assert_eq!(subjects_of(&announced), ["m3", "m2", "m1"]);
    assert!(announced.iter().all(|message| message.preview.is_some()));

    rig.fx.server.clear_calls();
    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();
    assert!(
        downloaded(&rig).is_empty(),
        "what was previewed is not downloaded again"
    );
}

#[test]
fn a_prefetch_pass_asks_before_each_download_and_stops_when_told_to() {
    let mut rig = with_prefetch(10);
    inbox_with(&rig, &["m1", "m2", "m3"]);
    rig.sync().unwrap();
    let mut asked = 0;

    rig.prefetch(&mut |_| {
        asked += 1;
        if asked > 2 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap();

    assert_eq!(asked, 3);
    assert_eq!(downloaded(&rig), [3, 2]);
    assert_eq!(rig.message("INBOX", "m1").preview, None);

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();
    assert_eq!(
        downloaded(&rig),
        [3, 2, 1],
        "the next pass takes up the rest"
    );
}

#[test]
fn a_prefetch_pass_leaves_a_server_that_gives_previews_alone() {
    let mut rig = with_prefetch(10);
    rig.fx.server.offer(|features| features.preview = true);
    inbox_with(&rig, &["m1"]);
    rig.sync().unwrap();

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();

    assert!(downloaded(&rig).is_empty());
}

#[test]
fn a_prefetch_pass_is_off_with_a_zero_cap() {
    let mut rig = Rig::with(EngineOptions {
        prefetch_bytes: 0,
        ..manual_sync(10)
    });
    inbox_with(&rig, &["m1"]);
    rig.sync().unwrap();

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();

    assert!(downloaded(&rig).is_empty());
}

#[test]
fn a_prefetch_pass_skips_the_message_gone_or_kept_since_it_was_listed() {
    let mut rig = with_prefetch(10);
    inbox_with(&rig, &["m1", "m2", "m3", "m4"]);
    rig.sync().unwrap();
    rig.fx.server.expunge("INBOX", 3);
    let kept = rig.message("INBOX", "m2").id;
    let mut storage = rig.fx.storage.clone();
    let mut asked = 0;

    // The newest is m4, then m3 (expunged), m2, m1. A person opens m2
    // after the pass has listed it, and before it came to it.
    rig.prefetch(&mut |_| {
        asked += 1;
        if asked == 3 {
            storage
                .set_message_body(kept, b"Subject: m2\r\n\r\nRead".to_vec(), "Read".to_owned())
                .unwrap();
        }
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(downloaded(&rig), [4, 3, 1]);
    assert_eq!(
        rig.message("INBOX", "m4").preview.as_deref(),
        Some("Body of m4")
    );
    assert_eq!(rig.message("INBOX", "m3").preview, None);
    assert_eq!(rig.message("INBOX", "m2").preview.as_deref(), Some("Read"));
    assert_eq!(
        rig.message("INBOX", "m1").preview.as_deref(),
        Some("Body of m1")
    );
}

#[test]
fn a_prefetch_pass_pages_through_storage_and_is_capped() {
    let total = PASS + BATCH / 2;
    let mut rig = with_prefetch(total);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for n in 0..total {
        rig.fx.server.deliver("INBOX", &format!("m{n}"), unseen());
    }
    rig.sync().unwrap();

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();
    let first = downloaded(&rig);
    assert_eq!(first.len(), usize::try_from(PASS).unwrap());

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();
    let mut all = downloaded(&rig);
    assert_eq!(all.len(), usize::try_from(total).unwrap(), "{all:?}");
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), usize::try_from(total).unwrap(), "none twice");
    let listed = rig.fx.storage.listing(rig.mailbox("INBOX").id);
    assert_eq!(listed.len(), usize::try_from(total).unwrap());
    assert!(listed.iter().all(|message| message.preview.is_some()));
}

#[test]
fn a_prefetch_pass_visits_the_inbox_before_other_folders_and_not_the_trash() {
    let mut rig = with_prefetch(10);
    rig.fx
        .server
        .add_mailbox("Archive", Some(MailboxRole::Archive));
    rig.fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("Archive", "old", unseen());
    rig.fx.server.deliver("Trash", "gone", unseen());
    rig.fx.server.deliver("INBOX", "new", unseen());
    rig.sync().unwrap();
    let mut asked = 0;

    rig.prefetch(&mut |_| {
        asked += 1;
        if asked > 1 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap();

    assert_eq!(
        rig.message("INBOX", "new").preview.as_deref(),
        Some("Body of new")
    );
    assert_eq!(rig.message("Archive", "old").preview, None);

    rig.prefetch(&mut |_| ControlFlow::Continue(())).unwrap();

    assert_eq!(
        rig.message("Archive", "old").preview.as_deref(),
        Some("Body of old")
    );
    assert_eq!(rig.message("Trash", "gone").preview, None);
}

#[test]
fn a_lagging_select_uid_next_still_fetches_new_arrivals() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    assert_eq!(rig.mailbox("INBOX").unread, 0);

    rig.fx.server.deliver("INBOX", "new", unseen());
    // STATUS sees the new arrival (exists=2, uid_next=3, unseen=1), while
    // SELECT lags behind with the previous exists=1, uid_next=2.
    rig.fx.server.lag_next_select("INBOX", 1, Some(2));
    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["new", "old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
    let status = rig.status_of("INBOX");
    assert_eq!(status.exists, 2);
    assert_eq!(status.uid_next, Some(3));
    assert_eq!(status.unseen, 1);
}

#[test]
fn an_empty_fetch_after_growth_defers_status_and_retries_next_round() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");

    // Case 1: SELECT agrees with STATUS (exists grew), but UID FETCH returns empty.
    rig.fx.server.deliver("INBOX", "new", unseen());
    rig.fx.server.hide_next_fetch_from("INBOX");
    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 0);
    assert_eq!(rig.status_of("INBOX"), before);

    // Case 2: SELECT also lags STATUS, and UID FETCH returns empty.
    rig.fx
        .server
        .lag_next_select("INBOX", before.exists, before.uid_next);
    rig.fx.server.hide_next_fetch_from("INBOX");
    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 0);
    assert_eq!(rig.status_of("INBOX"), before);

    // Next round retries automatically and fetches the arrival.
    rig.sync().unwrap();
    assert_eq!(rig.subjects("INBOX"), ["new", "old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
}

#[test]
fn an_incomplete_nonempty_fetch_keeps_its_retry_point_and_applies_expunges() {
    for (reported_in_status, condstore) in SERVERS {
        let mut rig = settled(false, condstore);
        let before = rig.status_of("INBOX");
        let doomed = rig.message("INBOX", "m1").id;
        rig.fx.server.expunge("INBOX", 1);
        rig.fx.server.deliver("INBOX", "m3", unseen());
        // One report claims at least two arrivals, but FETCH accounts for one.
        if reported_in_status {
            rig.fx.server.lag_next_status(
                "INBOX",
                MailboxStatus {
                    exists: 4,
                    uid_next: Some(5),
                    ..before
                },
            );
        } else {
            rig.fx.server.lag_next_select("INBOX", 4, Some(5));
        }

        rig.sync().unwrap();

        assert_eq!(rig.status_of("INBOX"), before);
        assert_eq!(rig.subjects("INBOX"), ["m2"]);
        let events = rig.events();
        assert_eq!(removed(&events), [doomed]);
        assert!(upserted(&events).is_empty());

        rig.sync().unwrap();

        assert_eq!(rig.subjects("INBOX"), ["m3", "m2"]);
        assert_eq!(rig.status_of("INBOX").uid_next, Some(4));
    }
}

#[test]
fn an_expunged_arrival_still_advances_uid_next() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");

    let gone = rig.fx.server.deliver("INBOX", "transient", unseen());
    rig.fx.server.expunge("INBOX", gone);
    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 0);
    let after = rig.status_of("INBOX");
    assert_eq!(after.exists, before.exists);
    assert_eq!(after.uid_next, Some(gone + 1));

    // Recorded status matches STATUS now, so the next round does not SELECT.
    let selects_before = rig
        .fx
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::Select(_)))
        .count();
    rig.sync().unwrap();
    let selects_after = rig
        .fx
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::Select(_)))
        .count();
    assert_eq!(selects_after, selects_before);
}

#[test]
fn lagging_same_epoch_snapshots_do_not_move_uid_next_backward() {
    let mut rig = Rig::new(10);
    rig.fx.server.set_list_status(false);
    inbox_with(&rig, &["old"]);
    rig.sync().unwrap();
    let lagging = rig.status_of("INBOX");

    let gone = rig.fx.server.deliver("INBOX", "transient", unseen());
    rig.fx.server.expunge("INBOX", gone);
    rig.sync().unwrap();
    assert_eq!(rig.status_of("INBOX").uid_next, Some(gone + 1));

    rig.fx.server.lag_next_status("INBOX", lagging);
    rig.fx
        .server
        .lag_next_select("INBOX", lagging.exists, lagging.uid_next);
    rig.sync_forced().unwrap();
    assert_eq!(rig.subjects("INBOX"), ["old"]);
    assert_eq!(rig.status_of("INBOX").uid_next, Some(gone + 1));
}

#[test]
fn marking_an_existing_message_unread_without_arrivals_records_unseen() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    assert_eq!(rig.mailbox("INBOX").unread, 0);

    rig.fx.server.set_flags("INBOX", uid, unseen());
    rig.sync().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
    assert!(!rig.message("INBOX", "old").flags.seen);
}

#[test]
fn a_mailbox_round_without_condstore_fetches_arrivals_even_when_status_lags() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");

    rig.fx.server.deliver("INBOX", "new", unseen());
    // IDLE woke the worker for INBOX, while the server's STATUS still returns
    // the pre-arrival snapshot.
    rig.fx.server.lag_next_status("INBOX", before);
    rig.sync_only(&["INBOX"]).unwrap();

    assert_eq!(rig.subjects("INBOX"), ["new", "old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
}

#[test]
fn a_mailbox_round_without_condstore_picks_up_non_seen_flag_changes() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();

    let mut flagged = seen();
    flagged.flagged = true;
    rig.fx.server.set_flags("INBOX", uid, flagged);
    rig.sync_only(&["INBOX"]).unwrap();

    assert!(rig.message("INBOX", "old").flags.flagged);
}

#[test]
fn manual_refresh_fetches_new_arrivals_even_when_status_and_select_counters_lag() {
    let mut rig = Rig::new(10);
    rig.fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    rig.fx.server.deliver("INBOX", "old", seen());
    rig.sync().unwrap();
    let before = rig.status_of("INBOX");

    rig.fx.server.deliver("INBOX", "new", unseen());
    // Both STATUS and SELECT lag with the pre-arrival exists/uid_next/unseen
    // (e.g. QQ Mail XMIMAP4Server lagging UIDNEXT + stale snapshot).
    rig.fx.server.lag_next_status("INBOX", before);
    rig.fx
        .server
        .lag_next_select("INBOX", before.exists, before.uid_next);
    rig.sync_forced().unwrap();

    assert_eq!(rig.subjects("INBOX"), ["new", "old"]);
    assert_eq!(rig.mailbox("INBOX").unread, 1);
}
