use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, AccountSync, AuthVerdict, Command, Event, JunkFilter, MailboxRole, MessageId,
    MessageMove, Query, ReportedAuthentication, Response, SyncState, UndoOutcome,
};

use super::tokens_of;
use crate::engine::rig::{Rig, is_idle, new_mail, server, undo};
use crate::testing::{FakeMailAuth, unseen};
use crate::{Error, JunkModel, Storage, TokenCounts};

const SPAM_SUBJECT: &str = "Claim your free prize";
const HAM_SUBJECT: &str = "Project meeting agenda";

fn message(from: &str, subject: &str, body: &str) -> Vec<u8> {
    format!("From: {from}\r\nTo: ada@example.com\r\nSubject: {subject}\r\n\r\n{body}\r\n")
        .into_bytes()
}

fn spam() -> Vec<u8> {
    message(
        "Lottery <offers@lottery-deals.example>",
        SPAM_SUBJECT,
        "You are a winner",
    )
}

fn ham() -> Vec<u8> {
    message(
        "Team <team@work.example>",
        HAM_SUBJECT,
        "The agenda is attached",
    )
}

/// A synced account whose inbox holds `spam_count` junk-looking and
/// `ham_count` ordinary unread messages, and whose server has a junk folder
/// when `junk_folder`.
fn rig_with(spam_count: usize, ham_count: usize, junk_folder: bool) -> Rig {
    let fx = server();
    if junk_folder {
        fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    }
    for _ in 0..spam_count {
        fx.server.deliver_raw("INBOX", &spam(), unseen());
    }
    for _ in 0..ham_count {
        fx.server.deliver_raw("INBOX", &ham(), unseen());
    }
    Rig::new(fx)
}

fn rig_with_mail(spam_count: usize, ham_count: usize) -> Rig {
    rig_with(spam_count, ham_count, true)
}

fn ids_of(rig: &Rig, mailbox: &str, subject: &str) -> Vec<MessageId> {
    let mailbox = rig.mailbox(mailbox).id;
    rig.messages(mailbox)
        .into_iter()
        .filter(|message| message.subject == subject)
        .map(|message| message.id)
        .collect()
}

fn ids_in(rig: &Rig, mailbox: &str) -> HashSet<MessageId> {
    let mailbox = rig.mailbox(mailbox).id;
    rig.messages(mailbox)
        .into_iter()
        .map(|message| message.id)
        .collect()
}

fn mark(rig: &Rig, messages: &[MessageId], junk: bool) {
    rig.engine
        .execute(Command::MarkJunk {
            messages: messages.to_vec(),
            junk,
        })
        .unwrap();
}

fn switch(rig: &Rig, enabled: bool) {
    rig.engine
        .execute(Command::SetJunkFilter {
            account: rig.account,
            enabled,
        })
        .unwrap();
}

fn filter(rig: &Rig) -> JunkFilter {
    match rig
        .engine
        .query(Query::JunkFilter {
            account: rig.account,
        })
        .unwrap()
    {
        Response::JunkFilter(filter) => filter,
        other => panic!("{other:?}"),
    }
}

/// How many messages the filter learned as junk and as not junk.
fn learned(rig: &Rig) -> (u32, u32) {
    let filter = filter(rig);
    (filter.junk_trained, filter.ham_trained)
}

/// How often the filter saw `token` in junk and in ham.
fn counts(rig: &Rig, token: &str) -> TokenCounts {
    let model = rig
        .fx
        .storage
        .junk_filter(rig.account, &[token.to_owned()])
        .unwrap();
    model.tokens.get(token).copied().unwrap_or_default()
}

/// Asks for a full round, waits until it ends and returns what it announced.
fn sync_collecting(rig: &Rig) -> Vec<Event> {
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
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Syncing,
                ..
            })
        );
        let done = started && is_idle(&event);
        seen.push(event);
        if done {
            return seen;
        }
    }
}

/// A rig whose filter learned `count` junk and `count` ordinary messages
/// from marks, and is switched on. Its junk folder holds the junk.
fn trained_rig(count: usize) -> Rig {
    let rig = rig_with_mail(count, count);
    mark(&rig, &ids_of(&rig, "INBOX", SPAM_SUBJECT), true);
    mark(&rig, &ids_of(&rig, "INBOX", HAM_SUBJECT), false);
    switch(&rig, true);
    rig.sync();
    rig
}

fn junk_changes(events: &[Event]) -> Vec<JunkFilter> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::JunkFilterChanged(filter) => Some(filter.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_filter_is_off_and_empty_until_it_learns_or_is_switched_on() {
    let rig = rig_with_mail(0, 0);
    assert_eq!(
        filter(&rig),
        JunkFilter {
            account: rig.account,
            enabled: false,
            junk_trained: 0,
            ham_trained: 0,
            required: 20,
        }
    );
}

#[test]
fn marking_teaches_the_filter_even_while_it_is_off_and_tells_the_subscribers() {
    let rig = rig_with_mail(3, 2);
    rig.drain();

    mark(&rig, &ids_of(&rig, "INBOX", SPAM_SUBJECT), true);
    let told = junk_changes(&rig.drain());
    assert_eq!(told.last().map(|filter| filter.junk_trained), Some(3));
    mark(&rig, &ids_of(&rig, "INBOX", HAM_SUBJECT), false);

    assert!(!filter(&rig).enabled);
    assert_eq!(learned(&rig), (3, 2));
    assert_eq!(
        counts(&rig, "subject:prize"),
        TokenCounts { junk: 3, ham: 0 }
    );
    assert_eq!(
        counts(&rig, "subject:agenda"),
        TokenCounts { junk: 0, ham: 2 }
    );
}

#[test]
fn undoing_a_junk_mark_takes_back_what_it_taught() {
    let rig = rig_with_mail(1, 2);
    let ham = ids_of(&rig, "INBOX", HAM_SUBJECT);
    mark(&rig, &ham, false);
    rig.sync();
    let new = ids_of(&rig, "INBOX", SPAM_SUBJECT)[0];
    mark(&rig, &[ham[0], new], true);
    assert_eq!(learned(&rig), (2, 1));
    rig.sync();

    let (from, to) = (rig.mailbox("INBOX").id, rig.mailbox("Junk").id);
    let back = |message, keywords: &[&str]| MessageMove {
        message,
        from,
        to,
        junk_keywords: Some(keywords.iter().map(|&keyword| keyword.to_owned()).collect()),
    };
    let undone = undo(
        &rig.engine,
        vec![back(ham[0], &["$NotJunk"]), back(new, &[])],
    );
    assert_eq!(undone, [UndoOutcome::Undone, UndoOutcome::Undone]);

    assert_eq!(learned(&rig), (0, 2));
    assert_eq!(
        counts(&rig, "subject:agenda"),
        TokenCounts { junk: 0, ham: 2 }
    );
    assert_eq!(counts(&rig, "subject:prize"), TokenCounts::default());
}

#[test]
fn marking_a_message_again_moves_its_counts_instead_of_adding_them() {
    let rig = rig_with_mail(3, 2);
    mark(&rig, &ids_of(&rig, "INBOX", SPAM_SUBJECT), true);
    mark(&rig, &ids_of(&rig, "INBOX", HAM_SUBJECT), false);
    let again = ids_of(&rig, "Junk", SPAM_SUBJECT)[0];

    rig.sync();
    mark(&rig, &[again], false);
    assert_eq!(learned(&rig), (2, 3));
    assert_eq!(
        counts(&rig, "subject:prize"),
        TokenCounts { junk: 2, ham: 1 }
    );

    // The same mark twice teaches once.
    rig.sync();
    mark(&rig, &[again], false);
    assert_eq!(learned(&rig), (2, 3));
    assert_eq!(
        counts(&rig, "subject:prize"),
        TokenCounts { junk: 2, ham: 1 }
    );

    rig.sync();
    mark(&rig, &[again], true);
    assert_eq!(learned(&rig), (3, 2));
    assert_eq!(
        counts(&rig, "subject:prize"),
        TokenCounts { junk: 3, ham: 0 }
    );
}

#[test]
fn switching_the_filter_is_announced_once_per_change_and_keeps_what_it_learned() {
    let rig = rig_with_mail(2, 0);
    mark(&rig, &ids_of(&rig, "INBOX", SPAM_SUBJECT), true);
    rig.drain();

    switch(&rig, true);
    switch(&rig, true);
    let told = junk_changes(&rig.drain());
    assert_eq!(told.len(), 1);
    assert!(told[0].enabled);
    assert_eq!(told[0].junk_trained, 2);

    switch(&rig, false);
    let told = junk_changes(&rig.drain());
    assert_eq!(told.len(), 1);
    assert!(!told[0].enabled);
    assert_eq!(learned(&rig), (2, 0));
}

#[test]
fn an_unknown_account_has_no_junk_filter() {
    let rig = rig_with_mail(0, 0);
    let unknown = AccountId::new(rig.account.get() + 100);
    let asked = rig.engine.query(Query::JunkFilter { account: unknown });
    let switched = rig.engine.execute(Command::SetJunkFilter {
        account: unknown,
        enabled: true,
    });
    assert!(matches!(asked, Err(Error::AccountNotFound(id)) if id == unknown));
    assert!(matches!(switched, Err(Error::AccountNotFound(id)) if id == unknown));
}

#[test]
fn removing_an_account_forgets_what_its_filter_learned() {
    let rig = rig_with_mail(3, 0);
    mark(&rig, &ids_of(&rig, "INBOX", SPAM_SUBJECT), true);
    assert_eq!(learned(&rig), (3, 0));

    rig.engine
        .execute(Command::RemoveAccount { id: rig.account })
        .unwrap();
    let model = rig
        .fx
        .storage
        .junk_filter(rig.account, &["subject:prize".to_owned()])
        .unwrap();
    assert_eq!(model, JunkModel::default());
}

#[test]
fn a_filter_that_has_not_learned_enough_of_each_kind_leaves_new_mail_alone() {
    // 19 junk messages marked, a 20th left in the inbox, 20 ordinary ones.
    let rig = rig_with_mail(20, 20);
    let junk = ids_of(&rig, "INBOX", SPAM_SUBJECT);
    mark(&rig, &junk[..19], true);
    mark(&rig, &ids_of(&rig, "INBOX", HAM_SUBJECT), false);
    switch(&rig, true);
    assert!(filter(&rig).enabled);
    assert_eq!(learned(&rig), (19, 20));

    rig.fx.server.deliver_raw("INBOX", &spam(), unseen());
    let round = sync_collecting(&rig);
    let arrived = new_mail(&round);
    assert_eq!(arrived.len(), 1);
    assert!(ids_in(&rig, "INBOX").contains(&arrived[0]));

    // One more learned, and the next such message is filed.
    mark(&rig, &junk[19..], true);
    assert_eq!(learned(&rig), (20, 20));
    rig.fx.server.deliver_raw("INBOX", &spam(), unseen());
    let round = sync_collecting(&rig);
    assert!(new_mail(&round).is_empty());
}

#[test]
fn arriving_junk_is_filed_where_marking_files_it_and_the_server_is_told() {
    let rig = trained_rig(20);
    let junk_before = ids_in(&rig, "Junk");
    let inbox_before = ids_in(&rig, "INBOX");
    assert_eq!(junk_before.len(), 20);
    let spam_uid = rig.fx.server.deliver_raw("INBOX", &spam(), unseen());
    let ham_uid = rig.fx.server.deliver_raw("INBOX", &ham(), unseen());

    let round = sync_collecting(&rig);

    // The ordinary message stays and is announced; the junk one is filed
    // with the keyword a marking gives, and not announced.
    let arrived = new_mail(&round);
    assert_eq!(arrived.len(), 1);
    let kept = rig.stored(arrived[0]);
    assert_eq!(kept.subject, HAM_SUBJECT);
    assert_eq!(kept.mailbox, rig.mailbox("INBOX").id);
    let filed: Vec<MessageId> = ids_in(&rig, "Junk")
        .difference(&junk_before)
        .copied()
        .collect();
    let [filed] = filed.as_slice() else {
        panic!("{filed:?}");
    };
    let filed = rig.stored(*filed);
    assert_eq!(filed.subject, SPAM_SUBJECT);
    assert!(filed.keywords.iter().any(|keyword| keyword == "$Junk"));
    assert_eq!(ids_in(&rig, "INBOX").len(), inbox_before.len() + 1);

    // The server learns of the move with the next round.
    rig.sync();
    let in_inbox = rig.fx.server.uids_of("INBOX");
    assert!(in_inbox.contains(&ham_uid));
    assert!(!in_inbox.contains(&spam_uid));
    let in_junk = rig.fx.server.uids_of("Junk");
    assert_eq!(in_junk.len(), 21);
    for uid in in_junk {
        let keywords = rig.fx.server.keywords_of("Junk", uid).unwrap();
        assert!(keywords.iter().any(|keyword| keyword == "$Junk"), "{uid:?}");
    }
}

#[test]
fn mail_the_server_already_judged_is_left_where_it_is() {
    let rig = trained_rig(20);
    let inbox_before = ids_in(&rig, "INBOX").len();
    rig.fx
        .server
        .deliver_keyworded("INBOX", &spam(), unseen(), &["$Junk"]);
    rig.fx
        .server
        .deliver_keyworded("INBOX", &spam(), unseen(), &["$NotJunk"]);

    let round = sync_collecting(&rig);
    assert_eq!(new_mail(&round).len(), 2);
    assert_eq!(ids_in(&rig, "INBOX").len(), inbox_before + 2);
    assert_eq!(ids_in(&rig, "Junk").len(), 20);
}

#[test]
fn a_switched_off_filter_leaves_new_mail_alone_however_much_it_learned() {
    let rig = trained_rig(20);
    switch(&rig, false);
    let inbox_before = ids_in(&rig, "INBOX").len();
    rig.fx.server.deliver_raw("INBOX", &spam(), unseen());

    let round = sync_collecting(&rig);
    assert_eq!(new_mail(&round).len(), 1);
    assert_eq!(ids_in(&rig, "INBOX").len(), inbox_before + 1);
    assert_eq!(ids_in(&rig, "Junk").len(), 20);
}

#[test]
fn mail_that_does_not_look_like_what_was_learned_stays() {
    let rig = trained_rig(20);
    rig.fx.server.deliver_raw(
        "INBOX",
        &message(
            "Nobody <nobody@elsewhere.example>",
            "Zebra quartz",
            "xylophone",
        ),
        unseen(),
    );

    let round = sync_collecting(&rig);
    assert_eq!(new_mail(&round).len(), 1);
    assert_eq!(ids_in(&rig, "Junk").len(), 20);
}

#[test]
fn a_junk_filter_that_cannot_file_the_mail_leaves_it_in_the_inbox_and_the_sync_succeeds() {
    // The server has no junk folder, so nothing marks junk: the filter is
    // taught straight in storage, and the arrival has nowhere to go.
    let rig = rig_with(20, 20, false);
    let inbox = rig.mailbox("INBOX").id;
    let mut storage = rig.fx.storage.clone();
    for summary in rig.messages(inbox) {
        let tokens = tokens_of(&rig.fx.mail_auth, &storage, &summary).unwrap();
        let junk = summary.subject == SPAM_SUBJECT;
        storage
            .train_junk(rig.account, summary.id, junk, &tokens)
            .unwrap();
    }
    switch(&rig, true);
    assert_eq!(learned(&rig), (20, 20));

    rig.fx.server.deliver_raw("INBOX", &spam(), unseen());
    let round = sync_collecting(&rig);

    let arrived = new_mail(&round);
    assert_eq!(arrived.len(), 1);
    assert_eq!(rig.stored(arrived[0]).mailbox, inbox);
}

#[test]
fn what_the_servers_said_about_a_message_is_learned_with_it() {
    let fx = server();
    fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    fx.server.deliver_raw(
        "INBOX",
        b"From: Lottery <offers@lottery-deals.example>\r\nTo: ada@example.com\r\n\
Subject: Claim your free prize\r\nX-Spam-Flag: YES\r\nX-Rspamd-Score: 12.0\r\n\r\n\
You are a winner\r\n",
        unseen(),
    );
    let mut authentication = FakeMailAuth::authentication(AuthVerdict::None);
    authentication.reported = vec![ReportedAuthentication {
        authserv_id: "mx.example.com".to_owned(),
        spf: None,
        dkim: Vec::new(),
        dmarc: Some(AuthVerdict::Fail),
        dmarc_domain: None,
    }];
    fx.mail_auth.set_authentication(authentication);
    let rig = Rig::new(fx);
    let id = ids_of(&rig, "INBOX", SPAM_SUBJECT)[0];
    // The body is stored once it was read; the signals come with it.
    rig.engine.query(Query::MessageBody { id }).unwrap();

    mark(&rig, &[id], true);

    for token in [
        "server:spam-flag=yes",
        "server:rspamd-score=extreme",
        "server:auth-dmarc=fail",
    ] {
        assert_eq!(
            counts(&rig, token),
            TokenCounts { junk: 1, ham: 0 },
            "{token}"
        );
    }
    assert_eq!(counts(&rig, "server:auth-spf=pass"), TokenCounts::default());
}
