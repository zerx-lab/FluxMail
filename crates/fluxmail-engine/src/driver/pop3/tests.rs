use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use fluxmail_proto::{
    Auth, Command, Endpoint, Event, FlagChange, MailboxId, MailboxRole, MessageScope, PartId,
    Query, Response, SearchCriteria, ServerSettings, SyncState,
};

use super::*;
use crate::testing::{Fixture, PASSWORD, imap_settings, manual_sync};
use crate::{Credential, Engine, Interrupt, PopConnector, PopFeatures, Storage};

const ATTACHMENT: &[u8] = b"From: sender@example.test\r\nSubject: retained\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n\
--m\r\nContent-Type: text/plain\r\n\r\nread it offline\r\n\
--m\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=x.bin\r\n\
Content-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--m--\r\n";

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Connect(String),
    List,
    Top(Vec<u32>),
    Retr(u32),
    Dele(Vec<u32>),
    Quit,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

#[derive(Default)]
struct FakeState {
    mail: Vec<(String, Vec<u8>)>,
    calls: Vec<Call>,
    top: bool,
    top_refused: bool,
    quit_refused: bool,
    lost_quit_response: bool,
    delete_refused: bool,
    interrupt: Option<Arc<Stopped>>,
}

impl Fake {
    fn deliver(&self, uid: &str, subject: &str) {
        let raw = format!(
            "From: sender@example.test\r\nSubject: {subject}\r\n\r\nBody for {subject}\r\n"
        );
        self.0
            .lock()
            .unwrap()
            .mail
            .push((uid.to_owned(), raw.into_bytes()));
    }

    fn calls(&self) -> Vec<Call> {
        std::mem::take(&mut self.0.lock().unwrap().calls)
    }

    fn remaining(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .mail
            .iter()
            .map(|(uid, _)| uid.clone())
            .collect()
    }
}

impl PopConnector for Fake {
    fn connect(
        &self,
        _endpoint: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError> {
        if !matches!(login.credential, Credential::Password(PASSWORD)) {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "credentials refused",
            ));
        }
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call::Connect(login.username.to_owned()));
        let stop = Arc::new(Stopped::default());
        state.interrupt = Some(Arc::clone(&stop));
        Ok(Box::new(Session {
            fake: self.clone(),
            mail: state.mail.clone(),
            pending: HashSet::new(),
            stop,
        }))
    }
}

struct Session {
    fake: Fake,
    mail: Vec<(String, Vec<u8>)>,
    pending: HashSet<String>,
    stop: Arc<Stopped>,
}

#[derive(Default)]
struct Stopped(AtomicBool);

impl Interrupt for Stopped {
    fn interrupt(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Session {
    fn check(&self) -> Result<(), RemoteError> {
        if self.stop.0.load(Ordering::Acquire) {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "connection interrupted",
            ));
        }
        Ok(())
    }

    fn message(&self, number: u32) -> Result<&(String, Vec<u8>), RemoteError> {
        usize::try_from(number)
            .ok()
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| self.mail.get(index))
            .filter(|(uid, _)| !self.pending.contains(uid))
            .ok_or_else(|| refusal("no such message"))
    }
}

impl PopSession for Session {
    fn features(&self) -> PopFeatures {
        PopFeatures {
            top: self.fake.0.lock().unwrap().top,
            uidl: true,
            pipelining: true,
        }
    }

    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError> {
        self.check()?;
        self.fake.0.lock().unwrap().calls.push(Call::List);
        Ok(self
            .mail
            .iter()
            .enumerate()
            .filter(|(_, (uid, _))| !self.pending.contains(uid))
            .map(|(index, (uid, raw))| PopEntry {
                number: u32::try_from(index + 1).unwrap(),
                uid: uid.clone(),
                size: u32::try_from(raw.len()).unwrap(),
            })
            .collect())
    }

    fn headers(&mut self, numbers: &[u32]) -> Result<Vec<(u32, Vec<u8>)>, RemoteError> {
        self.check()?;
        let mut state = self.fake.0.lock().unwrap();
        state.calls.push(Call::Top(numbers.to_vec()));
        if state.top_refused {
            return Err(refusal("TOP refused"));
        }
        drop(state);
        numbers
            .iter()
            .map(|&number| {
                let (_, raw) = self.message(number)?;
                let headers = raw
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .and_then(|offset| raw.get(..offset + 4))
                    .ok_or_else(|| refusal("missing message header terminator"))?;
                Ok((number, headers.to_vec()))
            })
            .collect()
    }

    fn retrieve(&mut self, number: u32) -> Result<Vec<u8>, RemoteError> {
        self.check()?;
        self.fake.0.lock().unwrap().calls.push(Call::Retr(number));
        Ok(self.message(number)?.1.clone())
    }

    fn delete(&mut self, numbers: &[u32]) -> Result<(), RemoteError> {
        self.check()?;
        let refused = {
            let mut state = self.fake.0.lock().unwrap();
            state.calls.push(Call::Dele(numbers.to_vec()));
            state.delete_refused
        };
        for &number in numbers {
            let uid = self.message(number)?.0.clone();
            self.pending.insert(uid);
            if refused {
                return Err(refusal("partial DELE batch refused"));
            }
        }
        Ok(())
    }

    fn quit(&mut self) -> Result<(), RemoteError> {
        self.check()?;
        let mut state = self.fake.0.lock().unwrap();
        state.calls.push(Call::Quit);
        if state.quit_refused {
            return Err(refusal("QUIT refused"));
        }
        state.mail.retain(|(uid, _)| !self.pending.contains(uid));
        if state.lost_quit_response {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "lost QUIT response",
            ));
        }
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.stop.clone())
    }
}

fn refusal(message: &str) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

fn settings(leave_on_server: bool) -> Pop3Settings {
    let imap = imap_settings();
    Pop3Settings {
        incoming: imap.incoming,
        outgoing: imap.outgoing,
        username: imap.username,
        auth: Auth::Password,
        leave_on_server,
    }
}

struct Rig {
    driver: PopDriver,
    fake: Fake,
    shared: Shared,
    signals: Signals,
    account: AccountId,
}

impl Rig {
    fn new(leave_on_server: bool, window: u32) -> Self {
        let fixture = Fixture::new();
        let account = fixture.account("ada@example.com").id;
        fixture.secrets.put_password(account, PASSWORD);
        let fake = Fake::default();
        let mut services = fixture.services();
        services.pop3 = Box::new(fake.clone());
        let shared = Shared::new(services, manual_sync(window));
        Self {
            driver: PopDriver {
                settings: settings(leave_on_server),
            },
            fake,
            shared,
            signals: Signals::default(),
            account,
        }
    }

    fn inbox(&self) -> MailboxId {
        self.shared
            .lock()
            .unwrap()
            .mailboxes(Some(self.account))
            .unwrap()
            .into_iter()
            .find(|row| row.mailbox.role == MailboxRole::Inbox)
            .unwrap()
            .mailbox
            .id
    }

    fn sync(&mut self) -> Result<(), Error> {
        self.driver.sync(
            &Ctx {
                shared: &self.shared,
                account: self.account,
                signals: &self.signals,
            },
            &Scope::Full { flag_check: false },
            &mut |_| ControlFlow::Continue(()),
        )
    }

    fn serve(&mut self, request: &Request) -> Result<Reply, Error> {
        self.driver.serve(
            &Ctx {
                shared: &self.shared,
                account: self.account,
                signals: &self.signals,
            },
            request,
        )
    }

    fn downloaded(&self) -> HashSet<String> {
        self.shared
            .lock()
            .unwrap()
            .downloaded_uidls(self.account)
            .unwrap()
    }
}

#[test]
fn sync_fetches_a_window_then_older_and_does_not_confuse_session_numbers() {
    let mut rig = Rig::new(true, 2);
    for uid in ["a", "b", "c", "d"] {
        rig.fake.deliver(uid, uid);
    }
    rig.sync().unwrap();
    let inbox = rig.inbox();
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .mailbox(inbox)
            .unwrap()
            .unwrap()
            .has_older
    );
    assert_eq!(
        rig.fake.calls(),
        [
            Call::Connect(settings(true).username),
            Call::List,
            Call::Retr(3),
            Call::Retr(4),
            Call::Quit
        ]
    );

    rig.serve(&Request::Older {
        mailbox: inbox,
        count: 1,
    })
    .unwrap();
    assert!(rig.fake.calls().contains(&Call::Retr(2)));
    rig.fake
        .0
        .lock()
        .unwrap()
        .mail
        .retain(|(uid, _)| uid != "c");
    rig.fake.deliver("e", "e");
    rig.sync().unwrap();
    let calls = rig.fake.calls();
    assert!(calls.contains(&Call::Retr(4)));
    assert!(!calls.contains(&Call::Retr(3)));
    rig.serve(&Request::Older {
        mailbox: inbox,
        count: 2,
    })
    .unwrap();
    let storage = rig.shared.lock().unwrap();
    let messages = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.subject.as_str())
            .collect::<Vec<_>>(),
        ["a", "e", "b", "d", "c"]
    );
    let row = storage.mailbox(inbox).unwrap().unwrap();
    assert_eq!((row.mailbox.total, row.mailbox.unread), (5, 5));
    assert!(!row.has_older);
}

#[test]
fn failed_dele_and_quit_retain_the_ledger_and_retry_without_retrieving() {
    let mut rig = Rig::new(false, 10);
    rig.fake.deliver("a", "a");
    rig.fake.deliver("b", "b");
    rig.fake.0.lock().unwrap().delete_refused = true;
    assert!(is_refusal(&rig.sync().unwrap_err()));
    assert_eq!(rig.fake.remaining(), ["a", "b"]);
    assert_eq!(rig.downloaded().len(), 2);
    assert!(!rig.fake.calls().contains(&Call::Quit));

    {
        let mut state = rig.fake.0.lock().unwrap();
        state.delete_refused = false;
        state.quit_refused = true;
    }
    assert!(is_refusal(&rig.sync().unwrap_err()));
    assert_eq!(rig.fake.remaining(), ["a", "b"]);
    assert_eq!(rig.downloaded().len(), 2);
    assert_eq!(
        rig.fake.calls(),
        [
            Call::Connect(settings(false).username),
            Call::List,
            Call::Dele(vec![1, 2]),
            Call::Quit
        ]
    );

    rig.fake.0.lock().unwrap().quit_refused = false;
    rig.sync().unwrap();
    assert!(rig.fake.remaining().is_empty());
    assert!(rig.downloaded().is_empty());
    let inbox = rig.inbox();
    let storage = rig.shared.lock().unwrap();
    assert_eq!(storage.mailbox(inbox).unwrap().unwrap().mailbox.total, 2);
    for message in storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap()
    {
        assert!(storage.message_body(message.id).unwrap().is_some());
    }
}

#[test]
fn a_lost_quit_response_rechecks_uidls_without_redownloading() {
    let mut rig = Rig::new(false, 10);
    rig.fake.deliver("a", "stored before QUIT");
    rig.fake.0.lock().unwrap().lost_quit_response = true;
    let error = rig.sync().unwrap_err();
    assert!(matches!(error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable));
    assert!(rig.fake.remaining().is_empty());
    assert_eq!(rig.downloaded().len(), 1);

    drop(rig.fake.calls());
    rig.fake.0.lock().unwrap().lost_quit_response = false;
    rig.sync().unwrap();
    assert_eq!(
        rig.fake.calls(),
        [
            Call::Connect(settings(false).username),
            Call::List,
            Call::Quit
        ]
    );
    assert!(rig.downloaded().is_empty());
    let inbox = rig.inbox();
    let storage = rig.shared.lock().unwrap();
    let messages = storage
        .messages(MessageScope::Mailbox(inbox), None, 2)
        .unwrap();
    let saved = messages.first().unwrap();
    assert_eq!(saved.subject, "stored before QUIT");
    assert!(storage.message_body(saved.id).unwrap().is_some());
}

#[test]
fn stopping_after_dele_interrupts_and_aborts_without_quit() {
    let mut rig = Rig::new(false, 10);
    rig.fake.deliver("a", "a");
    let ctx = Ctx {
        shared: &rig.shared,
        account: rig.account,
        signals: &rig.signals,
    };
    rig.driver
        .sync(&ctx, &Scope::Full { flag_check: false }, &mut |_| {
            if rig
                .fake
                .0
                .lock()
                .unwrap()
                .calls
                .contains(&Call::Dele(vec![1]))
            {
                rig.signals.stop();
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(rig.fake.remaining(), ["a"]);
    assert_eq!(rig.downloaded().len(), 1);
    let state = rig.fake.0.lock().unwrap();
    assert!(!state.calls.contains(&Call::Quit));
    assert!(state.interrupt.as_ref().unwrap().0.load(Ordering::Acquire));
}

#[test]
fn reconfiguration_never_applies_a_different_maildrops_uidl() {
    let mut rig = Rig::new(true, 10);
    rig.fake.deliver("same", "first account");
    rig.sync().unwrap();
    drop(rig.fake.calls());
    rig.fake.0.lock().unwrap().mail.clear();
    rig.fake.deliver("same", "second account");
    rig.driver.settings.username = "second@example.test".to_owned();
    rig.driver.settings.leave_on_server = false;
    rig.sync().unwrap();
    assert_eq!(
        rig.fake.calls(),
        [
            Call::Connect("second@example.test".to_owned()),
            Call::List,
            Call::Retr(1),
            Call::Dele(vec![1]),
            Call::Quit
        ]
    );
    let inbox = rig.inbox();
    let storage = rig.shared.lock().unwrap();
    let summaries = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(
        summaries
            .iter()
            .map(|message| message.subject.as_str())
            .collect::<Vec<_>>(),
        ["second account", "first account"]
    );
}

#[test]
fn uidl_reuse_after_removal_keeps_both_local_copies() {
    let mut rig = Rig::new(true, 10);
    rig.fake.deliver("reused", "first message");
    rig.sync().unwrap();
    drop(rig.fake.calls());
    rig.sync().unwrap();
    assert!(!rig.fake.calls().contains(&Call::Retr(1)));

    rig.fake.0.lock().unwrap().mail.clear();
    rig.sync().unwrap();
    assert!(rig.downloaded().is_empty());

    rig.fake.deliver("reused", "another message");
    rig.driver.settings.leave_on_server = false;
    rig.sync().unwrap();
    assert!(rig.fake.remaining().is_empty());
    let inbox = rig.inbox();
    let storage = rig.shared.lock().unwrap();
    let messages = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.subject.as_str())
            .collect::<Vec<_>>(),
        ["another message", "first message"],
    );
}

#[test]
fn remote_search_uses_top_or_retr_and_keeps_only_whole_hits() {
    for (top, refused) in [(true, false), (true, true), (false, false)] {
        let mut rig = Rig::new(true, 1);
        rig.fake.deliver("a", "search target");
        rig.fake.deliver("b", "skip this");
        rig.fake.deliver("c", "new");
        {
            let mut state = rig.fake.0.lock().unwrap();
            state.top = top;
            state.top_refused = refused;
        }
        rig.sync().unwrap();
        drop(rig.fake.calls());
        let inbox = rig.inbox();
        let found = rig
            .serve(&Request::Search {
                mailboxes: vec![inbox],
                criteria: SearchCriteria {
                    subject: Some("SEARCH".to_owned()),
                    ..SearchCriteria::default()
                },
                limit: 10,
            })
            .unwrap()
            .found()
            .unwrap();
        let hit = found.first().unwrap();
        assert_eq!(hit.subject, "search target");
        assert_eq!(found.len(), 1);
        let calls = rig.fake.calls();
        assert_eq!(calls.contains(&Call::Top(vec![1, 2])), top);
        assert!(calls.contains(&Call::Retr(1)));
        assert_eq!(calls.contains(&Call::Retr(2)), !top || refused);
        let storage = rig.shared.lock().unwrap();
        assert_eq!(storage.mailbox(inbox).unwrap().unwrap().mailbox.total, 2);
        assert!(storage.message_body(hit.id).unwrap().is_some());
    }
}

#[test]
fn local_flags_moves_and_content_survive_without_connection_and_never_redownload() {
    let fixture = Fixture::new();
    let account = fixture.account("ada@example.com").id;
    let fake = Fake::default();
    fake.0
        .lock()
        .unwrap()
        .mail
        .push(("stable".to_owned(), ATTACHMENT.to_vec()));
    let mut services = fixture.services();
    services.pop3 = Box::new(fake.clone());
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Pop3(settings(true)),
            secret: Some(PASSWORD.to_owned()),
        })
        .unwrap();
    wait_idle(&events);
    let Response::Mailboxes(boxes) = engine.query(Query::Mailboxes).unwrap() else {
        panic!()
    };
    let role = |role| {
        boxes
            .iter()
            .find(|mailbox| mailbox.role == role)
            .unwrap()
            .id
    };
    let inbox = role(MailboxRole::Inbox);
    let archive = role(MailboxRole::Archive);
    let stored = fixture.storage.mailboxes(Some(account)).unwrap();
    assert!(
        stored
            .iter()
            .filter(|row| row.mailbox.role != MailboxRole::Inbox)
            .all(|row| row.local)
    );
    let message = fixture
        .storage
        .messages(MessageScope::Mailbox(inbox), None, 2)
        .unwrap()
        .first()
        .unwrap()
        .id;
    drop(fake.calls());

    engine
        .execute(Command::SetFlags {
            messages: vec![message],
            change: FlagChange {
                seen: Some(true),
                add_keywords: vec!["local".to_owned()],
                ..FlagChange::default()
            },
        })
        .unwrap();
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to: archive,
        })
        .unwrap();
    let drafts = role(MailboxRole::Drafts);
    engine
        .execute(Command::CopyMessages {
            messages: vec![message],
            to: drafts,
        })
        .unwrap();
    let copy = fixture
        .storage
        .messages(MessageScope::Mailbox(drafts), None, 2)
        .unwrap()
        .first()
        .unwrap()
        .id;
    assert_eq!(
        fixture.storage.message_body(copy).unwrap().as_deref(),
        Some(ATTACHMENT)
    );
    let Response::MessageBody(body) = engine.query(Query::MessageBody { id: message }).unwrap()
    else {
        panic!()
    };
    assert_eq!(body.text.unwrap().trim(), "read it offline");
    let Response::MessageSource(source) =
        engine.query(Query::MessageSource { id: message }).unwrap()
    else {
        panic!()
    };
    assert_eq!(source.raw.0, ATTACHMENT);
    let part = PartId("2".to_owned());
    assert_eq!(
        engine.query(Query::Attachment { message, part }).unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(vec![0, 1, 2]))
    );
    let location = fixture.storage.message_location(message).unwrap().unwrap();
    assert_eq!(location.mailbox, archive);
    assert!(location.flags.seen);
    assert_eq!(location.keywords, ["local"]);
    assert!(fixture.storage.queued_ops(account).unwrap().is_empty());
    assert!(fake.calls().is_empty());

    engine
        .execute(Command::DeleteMessages {
            messages: vec![message],
            permanently: true,
        })
        .unwrap();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_idle(&events);
    assert!(
        fixture
            .storage
            .messages(MessageScope::Mailbox(inbox), None, 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fake.remaining(), ["stable"]);
    let calls = fake.calls();
    assert!(calls.contains(&Call::List));
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::Retr(_) | Call::Dele(_)))
    );
    assert!(is_refusal(
        &engine.query(Query::Quota { account }).unwrap_err()
    ));
    assert!(fake.calls().is_empty());
}

fn wait_idle(events: &async_channel::Receiver<Event>) {
    loop {
        if let Event::SyncStateChanged(state) = events.recv_blocking().unwrap() {
            match state.state {
                SyncState::Idle => return,
                SyncState::Failed(error) => panic!("unexpected sync failure: {error}"),
                _ => {}
            }
        }
    }
}

#[test]
fn new_mail_follows_the_upsert_of_mail_that_arrives_after_the_first_download_only() {
    let mut rig = Rig::new(true, 1);
    let events = rig.shared.subscribe();
    let drain = || std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    let is_news = |event: &Event| matches!(event, Event::NewMail { .. });
    for uid in ["a", "b", "c"] {
        rig.fake.deliver(uid, uid);
    }
    rig.sync().unwrap();
    assert!(
        !drain().iter().any(is_news),
        "the first download is no news"
    );

    rig.fake.deliver("d", "d");
    rig.sync().unwrap();
    let round = drain();
    let inbox = rig.inbox();
    let arrived = rig
        .shared
        .lock()
        .unwrap()
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap()
        .into_iter()
        .find(|message| message.subject == "d")
        .unwrap()
        .id;
    let upserted = round.iter().position(
        |event| matches!(event, Event::MessagesUpserted(rows) if rows.iter().any(|row| row.id == arrived)),
    );
    let announced = round.iter().position(|event| {
        *event
            == Event::NewMail {
                account: rig.account,
                messages: vec![arrived],
            }
    });
    assert!(upserted.is_some() && upserted < announced, "{round:?}");

    rig.serve(&Request::Older {
        mailbox: inbox,
        count: 5,
    })
    .unwrap();
    let older = drain();
    assert!(
        older
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(_)))
    );
    assert!(!older.iter().any(is_news), "older mail is no news");
}
