use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use fluxmail_proto::{
    Auth, Command, Endpoint, Event, Failure, FailureKind, FlagChange, MailboxId, MailboxRole,
    MessageId, MessageScope, OAuthProvider, PartId, Query, RemoteSearch, Response, Search,
    SearchCriteria, SearchScope, Security, ServerSettings, SyncState,
};

use super::*;
use crate::Clock;
use crate::testing::{FakeClock, Fixture, PASSWORD, imap_settings, manual_sync};
use crate::{
    AuthError, AuthErrorKind, Authorizer, Credential, Engine, Interrupt, PendingGrant,
    PopConnector, PopExpire, PopFeatures, Refreshed, SecretSlot, Secrets, Storage, Token,
    TokenPurpose,
};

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
    retr_refused: HashSet<String>,
    stop_on_retr: Option<crate::Abandon>,
    /// The messages whose `RETR` ends the connection.
    retr_dropped: HashSet<String>,
    /// The messages `UIDL` leaves out.
    unlisted: HashSet<String>,
    /// What every sign-in is answered with.
    sign_in_refused: Option<RemoteError>,
    quit_refused: bool,
    lost_quit_response: bool,
    delete_refused: bool,
    expire: Option<PopExpire>,
    login_delay: Option<Duration>,
    interrupt: Option<Arc<Stopped>>,
    /// The one access token it takes.
    bearer: Option<String>,
    /// The access tokens it was offered.
    offered: Vec<String>,
}

/// Issues `token-1`, `token-2` and so on.
#[derive(Default)]
struct Issuer(AtomicU32);

impl Authorizer for Issuer {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(
            AuthErrorKind::NotConfigured,
            "no interactive sign-in",
        ))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        let issued = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(Refreshed {
            token: Token {
                access_token: format!("token-{issued}"),
                expires_at: i64::MAX,
            },
            refresh_token: None,
        })
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Err(AuthError::new(
            AuthErrorKind::Invalid,
            "no account is removed here",
        ))
    }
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
        let mut state = self.0.lock().unwrap();
        if let Some(refusal) = &state.sign_in_refused {
            return Err(refusal.clone());
        }
        let taken = match login.credential {
            Credential::Password(password) => password == PASSWORD,
            Credential::Bearer(token) => {
                state.offered.push(token.to_owned());
                state.bearer.as_deref() == Some(token)
            }
            _ => false,
        };
        if !taken {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "credentials refused",
            ));
        }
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
        let state = self.fake.0.lock().unwrap();
        PopFeatures {
            top: state.top,
            pipelining: true,
            login_delay: state.login_delay,
            expire: state.expire,
        }
    }

    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError> {
        self.check()?;
        let mut state = self.fake.0.lock().unwrap();
        state.calls.push(Call::List);
        Ok(self
            .mail
            .iter()
            .enumerate()
            .filter(|(_, (uid, _))| !self.pending.contains(uid) && !state.unlisted.contains(uid))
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
        let mut state = self.fake.0.lock().unwrap();
        state.calls.push(Call::Retr(number));
        if let Some(stop) = state.stop_on_retr.take() {
            stop.abandon();
        }
        let (uid, raw) = self.message(number)?;
        if state.retr_refused.contains(uid) {
            return Err(refusal("RETR refused"));
        }
        if state.retr_dropped.contains(uid) {
            self.stop.0.store(true, Ordering::Release);
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "the server closed the connection",
            ));
        }
        Ok(raw.clone())
    }

    fn listing_is_partial(&self) -> bool {
        let state = self.fake.0.lock().unwrap();
        self.mail
            .iter()
            .any(|(uid, _)| state.unlisted.contains(uid))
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
                // A session that fails a batch takes its marks back.
                self.pending.clear();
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

fn settings(retention: Pop3Retention) -> Pop3Settings {
    let imap = imap_settings();
    Pop3Settings {
        incoming: imap.incoming,
        outgoing: imap.outgoing,
        username: imap.username,
        auth: Auth::Password,
        retention,
        sieve: None,
    }
}

struct Rig {
    driver: PopDriver,
    fake: Fake,
    shared: Shared,
    signals: Signals,
    account: AccountId,
    clock: FakeClock,
}

impl Rig {
    fn new(retention: Pop3Retention, window: u32) -> Self {
        let fixture = Fixture::new();
        let account = fixture.account("ada@example.com").id;
        fixture.secrets.put_password(account, PASSWORD);
        let fake = Fake::default();
        let mut services = fixture.services();
        services.pop3 = Box::new(fake.clone());
        services.authorizer = Box::new(Issuer::default());
        let shared = Shared::new(services, manual_sync(window));
        let clock = fixture.clock.clone();
        let mut rig = Self {
            driver: PopDriver::new(settings(retention)),
            fake,
            shared,
            signals: Signals::default(),
            account,
            clock,
        };
        rig.configure(|_| {});
        rig
    }

    /// Changes the settings the account has and the driver works with.
    fn configure(&mut self, change: impl FnOnce(&mut Pop3Settings)) {
        change(&mut self.driver.settings);
        self.shared
            .lock()
            .unwrap()
            .set_account_settings(
                self.account,
                &ServerSettings::Pop3(self.driver.settings.clone()),
            )
            .unwrap();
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

    /// How many messages the inbox holds.
    fn count(&self) -> u32 {
        let inbox = self.inbox();
        self.shared
            .lock()
            .unwrap()
            .mailboxes(Some(self.account))
            .unwrap()
            .into_iter()
            .find(|row| row.mailbox.id == inbox)
            .unwrap()
            .mailbox
            .total
    }

    fn sync(&mut self) -> Result<(), Error> {
        self.driver.sync(
            &Ctx {
                shared: &self.shared,
                account: self.account,
                signals: &self.signals,
            },
            &Scope::Full {
                flag_check: false,
                force_fetch: false,
            },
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

    /// A sync that goes through but for what the server refused.
    fn sync_refused(&mut self) {
        self.sync().unwrap();
        let refusal = self.driver.take_refusal().unwrap();
        assert!(refusal.is_refusal(), "{refusal}");
    }

    fn downloaded(&self) -> HashMap<String, i64> {
        self.shared
            .lock()
            .unwrap()
            .downloaded_uidls(self.account)
            .unwrap()
    }
}

#[test]
fn sync_fetches_a_window_then_older_and_does_not_confuse_session_numbers() {
    let mut rig = Rig::new(Pop3Retention::Keep, 2);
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
            .mailbox
            .has_older
    );
    assert_eq!(
        rig.fake.calls(),
        [
            Call::Connect(settings(Pop3Retention::Keep).username),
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
    assert!(!row.mailbox.has_older);
}

#[test]
fn held_downloads_keep_new_originals_on_the_server_until_released() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 5);
    rig.fake.deliver("a", "before the question");
    rig.sync().unwrap();
    assert!(rig.shared.lock().unwrap().hold_downloads(rig.account, true));

    rig.fake.deliver("b", "while asked");
    rig.sync().unwrap();
    // Neither stored here nor deleted there.
    assert_eq!(rig.count(), 1);
    assert_eq!(rig.fake.remaining(), ["b"]);

    assert!(
        rig.shared
            .lock()
            .unwrap()
            .hold_downloads(rig.account, false)
    );
    rig.sync().unwrap();
    assert_eq!(rig.count(), 2);
    assert!(rig.fake.remaining().is_empty());
}

#[test]
fn a_hold_fails_server_fetches_with_its_own_reason_and_keeps_local_hits() {
    let fixture = Fixture::new();
    let account = fixture.account("ada@example.com").id;
    let fake = Fake::default();
    fake.deliver("a", "older");
    fake.deliver("b", "newer");
    let mut services = fixture.services();
    services.pop3 = Box::new(fake.clone());
    let engine = Engine::new(services, manual_sync(1));
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Pop3(settings(Pop3Retention::Keep)),
            secret: Some(PASSWORD.to_owned()),
        })
        .unwrap();
    wait_idle(&events);
    engine
        .execute(Command::HoldDownloads {
            id: account,
            hold: true,
        })
        .unwrap();

    let Response::Mailboxes(boxes) = engine.query(Query::Mailboxes).unwrap() else {
        panic!("not mailboxes");
    };
    let inbox = boxes
        .iter()
        .find(|mailbox| mailbox.role == MailboxRole::Inbox)
        .unwrap()
        .id;
    let older = engine
        .execute(Command::FetchOlder {
            mailbox: inbox,
            count: 1,
        })
        .unwrap_err();
    assert_eq!(Failure::from(older).kind, FailureKind::DownloadsHeld);

    // A server search keeps what is here and says why it got no further.
    let search = Query::Search(Search {
        scope: SearchScope::Account(account),
        criteria: SearchCriteria {
            from: Some("sender@example.test".to_owned()),
            ..SearchCriteria::default()
        },
        remote: true,
        limit: 10,
        cursor: None,
    });
    let Response::Search(found) = engine.query(search).unwrap() else {
        panic!("not a search");
    };
    assert_eq!(found.messages.len(), 1);
    assert!(
        matches!(&found.remote, RemoteSearch::Failed(failure) if failure.kind == FailureKind::DownloadsHeld),
        "{:?}",
        found.remote
    );
}

#[test]
fn sparse_search_does_not_move_the_history_boundary_or_hide_unseen_mail() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    for uid in ["a", "b", "c", "d"] {
        rig.fake.deliver(uid, uid);
    }
    rig.fake.0.lock().unwrap().top = true;
    rig.sync().unwrap();
    let inbox = rig.inbox();
    rig.serve(&Request::Search {
        approval: None,
        mailboxes: vec![inbox],
        criteria: SearchCriteria {
            subject: Some("a".to_owned()),
            ..SearchCriteria::default()
        },
        limit: 10,
    })
    .unwrap();
    drop(rig.fake.calls());
    // A fresh driver must use the persisted paging state, not derive the
    // boundary from the oldest downloaded search hit.
    rig.driver = PopDriver::new(settings(Pop3Retention::Keep));
    rig.sync().unwrap();
    assert!(
        !rig.fake
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Retr(_)))
    );
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .mailbox(inbox)
            .unwrap()
            .unwrap()
            .mailbox
            .has_older
    );
    rig.serve(&Request::Older {
        mailbox: inbox,
        count: 2,
    })
    .unwrap();
    let calls = rig.fake.calls();
    assert!(calls.contains(&Call::Retr(2)));
    assert!(calls.contains(&Call::Retr(3)));
    let row = rig.shared.lock().unwrap().mailbox(inbox).unwrap().unwrap();
    assert_eq!(row.mailbox.total, 4);
    assert!(!row.mailbox.has_older);
}

#[test]
fn new_mail_a_search_downloads_is_still_announced_and_old_mail_is_not() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    for uid in ["old-match", "seen"] {
        rig.fake.deliver(uid, uid);
    }
    rig.sync().unwrap();
    let events = rig.shared.subscribe();
    rig.fake.deliver("new-match", "new-match");
    let inbox = rig.inbox();
    rig.serve(&Request::Search {
        approval: None,
        mailboxes: vec![inbox],
        criteria: SearchCriteria {
            subject: Some("match".to_owned()),
            ..SearchCriteria::default()
        },
        limit: 10,
    })
    .unwrap();
    assert_eq!(rig.downloaded().len(), 3);
    let announced: Vec<MessageId> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::NewMail { messages, .. } => Some(messages),
            _ => None,
        })
        .flatten()
        .collect();
    let subjects: Vec<String> = rig
        .shared
        .lock()
        .unwrap()
        .summaries(&announced)
        .unwrap()
        .into_iter()
        .map(|summary| summary.subject)
        .collect();
    assert_eq!(subjects, ["new-match"]);
}

#[test]
fn a_refused_first_page_message_is_retried_without_announcing_old_mail() {
    let mut rig = Rig::new(Pop3Retention::Keep, 2);
    let events = rig.shared.subscribe();
    for uid in ["a", "b", "c", "d"] {
        rig.fake.deliver(uid, uid);
    }
    rig.fake
        .0
        .lock()
        .unwrap()
        .retr_refused
        .insert("c".to_owned());
    rig.sync_refused();
    assert!(rig.fake.calls().contains(&Call::Retr(4)));
    rig.fake.0.lock().unwrap().retr_refused.clear();
    rig.sync().unwrap();
    assert!(rig.fake.calls().contains(&Call::Retr(3)));
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::NewMail { .. }))
    );
    assert_eq!(rig.downloaded().len(), 2);
}

#[test]
fn an_empty_first_sync_polls_all_later_arrivals_even_if_one_retr_is_refused() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    rig.sync().unwrap();
    let events = rig.shared.subscribe();
    for uid in ["a", "b", "c"] {
        rig.fake.deliver(uid, uid);
    }
    rig.fake
        .0
        .lock()
        .unwrap()
        .retr_refused
        .insert("a".to_owned());
    rig.sync_refused();
    assert_eq!(rig.downloaded().len(), 1);
    assert!(rig.fake.calls().contains(&Call::Retr(2)));
    rig.sync_refused();
    assert!(rig.fake.calls().contains(&Call::Retr(3)));
    rig.fake.0.lock().unwrap().retr_refused.clear();
    rig.sync().unwrap();
    assert!(rig.fake.calls().contains(&Call::Retr(1)));
    assert_eq!(rig.downloaded().len(), 3);
    let announced: usize = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::NewMail { messages, .. } => Some(messages.len()),
            _ => None,
        })
        .sum();
    assert_eq!(announced, 3);
}

#[test]
fn automatic_history_pages_after_server_deletion_are_not_new_mail() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 1);
    let events = rig.shared.subscribe();
    for uid in ["a", "b", "c"] {
        rig.fake.deliver(uid, uid);
    }
    for _ in 0..3 {
        rig.sync().unwrap();
    }
    assert!(rig.fake.remaining().is_empty());
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::NewMail { .. }))
    );
    let inbox = rig.inbox();
    let row = rig.shared.lock().unwrap().mailbox(inbox).unwrap().unwrap();
    assert_eq!(row.mailbox.total, 3);
    assert!(!row.mailbox.has_older);
}

#[test]
fn failed_dele_and_quit_retain_the_ledger_and_retry_without_retrieving() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 10);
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
            Call::Connect(settings(Pop3Retention::DeleteAfterDownload).username),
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
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 10);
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
            Call::Connect(settings(Pop3Retention::DeleteAfterDownload).username),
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
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 10);
    rig.fake.deliver("a", "a");
    let ctx = Ctx {
        shared: &rig.shared,
        account: rig.account,
        signals: &rig.signals,
    };
    rig.driver
        .sync(
            &ctx,
            &Scope::Full {
                flag_check: false,
                force_fetch: false,
            },
            &mut |_| {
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
            },
        )
        .unwrap();
    assert_eq!(rig.fake.remaining(), ["a"]);
    assert_eq!(rig.downloaded().len(), 1);
    let state = rig.fake.0.lock().unwrap();
    assert!(!state.calls.contains(&Call::Quit));
    assert!(state.interrupt.as_ref().unwrap().0.load(Ordering::Acquire));
}

#[test]
fn reconfiguration_never_applies_a_different_maildrops_uidl() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("same", "first account");
    rig.sync().unwrap();
    drop(rig.fake.calls());
    rig.fake.0.lock().unwrap().mail.clear();
    rig.fake.deliver("same", "second account");
    rig.configure(|settings| {
        settings.username = "second@example.test".to_owned();
        settings.retention = Pop3Retention::DeleteAfterDownload;
    });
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
fn another_port_of_the_same_server_keeps_what_was_downloaded() {
    let fixture = Fixture::new();
    let account = fixture.account("ada@example.com").id;
    let fake = Fake::default();
    for uid in ["a", "b", "c"] {
        fake.deliver(uid, uid);
    }
    let mut services = fixture.services();
    services.pop3 = Box::new(fake.clone());
    let engine = Engine::new(services, manual_sync(2));
    let events = engine.subscribe();
    let configure = |port, security| {
        let mut settings = settings(Pop3Retention::Keep);
        settings.incoming.port = port;
        settings.incoming.security = security;
        let prefix = maildrop_prefix(&settings);
        engine
            .execute(Command::ConfigureAccount {
                id: account,
                settings: ServerSettings::Pop3(settings),
                secret: Some(PASSWORD.to_owned()),
            })
            .unwrap();
        wait_idle(&events);
        prefix
    };
    let inbox = || {
        fixture
            .storage
            .mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .find(|row| row.mailbox.role == MailboxRole::Inbox)
            .unwrap()
    };
    let subjects = || {
        fixture
            .storage
            .messages(MessageScope::Mailbox(inbox().mailbox.id), None, 10)
            .unwrap()
            .into_iter()
            .map(|message| (message.id, message.subject))
            .collect::<Vec<_>>()
    };

    configure(110, Security::StartTls);
    let first = subjects();
    let [(_, newest), (deleted, _)] = first.as_slice() else {
        panic!("{first:?}")
    };
    assert_eq!(newest, "c");
    engine
        .execute(Command::DeleteMessages {
            messages: vec![*deleted],
            permanently: true,
        })
        .unwrap();
    let before = subjects();
    let ledger = fixture.storage.downloaded_uidls(account).unwrap();
    drop(fake.calls());

    let prefix = configure(995, Security::Tls);
    let calls = fake.calls();
    assert!(calls.contains(&Call::List));
    assert!(
        !calls.iter().any(|call| matches!(call, Call::Retr(_))),
        "{calls:?}"
    );
    assert_eq!(subjects(), before);
    let moved = fixture.storage.downloaded_uidls(account).unwrap();
    assert_eq!(moved.len(), ledger.len());
    assert!(moved.keys().all(|key| key.starts_with(&prefix)));
    assert!(
        fixture
            .storage
            .remote_ids_outside_trash(account)
            .unwrap()
            .iter()
            .all(|id| id.starts_with(&prefix))
    );
    let row = inbox();
    assert!(row.mailbox.has_older);
    let history = History::read(row.sync_state.as_deref()).unwrap().unwrap();
    assert_eq!(history.maildrop, prefix);
    assert_eq!(history.deferred, HashSet::from(["a".to_owned()]));

    // Another user's maildrop is not this one, whatever the port.
    let mut other = settings(Pop3Retention::Keep);
    other.username = "second@example.test".to_owned();
    let previous = fixture.storage.account(account).unwrap().unwrap().settings;
    assert_eq!(
        crate::pop::maildrop_rename(
            &fixture.storage,
            account,
            &previous.unwrap(),
            &ServerSettings::Pop3(other)
        )
        .unwrap(),
        None
    );
}

#[test]
fn a_message_that_arrives_while_the_port_changes_is_kept_once() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("a", "a");
    let previous = rig.driver.settings.clone();
    let mut next = previous.clone();
    next.incoming.port += 1;
    let (previous, moved) = (
        ServerSettings::Pop3(previous),
        ServerSettings::Pop3(next.clone()),
    );
    let ctx = Ctx {
        shared: &rig.shared,
        account: rig.account,
        signals: &rig.signals,
    };
    let fake = rig.fake.clone();
    // The settings change after the last look at the queue before RETR.
    rig.driver
        .sync(
            &ctx,
            &Scope::Full {
                flag_check: false,
                force_fetch: false,
            },
            &mut |_| {
                let listed = fake.0.lock().unwrap().calls.contains(&Call::List);
                if listed {
                    let mut storage = rig.shared.lock().unwrap();
                    let rename =
                        crate::pop::maildrop_rename(&*storage, rig.account, &previous, &moved)
                            .unwrap()
                            .unwrap();
                    storage
                        .move_maildrop(rig.account, &moved, &rename)
                        .unwrap()
                        .unwrap();
                }
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    let calls = rig.fake.calls();
    assert!(calls.contains(&Call::Retr(1)));
    assert!(!calls.contains(&Call::Quit));
    assert!(rig.downloaded().is_empty());

    rig.driver.settings = next;
    rig.sync().unwrap();
    rig.sync().unwrap();
    assert_eq!(ledger(&rig), ["a"]);
    assert_eq!(local_messages(&rig, MailboxRole::Inbox).len(), 1);
}

#[test]
fn a_message_without_a_readable_date_counts_from_when_it_was_received() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    let relayed = "Received: from b.test by c.test; Mon, 1 Dec 2025 10:00:00 +0000\r\n\
        Received: from a.test by b.test; Mon, 1 Dec 2025 09:00:00 +0000\r\n";
    let topmost = 1_764_583_200;
    let written = topmost - 2 * 60 * 60;
    for (uid, headers) in [
        (
            "dated",
            format!("{relayed}Date: Mon, 1 Dec 2025 08:00:00 +0000\r\n"),
        ),
        ("relayed", relayed.to_owned()),
        ("garbled", format!("{relayed}Date: yesterday\r\n")),
        ("bare", String::new()),
    ] {
        rig.fake.0.lock().unwrap().mail.push((
            uid.to_owned(),
            format!("{headers}From: a@example.test\r\nSubject: {uid}\r\n\r\nx\r\n").into_bytes(),
        ));
    }
    let now = topmost + 24 * 60 * 60;
    rig.clock.set(now);
    rig.sync().unwrap();
    let inbox = rig.inbox();
    let dates: HashMap<String, i64> = rig
        .shared
        .lock()
        .unwrap()
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap()
        .into_iter()
        .map(|message| (message.subject, message.date))
        .collect();
    assert_eq!(
        dates,
        HashMap::from([
            ("dated".to_owned(), written),
            ("relayed".to_owned(), topmost),
            ("garbled".to_owned(), topmost),
            ("bare".to_owned(), now),
        ])
    );
}

#[test]
fn a_search_by_date_finds_older_mail_without_a_date() {
    for top in [true, false] {
        let mut rig = Rig::new(Pop3Retention::Keep, 1);
        rig.fake.deliver("a", "undated");
        rig.fake.deliver("b", "new");
        rig.fake.0.lock().unwrap().top = top;
        rig.sync().unwrap();
        let inbox = rig.inbox();
        let since = rig.clock.now() - 60;
        let found = rig
            .serve(&Request::Search {
                approval: None,
                mailboxes: vec![inbox],
                criteria: SearchCriteria {
                    since: Some(since),
                    subject: Some("undated".to_owned()),
                    ..SearchCriteria::default()
                },
                limit: 10,
            })
            .unwrap()
            .hits()
            .map(|(found, _)| found)
            .unwrap();
        assert_eq!(found.len(), 1, "TOP: {top}");
    }
}

#[test]
fn a_search_goes_on_past_a_message_the_server_does_not_hand_out() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    for uid in ["a", "b", "c"] {
        rig.fake.deliver(uid, uid);
    }
    rig.sync().unwrap();
    rig.fake
        .0
        .lock()
        .unwrap()
        .retr_refused
        .insert("a".to_owned());
    let inbox = rig.inbox();
    let request = Request::Search {
        approval: None,
        mailboxes: vec![inbox],
        criteria: SearchCriteria {
            body: Some("Body for".to_owned()),
            ..SearchCriteria::default()
        },
        limit: 10,
    };
    let found = rig
        .serve(&request)
        .unwrap()
        .hits()
        .map(|(found, _)| found)
        .unwrap();
    let mut subjects: Vec<&str> = found.iter().map(|hit| hit.subject.as_str()).collect();
    subjects.sort_unstable();
    assert_eq!(subjects, ["b", "c"]);
    assert!(rig.fake.calls().contains(&Call::Quit));
}

#[test]
fn uidl_absence_is_durable_even_if_quit_fails_before_the_uidl_is_reused() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("same", "first");
    rig.sync().unwrap();
    {
        let mut state = rig.fake.0.lock().unwrap();
        state.mail.clear();
        state.quit_refused = true;
    }
    assert!(is_refusal(&rig.sync().unwrap_err()));
    assert!(rig.downloaded().is_empty());
    rig.fake.0.lock().unwrap().quit_refused = false;
    rig.fake.deliver("same", "second");
    rig.sync().unwrap();
    let inbox = rig.inbox();
    let messages = rig
        .shared
        .lock()
        .unwrap()
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.subject.as_str())
            .collect::<Vec<_>>(),
        ["second", "first"]
    );
}

#[test]
fn uidl_reuse_after_removal_keeps_both_local_copies() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("reused", "first message");
    rig.sync().unwrap();
    drop(rig.fake.calls());
    rig.sync().unwrap();
    assert!(!rig.fake.calls().contains(&Call::Retr(1)));

    rig.fake.0.lock().unwrap().mail.clear();
    rig.sync().unwrap();
    assert!(rig.downloaded().is_empty());

    rig.fake.deliver("reused", "another message");
    rig.configure(|settings| settings.retention = Pop3Retention::DeleteAfterDownload);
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
        let mut rig = Rig::new(Pop3Retention::Keep, 1);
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
                approval: None,
                mailboxes: vec![inbox],
                criteria: SearchCriteria {
                    subject: Some("SEARCH".to_owned()),
                    ..SearchCriteria::default()
                },
                limit: 10,
            })
            .unwrap()
            .hits()
            .map(|(found, _)| found)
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
fn abandoning_a_pop_search_keeps_a_retrieved_expiring_message_and_skips_the_next() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    rig.fake.deliver("a", "nonmatching");
    rig.fake.deliver("b", "search target");
    rig.fake.deliver("c", "new");
    rig.sync().unwrap();
    drop(rig.fake.calls());
    let approval = crate::driver::SearchApproval::default();
    {
        let mut state = rig.fake.0.lock().unwrap();
        state.expire = Some(PopExpire::Days(0));
        state.stop_on_retr = Some(approval.abandon.clone());
    }
    let inbox = rig.inbox();
    let result = rig.serve(&Request::Search {
        approval: Some(approval),
        mailboxes: vec![inbox],
        criteria: SearchCriteria {
            subject: Some("search".to_owned()),
            ..SearchCriteria::default()
        },
        limit: 10,
    });
    assert!(matches!(result, Err(Error::SearchStopped)));
    let calls = rig.fake.calls();
    assert!(calls.contains(&Call::Retr(1)));
    assert!(!calls.contains(&Call::Retr(2)));
    let row = rig.shared.lock().unwrap().mailbox(inbox).unwrap().unwrap();
    assert_eq!(row.mailbox.total, 2);
    assert!(row.mailbox.has_older);
}

#[test]
fn search_keeps_even_nonmatching_messages_the_server_may_drop_once_retrieved() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    rig.fake.deliver("a", "search target");
    rig.fake.deliver("b", "nonmatching");
    rig.fake.deliver("c", "new");
    rig.sync().unwrap();
    rig.fake.0.lock().unwrap().expire = Some(PopExpire::Days(0));
    let inbox = rig.inbox();
    let found = rig
        .serve(&Request::Search {
            approval: None,
            mailboxes: vec![inbox],
            criteria: SearchCriteria {
                subject: Some("search".to_owned()),
                ..SearchCriteria::default()
            },
            limit: 10,
        })
        .unwrap()
        .hits()
        .map(|(found, _)| found)
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(rig.fake.remaining(), ["a", "b", "c"]);
    let row = rig.shared.lock().unwrap().mailbox(inbox).unwrap().unwrap();
    assert_eq!(row.mailbox.total, 3);
    assert!(!row.mailbox.has_older);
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
            settings: ServerSettings::Pop3(settings(Pop3Retention::Keep)),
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
        engine
            .query(Query::Attachment {
                message,
                part,
                range: None,
            })
            .unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(vec![0, 1, 2]))
    );
    assert_eq!(
        engine
            .query(Query::Attachment {
                message,
                part: PartId("2".to_owned()),
                range: Some((1, 5)),
            })
            .unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(vec![1, 2]))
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
fn a_token_kept_from_earlier_is_renewed_once_when_the_server_rejects_it() {
    for (taken, succeeds) in [("token-2", true), ("token-3", false)] {
        let mut rig = Rig::new(Pop3Retention::Keep, 10);
        rig.configure(|settings| settings.auth = Auth::OAuth2(OAuthProvider::Google));
        rig.shared
            .secrets
            .set(SecretSlot::OAuthRefresh(rig.account), "google\nrefresh")
            .unwrap();
        rig.fake.0.lock().unwrap().bearer = Some("token-1".to_owned());
        rig.sync().unwrap();
        // The provider revokes the token before it expires.
        rig.fake.0.lock().unwrap().bearer = Some(taken.to_owned());
        rig.fake.0.lock().unwrap().offered.clear();

        let outcome = rig.sync();

        if succeeds {
            outcome.unwrap();
        } else {
            let error = outcome.unwrap_err();
            assert!(
                matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Rejected),
                "{error:?}"
            );
        }
        assert_eq!(rig.fake.0.lock().unwrap().offered, ["token-1", "token-2"]);
    }
}

#[test]
fn a_server_that_rejects_even_a_new_token_is_reported_as_refusing_the_login() {
    let fixture = Fixture::new();
    let account = fixture.account("ada@example.com").id;
    let mut oauth = settings(Pop3Retention::Keep);
    oauth.auth = Auth::OAuth2(OAuthProvider::Google);
    fixture
        .storage
        .clone()
        .set_account_settings(account, &ServerSettings::Pop3(oauth))
        .unwrap();
    fixture
        .secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    let fake = Fake::default();
    let mut services = fixture.services();
    services.pop3 = Box::new(fake.clone());
    services.authorizer = Box::new(Issuer::default());
    // The engine syncs the account as it starts: the login waits for the lock.
    let held = fake.0.lock().unwrap();
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    drop(held);

    let failure = loop {
        if let Event::SyncStateChanged(state) = events.recv_blocking().unwrap()
            && let SyncState::Failed(failure) = state.state
        {
            break failure;
        }
    };

    assert_eq!(failure.kind, FailureKind::Unauthenticated, "{failure}");
    assert_eq!(fake.0.lock().unwrap().offered, ["token-1"]);
}

#[test]
fn new_mail_follows_the_upsert_of_mail_that_arrives_after_the_first_download_only() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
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
                vip: Vec::new(),
                personal: vec![arrived],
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

#[test]
fn mail_of_a_blocked_sender_that_arrives_is_kept_out_of_the_inbox() {
    let mut rig = Rig::new(Pop3Retention::Keep, 5);
    rig.fake.deliver("a", "a");
    rig.sync().unwrap();
    rig.shared
        .lock()
        .unwrap()
        .decide_senders(
            &["sender@example.test".to_owned()],
            Some(fluxmail_proto::SenderDecision::Block),
        )
        .unwrap();
    let events = rig.shared.subscribe();

    rig.fake.deliver("b", "b");
    rig.sync().unwrap();

    let events: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::NewMail { .. })),
        "{events:?}"
    );
    let inbox = rig.inbox();
    let storage = rig.shared.lock().unwrap();
    let listed: Vec<String> = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap()
        .into_iter()
        .map(|message| message.subject)
        .collect();
    assert_eq!(listed, ["a"]);
    let shown = storage.shown_mailboxes(Some(rig.account)).unwrap();
    let shown = shown.iter().find(|mailbox| mailbox.id == inbox).unwrap();
    assert_eq!((shown.total, shown.unread), (1, 1));
}

/// A day in seconds, for the clock.
const DAY_SECONDS: i64 = 24 * 60 * 60;

fn local_messages(rig: &Rig, role: MailboxRole) -> Vec<MessageId> {
    let storage = rig.shared.lock().unwrap();
    let mailbox = storage
        .mailboxes(Some(rig.account))
        .unwrap()
        .into_iter()
        .find(|row| row.mailbox.role == role)
        .unwrap()
        .mailbox
        .id;
    storage
        .messages(MessageScope::Mailbox(mailbox), None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.id)
        .collect()
}

fn deleted(calls: &[Call]) -> Vec<u32> {
    calls
        .iter()
        .filter_map(|call| match call {
            Call::Dele(numbers) => Some(numbers.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The UIDLs the ledger holds, without the maildrop's prefix.
fn ledger(rig: &Rig) -> Vec<String> {
    let prefix = maildrop_prefix(&rig.driver.settings);
    let mut uids: Vec<String> = rig
        .downloaded()
        .keys()
        .filter_map(|key| key.strip_prefix(prefix.as_str()).map(str::to_owned))
        .collect();
    uids.sort();
    uids
}

#[test]
fn keep_never_deletes_and_forgets_only_what_the_server_dropped() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("a", "a");
    rig.fake.deliver("b", "b");
    rig.sync().unwrap();
    rig.clock.set(rig.clock.now() + 400 * DAY_SECONDS);
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    assert_eq!(rig.fake.remaining(), ["a", "b"]);
    assert_eq!(ledger(&rig), ["a", "b"]);

    rig.fake
        .0
        .lock()
        .unwrap()
        .mail
        .retain(|(uid, _)| uid != "a");
    rig.sync().unwrap();
    assert_eq!(ledger(&rig), ["b"]);
}

#[test]
fn delete_after_days_waits_for_the_age_counted_from_the_download() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDays(3), 10);
    rig.fake.deliver("old", "old");
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    let first = rig.clock.now();

    // A message that arrives later is counted from its own download.
    rig.clock.set(first + 2 * DAY_SECONDS);
    rig.fake.deliver("new", "new");
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    assert_eq!(rig.fake.remaining(), ["old", "new"]);

    // Exactly three days after the first download: it is due, the second
    // one is not. Another sync does not redownload what is left.
    rig.clock.set(first + 3 * DAY_SECONDS - 1);
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    rig.clock.set(first + 3 * DAY_SECONDS);
    rig.sync().unwrap();
    let calls = rig.fake.calls();
    assert_eq!(deleted(&calls), [1]);
    assert!(calls.contains(&Call::Quit));
    assert_eq!(rig.fake.remaining(), ["new"]);
    assert_eq!(ledger(&rig), ["new"]);

    rig.clock.set(first + 5 * DAY_SECONDS);
    rig.sync().unwrap();
    let calls = rig.fake.calls();
    assert!(!calls.iter().any(|call| matches!(call, Call::Retr(_))));
    assert_eq!(deleted(&calls), [1]);
    assert!(rig.fake.remaining().is_empty());
    assert!(ledger(&rig).is_empty());
    assert_eq!(local_messages(&rig, MailboxRole::Inbox).len(), 2);
}

#[test]
fn a_ledger_older_than_the_timestamps_does_not_make_mail_due_at_once() {
    // Rows from before downloads were timed carry the time of the migration,
    // which the ledger hands back as the download time: nothing is due until
    // the policy's days have passed from there.
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.fake.deliver("a", "a");
    rig.sync().unwrap();
    rig.configure(|settings| settings.retention = Pop3Retention::DeleteAfterDays(30));
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    rig.clock.set(rig.clock.now() + 30 * DAY_SECONDS);
    rig.sync().unwrap();
    assert_eq!(deleted(&rig.fake.calls()), [1]);
}

#[test]
fn delete_when_deleted_locally_follows_trash_and_removal_but_not_other_folders() {
    let mut rig = Rig::new(Pop3Retention::DeleteWhenDeletedLocally, 10);
    for uid in ["a", "b", "c", "d"] {
        rig.fake.deliver(uid, uid);
    }
    rig.sync().unwrap();
    assert!(deleted(&rig.fake.calls()).is_empty());
    assert_eq!(rig.fake.remaining(), ["a", "b", "c", "d"]);

    let inbox = local_messages(&rig, MailboxRole::Inbox);
    assert_eq!(inbox.len(), 4);
    let subject = |rig: &Rig, id: MessageId| {
        rig.shared
            .lock()
            .unwrap()
            .summaries(&[id])
            .unwrap()
            .remove(0)
            .subject
    };
    let by_subject = |name: &str| *inbox.iter().find(|id| subject(&rig, **id) == name).unwrap();
    let role_id = |role| {
        rig.shared
            .lock()
            .unwrap()
            .mailboxes(Some(rig.account))
            .unwrap()
            .into_iter()
            .find(|row| row.mailbox.role == role)
            .unwrap()
            .mailbox
            .id
    };
    let (a, b, c) = (by_subject("a"), by_subject("b"), by_subject("c"));
    let (archive, trash) = (role_id(MailboxRole::Archive), role_id(MailboxRole::Trash));
    {
        let mut storage = rig.shared.lock().unwrap();
        // `a` is archived (still kept), `b` trashed, `c` removed for good.
        storage.move_messages(&[a], archive, false).unwrap();
        storage.move_messages(&[b], trash, false).unwrap();
        storage.delete_messages(&[c]).unwrap();
    }
    rig.sync().unwrap();
    let calls = rig.fake.calls();
    assert_eq!(deleted(&calls), [2, 3]);
    assert!(!calls.iter().any(|call| matches!(call, Call::Retr(_))));
    assert_eq!(rig.fake.remaining(), ["a", "d"]);
    assert_eq!(ledger(&rig), ["a", "d"]);
}

#[test]
fn no_expire_announcement_has_a_message_deleted_that_the_person_keeps() {
    // Gmail announces `EXPIRE 0` and trashes what is deleted over POP.
    for expire in [
        None,
        Some(PopExpire::Never),
        Some(PopExpire::Days(0)),
        Some(PopExpire::Days(30)),
    ] {
        for chosen in [
            Pop3Retention::Keep,
            Pop3Retention::DeleteAfterDays(30),
            Pop3Retention::DeleteWhenDeletedLocally,
        ] {
            let mut rig = Rig::new(chosen, 10);
            rig.fake.0.lock().unwrap().expire = expire;
            rig.fake.deliver("a", "a");
            rig.sync().unwrap();
            rig.sync().unwrap();
            assert!(
                deleted(&rig.fake.calls()).is_empty(),
                "{expire:?} {chosen:?}"
            );
            assert_eq!(rig.fake.remaining(), ["a"], "{expire:?} {chosen:?}");
        }
    }
}

#[test]
fn a_message_that_drops_the_connection_is_passed_over_and_tried_again_later() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    rig.sync().unwrap();
    let events = rig.shared.subscribe();
    for uid in ["a", "b", "c"] {
        rig.fake.deliver(uid, uid);
    }
    rig.fake
        .0
        .lock()
        .unwrap()
        .retr_dropped
        .insert("a".to_owned());
    for _ in 0..3 {
        assert!(!rig.driver.take_incomplete());
        rig.sync().unwrap_err();
        assert!(rig.downloaded().is_empty());
    }
    assert!(rig.driver.take_incomplete());
    rig.fake.calls();

    // The others come in without it.
    rig.sync().unwrap();
    assert_eq!(rig.downloaded().len(), 2);
    assert!(!rig.fake.calls().contains(&Call::Retr(1)));
    assert!(!rig.driver.take_incomplete());

    // Its next try ends the connection again: the round still counts.
    rig.clock.set(rig.clock.now() + 3600);
    rig.fake.deliver("d", "d");
    rig.sync().unwrap();
    let calls = rig.fake.calls();
    assert_eq!(
        calls.iter().filter(|call| **call == Call::Retr(1)).count(),
        1
    );
    assert_eq!(rig.downloaded().len(), 3);

    rig.fake.0.lock().unwrap().retr_dropped.clear();
    rig.sync().unwrap();
    assert!(!rig.fake.calls().contains(&Call::Retr(1)));
    rig.clock.set(rig.clock.now() + 3600);
    rig.sync().unwrap();
    assert_eq!(rig.downloaded().len(), 4);
    let announced: usize = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::NewMail { messages, .. } => Some(messages.len()),
            _ => None,
        })
        .sum();
    assert_eq!(announced, 4);
}

#[test]
fn messages_that_drop_the_connection_do_not_keep_others_on_the_server() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 10);
    rig.sync().unwrap();
    for uid in ["a", "b"] {
        rig.fake.deliver(uid, uid);
        rig.fake
            .0
            .lock()
            .unwrap()
            .retr_dropped
            .insert(uid.to_owned());
    }
    for _ in 0..6 {
        rig.sync().unwrap_err();
    }
    rig.fake.deliver("c", "c");
    // One of the two is due for another try in every round.
    for _ in 0..2 {
        rig.clock.set(rig.clock.now() + 3600);
        rig.sync().unwrap();
    }
    assert_eq!(rig.fake.remaining(), ["a", "b"]);
    rig.fake.calls();
    rig.clock.set(rig.clock.now() + 3600);
    rig.sync().unwrap();
    assert!(
        rig.fake
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Retr(_)))
    );
}

#[test]
fn a_first_page_that_drops_the_connection_does_not_end_the_backlog() {
    let mut rig = Rig::new(Pop3Retention::DeleteAfterDownload, 1);
    for uid in ["old", "mid", "new"] {
        rig.fake.deliver(uid, uid);
    }
    rig.fake
        .0
        .lock()
        .unwrap()
        .retr_dropped
        .insert("new".to_owned());
    for _ in 0..3 {
        rig.sync().unwrap_err();
    }
    rig.sync().unwrap();
    assert_eq!(rig.fake.remaining(), ["old", "new"]);
    rig.sync().unwrap();
    assert_eq!(rig.fake.remaining(), ["new"]);
}

#[test]
fn a_message_the_listing_leaves_out_is_neither_forgotten_nor_news_again() {
    let mut rig = Rig::new(Pop3Retention::Keep, 1);
    rig.fake.deliver("old", "old");
    rig.fake.deliver("new", "new");
    rig.sync().unwrap();
    let ledger_before = ledger(&rig);
    let events = rig.shared.subscribe();

    // Neither the downloaded message nor the deferred one is listed.
    rig.fake.0.lock().unwrap().unlisted = HashSet::from(["old".to_owned(), "new".to_owned()]);
    rig.sync().unwrap();
    assert_eq!(ledger(&rig), ledger_before);

    rig.fake.0.lock().unwrap().unlisted.clear();
    rig.fake.calls();
    rig.sync().unwrap();
    assert!(
        !rig.fake
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Retr(_) | Call::Dele(_)))
    );
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::NewMail { .. }))
    );
}

#[test]
fn a_refusal_that_may_be_about_timing_is_waited_out_by_an_account_that_has_synced() {
    let wait = Duration::from_secs(15 * 60);
    let throttled = RemoteError::new(RemoteErrorKind::Rejected, "login frequency limited")
        .with_retry_after(wait);
    let kind = |result: Result<(), Error>| match result {
        Err(Error::Remote(error)) => (error.kind, error.retry_after),
        other => panic!("expected a refused sign-in, got {other:?}"),
    };
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    let refuse = |rig: &Rig, refusal: Option<&RemoteError>| {
        rig.fake.0.lock().unwrap().sign_in_refused = refusal.cloned();
    };

    // A new account is told that its login was refused.
    refuse(&rig, Some(&throttled));
    assert_eq!(kind(rig.sync()).0, RemoteErrorKind::Rejected);

    refuse(&rig, None);
    rig.sync().unwrap();
    refuse(&rig, Some(&throttled));
    let start = rig.clock.now();
    assert_eq!(kind(rig.sync()), (RemoteErrorKind::Unreachable, Some(wait)));
    // A sign-in the server takes starts the doubt over.
    refuse(&rig, None);
    rig.clock.set(start + 3600);
    rig.sync().unwrap();
    refuse(&rig, Some(&throttled));
    rig.clock.set(start + 3 * 3600);
    assert_eq!(kind(rig.sync()).0, RemoteErrorKind::Unreachable);
    // Nothing was tried for a night: that is no long stretch of refusals.
    let start = start + 12 * 3600;
    for half_hours in 0..4 {
        rig.clock.set(start + half_hours * 1800);
        assert_eq!(kind(rig.sync()).0, RemoteErrorKind::Unreachable);
    }
    // Refused for hours on end, the password is the likelier cause.
    rig.clock.set(start + 4 * 1800);
    assert_eq!(kind(rig.sync()).0, RemoteErrorKind::Rejected);

    // Credentials the server took since then are given the same time.
    refuse(&rig, None);
    super::verify(
        &rig.shared,
        rig.account,
        &settings(Pop3Retention::Keep),
        None,
    )
    .unwrap();
    refuse(&rig, Some(&throttled));
    assert_eq!(kind(rig.sync()).0, RemoteErrorKind::Unreachable);
}

#[test]
fn the_login_delay_the_server_announces_is_the_least_poll_interval() {
    let mut rig = Rig::new(Pop3Retention::Keep, 10);
    let full = rig.shared.options.poll_interval;
    assert_eq!(rig.driver.min_poll_interval(), None);
    rig.fake.0.lock().unwrap().login_delay = Some(Duration::from_secs(900));
    rig.fake.deliver("a", "a");
    rig.sync().unwrap();
    assert_eq!(
        rig.driver.min_poll_interval(),
        Some(Duration::from_secs(900))
    );
    // A server that stops announcing it stops asking. Then only full rounds
    // sign in, unless the person chose how often to look.
    rig.fake.0.lock().unwrap().login_delay = None;
    rig.sync().unwrap();
    assert_eq!(rig.driver.min_poll_interval(), Some(full));
    rig.shared
        .lock()
        .unwrap()
        .set_account_sync_interval(rig.account, Some(30))
        .unwrap();
    rig.sync().unwrap();
    assert_eq!(rig.driver.min_poll_interval(), None);
}
