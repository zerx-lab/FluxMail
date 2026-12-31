use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_channel::Receiver;
use fluxmail_proto::{
    Account, AccountId, AccountSync, Auth, Command, ComposeId, Draft, DsnNotify, DsnRequest,
    DsnReturn, EmailAddress, Event, Failure, FailureKind, GraphSettings, IdentityFields,
    JmapSettings, MailboxRole, MessageId, MessageScope, OAuthProvider, OutboxId, OutboxItem,
    OutboxKind, OutboxState, Query, Response, ServerSettings, SyncState,
};

use super::Engine;
use crate::driver::store::tests::{Action, NativeGrant, Script};
use crate::engine::authorize::resolve_token;
use crate::shared::{Ctx, Shared, Signals};
use crate::testing::{Call, FakeServer, Fixture, imap_settings, manual_sync, person, seen, unseen};
use crate::{
    AuthError, AuthErrorKind, Authorizer, Clock, Credential, Envelope, Error, ListVerifier, Login,
    MailboxRecord, NewOutbox, OutboxPhase, PendingGrant, Refreshed, RemoteError, RemoteErrorKind,
    SecretSlot, Secrets, Services, Storage, StoreConnector, StoreFeatures, StoreSession,
    Submission, SubmissionFeatures, Submitter, Token, TokenPurpose, UnsubscribeHttp, parse,
};

mod burl;
mod staged;

#[derive(Clone, Default)]
struct Smtp(Arc<Mutex<SmtpState>>);

#[derive(Default)]
struct SmtpState {
    connect_errors: VecDeque<RemoteErrorKind>,
    send_errors: VecDeque<RemoteErrorKind>,
    sends: Vec<(Envelope, Vec<u8>)>,
    max_size: Option<u64>,
    future_release: Option<crate::FutureRelease>,
    max_recipients: Option<u32>,
    max_recipient_domains: Option<u32>,
    max_transactions: Option<u32>,
    dsn: bool,
    require_tls: bool,
    deliver_by: Option<u32>,
    /// The enhanced status code the failed sends carry.
    send_status: Option<&'static str>,
    /// Fails, once, the send that finds this many sends recorded.
    refuse_at: Option<(usize, RemoteErrorKind)>,
    connects: u32,
    quits: u32,
    /// Whether the server takes `BURL` with an IMAP URL.
    burl_imap: bool,
    /// What `BURL` was asked for: the envelope, the URL and the message the
    /// URL names.
    url_sends: Vec<(Envelope, String, Vec<u8>)>,
    /// Fails the next `BURL` sends with these kinds.
    url_errors: VecDeque<RemoteErrorKind>,
    /// The recipients the server takes at once without saying so: a session
    /// learns it from the refusal of the rest, and a new one starts afresh.
    unstated_limit: Option<u32>,
    /// Where the server files a copy of what it sends by itself.
    files_into: Option<FakeServer>,
    /// The access token the server takes no more.
    revoked: Option<&'static str>,
}

impl Submitter for Smtp {
    fn connect(
        &self,
        _: &fluxmail_proto::Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn Submission>, RemoteError> {
        let mut state = self.0.lock().unwrap();
        if let Some(kind) = state.connect_errors.pop_front() {
            return Err(RemoteError::new(kind, "test: submission login unavailable"));
        }
        if matches!(login.credential, Credential::Bearer(token) if state.revoked == Some(token)) {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "test: the token was revoked",
            ));
        }
        state.connects += 1;
        if state.unstated_limit.is_some() {
            state.max_recipients = None;
        }
        drop(state);
        Ok(Box::new(self.clone()))
    }
}

impl Submission for Smtp {
    fn features(&self) -> SubmissionFeatures {
        let state = self.0.lock().unwrap();
        SubmissionFeatures {
            max_size: state.max_size,
            future_release: state.future_release,
            max_recipients: state.max_recipients,
            max_recipient_domains: state.max_recipient_domains,
            max_transactions: state.max_transactions,
            dsn: state.dsn,
            require_tls: state.require_tls,
            deliver_by: state.deliver_by,
            burl_imap: state.burl_imap,
            ..SubmissionFeatures::default()
        }
    }

    fn send(&mut self, envelope: &Envelope, raw: &[u8]) -> Result<(), RemoteError> {
        let mut state = self.0.lock().unwrap();
        if let Some(limit) = state.unstated_limit
            && envelope.recipients.len() > usize::try_from(limit).unwrap()
        {
            state.max_recipients = Some(limit);
            return Err(RemoteError::new(
                RemoteErrorKind::Deferred,
                "test: too many recipients",
            ));
        }
        let refused = state
            .refuse_at
            .filter(|(at, _)| state.sends.len() >= *at)
            .map(|(_, kind)| kind);
        if refused.is_some() {
            state.refuse_at = None;
        }
        state.sends.push((envelope.clone(), raw.to_vec()));
        match refused.or_else(|| state.send_errors.pop_front()) {
            Some(kind) => {
                let error = RemoteError::new(kind, "test: reply lost after DATA");
                Err(match state.send_status {
                    Some(status) => error.with_status(status),
                    None => error,
                })
            }
            None => {
                if let Some(server) = &state.files_into {
                    server.deliver_raw("Sent", raw, seen());
                }
                Ok(())
            }
        }
    }

    fn send_url(
        &mut self,
        envelope: &Envelope,
        url: &str,
        message: &[u8],
    ) -> Result<(), RemoteError> {
        let mut state = self.0.lock().unwrap();
        state
            .url_sends
            .push((envelope.clone(), url.to_owned(), message.to_vec()));
        match state.url_errors.pop_front() {
            Some(kind) => Err(RemoteError::new(kind, "test: BURL answered with a failure")),
            None => Ok(()),
        }
    }

    fn interrupter(&self) -> Option<Arc<dyn crate::Interrupt>> {
        None
    }

    fn quit(&mut self) {
        self.0.lock().unwrap().quits += 1;
    }
}

#[derive(Clone, Default)]
struct Http(Arc<Mutex<Vec<String>>>);

impl UnsubscribeHttp for Http {
    fn allows_url(&self, url: &str) -> bool {
        !url.starts_with("https://localhost/")
    }

    fn post_one_click(&self, url: &str) -> Result<(), fluxmail_proto::UnsubscribeError> {
        self.0.lock().unwrap().push(url.to_owned());
        if url.ends_with("/blocked") {
            return Err(fluxmail_proto::UnsubscribeError::Blocked);
        }
        Ok(())
    }
}

struct Verifier(bool);

impl ListVerifier for Verifier {
    fn permits_one_click(
        &self,
        _: &[u8],
        _: &[String],
        _: Option<i64>,
    ) -> Result<bool, RemoteError> {
        Ok(self.0)
    }
}

fn start(fixture: &Fixture, smtp: &Smtp, http: Http) -> (Engine, Receiver<Event>) {
    start_with_verifier(fixture, smtp, http, true)
}

fn start_with_verifier(
    fixture: &Fixture,
    smtp: &Smtp,
    http: impl UnsubscribeHttp + 'static,
    verified: bool,
) -> (Engine, Receiver<Event>) {
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    services.unsubscribe_http = Box::new(http);
    services.list_verifier = Box::new(Verifier(verified));
    open(fixture, services)
}

/// Opens an engine over `services` and waits out its first sync round.
fn open(fixture: &Fixture, services: Services) -> (Engine, Receiver<Event>) {
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    until(&events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        )
    });
    (engine, events)
}

/// Waits until the worker has seen to what was asked of the outbox before:
/// it answers a request only after that. A pass over the outbox announces no
/// `Idle` of its own.
fn settled(engine: &Engine, account: AccountId) {
    let nothing = crate::driver::Request::Thread { links: Vec::new() };
    engine.shared.ask(account, nothing).unwrap();
}

fn setup() -> (Fixture, AccountId, Smtp) {
    let fixture = Fixture::new();
    fixture
        .server
        .add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fixture
        .server
        .add_mailbox("Drafts", Some(MailboxRole::Drafts));
    fixture.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    let account = fixture.configured_account("ada@example.com").id;
    (fixture, account, Smtp::default())
}

fn until(events: &Receiver<Event>, predicate: impl Fn(&Event) -> bool) -> Event {
    loop {
        let event = events.recv_blocking().unwrap();
        if predicate(&event) {
            return event;
        }
    }
}

fn sync(engine: &Engine, events: &Receiver<Event>, account: AccountId) {
    while events.try_recv().is_ok() {}
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    // A round already under way may still be ending: its `Idle` does not
    // answer this request, the round that starts after it does.
    until(events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Syncing,
                ..
            })
        )
    });
    until(events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        )
    });
}

fn draft(account: AccountId) -> Draft {
    Draft {
        compose: ComposeId(42),
        account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        to: vec![person(None, "recipient@example.com")],
        cc: Vec::new(),
        bcc: vec![person(None, "blind@example.org")],
        subject: "Test send".into(),
        text: Some("Some body text".into()),
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

fn queue(engine: &Engine, draft: Draft) {
    engine
        .execute(Command::SendMessage {
            draft,
            replaces: None,
        })
        .unwrap();
}

fn outbox(engine: &Engine) -> Vec<OutboxItem> {
    match engine.query(Query::Outbox).unwrap() {
        Response::Outbox(items) => items,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn failed(events: &Receiver<Event>, kind: FailureKind) -> OutboxId {
    let event = until(events, |event| {
        matches!(event, Event::OutboxChanged(items)
        if items.first().is_some_and(|item| matches!(&item.state, OutboxState::Failed(error) if error.kind == kind)))
    });
    match event {
        Event::OutboxChanged(items) => items.first().unwrap().id,
        _ => panic!("unexpected event: {event:?}"),
    }
}

fn latest(engine: &Engine, role: MailboxRole) -> MessageId {
    match engine
        .query(Query::Messages {
            scope: MessageScope::Role(role),
            before: None,
            limit: 1,
        })
        .unwrap()
    {
        Response::Messages(items) => items.first().unwrap().id,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn failure_of(engine: &Engine, id: OutboxId) -> Failure {
    match outbox(engine)
        .into_iter()
        .find(|item| item.id == id)
        .map(|item| item.state)
    {
        Some(OutboxState::Failed(failure)) => failure,
        state => panic!("expected a failed entry, found {state:?}"),
    }
}

#[test]
fn reviewed_reply_rechecks_new_direct_copies_and_other_composers_under_the_queue_lock() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw("INBOX", b"From: Bob <bob@example.org>\r\nMessage-ID: <ticket@example.org>\r\nSubject: Help\r\n\r\nquestion", unseen());
    fixture.server.deliver_raw("Sent",b"Message-ID: <branch@example.org>\r\nSubject: Re: Help\r\nIn-Reply-To: <other@example.org>\r\nReferences: <ticket@example.org> <other@example.org>\r\n\r\nlater",seen());
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let read = || {
        let Response::ReplyActivity(found) = engine
            .query(Query::ReplyActivity {
                source: fluxmail_proto::ReplySource::Original(original),
            })
            .unwrap()
        else {
            panic!("missing reply activity")
        };
        found
    };
    let submit = |reviewed, compose| {
        engine.execute(Command::SendReviewedReply {
            draft: Draft {
                reply_of: Some(original),
                compose: ComposeId(compose),
                ..draft(account)
            },
            replaces: None,
            timing: fluxmail_proto::ReplyTiming::Later {
                at: 1_900_000_000,
                server_hold: false,
            },
            reviewed: Box::new(reviewed),
        })
    };
    let baseline = read();
    assert!(baseline.comparable && baseline.sent.is_empty() && baseline.queued.is_empty());
    fixture.server.deliver_raw("Sent",b"Message-ID: <direct@example.org>\r\nSubject: Resolved\r\nIn-Reply-To: <ticket@example.org>\r\n\r\ndone",seen());
    sync(&engine, &events, account);
    assert!(matches!(
        submit(baseline, 101),
        Err(Error::ReplyActivityChanged)
    ));
    assert!(outbox(&engine).is_empty());
    let direct = read();
    assert_eq!(direct.sent.len(), 1);
    assert_eq!(
        direct.sent.first().unwrap().id,
        latest(&engine, MailboxRole::Sent)
    );
    submit(direct.clone(), 102).unwrap();
    assert!(matches!(
        submit(direct, 103),
        Err(Error::ReplyActivityChanged)
    ));
    let held = read();
    assert_eq!(held.queued.len(), 1);
    assert_eq!(outbox(&engine).len(), 1);
    engine
        .execute(Command::CancelOutgoing {
            id: *held.queued.first().unwrap(),
        })
        .unwrap();
    assert!(read().queued.is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn smtp_keeps_blind_addresses_out_of_wire_and_sent_copy_and_marks_reply() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw("INBOX", b"From: Bob <bob@example.org>\r\nMessage-ID: <original@example.org>\r\nReferences: <older@example.org>\r\nSubject: Original\r\n\r\nbody", unseen());
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let mut reply = draft(account);
    reply.reply_of = Some(original);
    queue(&engine, reply);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert!(outbox(&engine).is_empty());
    let sent = latest(&engine, MailboxRole::Sent);
    let stored = fixture.storage.message_body(sent).unwrap().unwrap();
    let state = smtp.0.lock().unwrap();
    let (envelope, wire) = state.sends.first().unwrap();
    assert_eq!(
        envelope.recipients,
        ["recipient@example.com", "blind@example.org"]
    );
    assert_eq!(stored, *wire);
    assert!(!String::from_utf8_lossy(wire).contains("blind@example.org"));
    let listing = parse::listing(wire);
    assert_eq!(listing.in_reply_to, ["original@example.org"]);
    assert_eq!(
        listing.references,
        ["older@example.org", "original@example.org"]
    );
    assert!(
        fixture
            .storage
            .message_location(original)
            .unwrap()
            .unwrap()
            .flags
            .answered
    );
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn offline_login_failure_can_retry_but_lost_acceptance_never_retries_automatically() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::Unreachable);
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unavailable);
    sync(&engine, &events, account);
    assert!(matches!(
        &outbox(&engine).first().unwrap().state,
        OutboxState::Failed(error) if error.kind == FailureKind::Unconfirmed
    ));
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn a_lost_answer_stored_as_a_conflict_by_an_earlier_version_is_unconfirmed_after_a_start() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unconfirmed);
    drop(engine);
    let mut storage = fixture.storage.clone();
    let old = Failure::new(FailureKind::Conflict, "Delivery could not be confirmed.");
    storage
        .set_outbox_state(id, &OutboxState::Failed(old))
        .unwrap();

    let (engine, _events) = start(&fixture, &smtp, Http::default());
    assert_eq!(
        outbox(&engine).first().unwrap().state,
        OutboxState::Failed(Failure::new(
            FailureKind::Unconfirmed,
            "Delivery could not be confirmed."
        ))
    );
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn a_message_sent_during_a_short_outage_leaves_by_itself_without_a_sync() {
    let (fixture, account, smtp) = setup();
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(
        services,
        crate::EngineOptions {
            retry_base: std::time::Duration::from_millis(1),
            ..manual_sync(50)
        },
    );
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    until(&events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        )
    });
    fixture.server.clear_calls();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .extend([RemoteErrorKind::Unreachable, RemoteErrorKind::Unreachable]);

    queue(&engine, draft(account));
    failed(&events, FailureKind::Unavailable);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    let calls = fixture.server.calls();
    assert!(!calls.contains(&Call::List), "no round ran: {calls:?}");
}

#[test]
fn a_retry_that_never_left_does_not_make_a_lost_answer_forgotten() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unconfirmed);

    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::Unreachable);
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .all(|event| !matches!(event, Event::OutgoingCanceled { .. }))
    );
}

#[test]
fn a_rate_limited_login_is_tried_again_once_the_wait_is_over() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::RateLimited);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let now = fixture.clock.now();
    queue(&engine, draft(account));
    failed(&events, FailureKind::RateLimited);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().connects, 0);

    fixture.clock.set(now + 61);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_message_waiting_for_a_rate_limit_goes_at_once_when_the_person_retries_it() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::RateLimited);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::RateLimited);

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    sync(&engine, &events, account);

    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn restart_resumes_an_accepted_copy_and_quarantines_an_interrupted_submission() {
    let (fixture, account, smtp) = setup();
    let mut storage = fixture.storage.clone();
    let queued = |subject: &str| NewOutbox {
        compose: ComposeId(42),
        account,
        kind: OutboxKind::Send,
        phase: OutboxPhase::Ready,
        raw: format!("Message-ID: <{subject}@example.com>\r\nSubject: {subject}\r\n\r\nbody")
            .into_bytes(),
        envelope: Envelope::new("ada@example.com", vec!["recipient@example.org".into()]),
        subject: subject.into(),
        to: Vec::new(),
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at: 0,
        schedule: None,
    };
    let accepted = storage.enqueue_outbox(queued("accepted")).unwrap().item.id;
    let uncertain = storage.enqueue_outbox(queued("uncertain")).unwrap().item.id;
    storage
        .set_outbox_progress(
            accepted,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitted),
        )
        .unwrap();
    storage
        .set_outbox_progress(
            uncertain,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitting),
        )
        .unwrap();
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    let remaining = outbox(&engine);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining.first().unwrap().id, uncertain);
    assert_eq!(
        failure_of(&engine, uncertain).kind,
        FailureKind::Unconfirmed
    );
    engine
        .execute(Command::CancelOutgoing { id: uncertain })
        .unwrap();
    assert!(outbox(&engine).is_empty());
}

#[test]
fn removing_a_failed_merge_keeps_proof_of_submission_without_promoting_lost_answers() {
    use fluxmail_proto::MergeStatus;

    for (failure, before, after, attempts) in [
        (
            FailureKind::Conflict,
            MergeStatus::Sent,
            MergeStatus::Sent,
            1,
        ),
        (
            FailureKind::Unconfirmed,
            MergeStatus::Unknown,
            MergeStatus::Unknown,
            1,
        ),
        (
            FailureKind::InvalidInput,
            MergeStatus::Failed,
            MergeStatus::Canceled,
            0,
        ),
    ] {
        let (fixture, account, smtp) = setup();
        if after == MergeStatus::Sent {
            fixture.server.set_append_limit(Some(1));
        } else if after == MergeStatus::Unknown {
            smtp.0
                .lock()
                .unwrap()
                .send_errors
                .push_back(RemoteErrorKind::Unreachable);
        } else {
            smtp.0.lock().unwrap().max_size = Some(50);
        }
        let (engine, events) = start(&fixture, &smtp, Http::default());
        let mut mail = draft(account);
        mail.bcc.clear();
        let mut queued = Vec::new();
        engine.send_all(account, [mail], None, &mut queued).unwrap();
        let id = failed(&events, failure);
        assert_eq!(queued, [id]);
        let history = || {
            let Response::MergeHistory(Some(page)) = engine
                .query(Query::MergeHistory {
                    account,
                    before: None,
                })
                .unwrap()
            else {
                panic!("missing merge history")
            };
            assert_eq!(page.batch, id);
            page.rows.first().unwrap().status
        };
        assert_eq!(history(), before);
        engine.execute(Command::CancelOutgoing { id }).unwrap();
        assert!(outbox(&engine).is_empty());
        assert_eq!(history(), after);
        assert_eq!(smtp.0.lock().unwrap().sends.len(), attempts);
        assert!(fixture.server.uids_of("Sent").is_empty());
    }
}

#[test]
fn retry_after_a_failed_sent_copy_does_not_submit_again() {
    let (fixture, account, smtp) = setup();
    fixture.server.set_append_limit(Some(1));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Conflict);
    assert!(matches!(
        fixture.storage.outbox_entry(id).unwrap().unwrap().phase,
        OutboxPhase::Appending(Some(crate::OutboxCopy::Imap { .. }))
    ));
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(fixture.server.uids_of("Sent").is_empty());

    fixture.server.set_append_limit(None);
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
}

/// Turns the refused copy of the only entry into one whose connection was
/// lost before the server stored it.
fn lose_the_copy(fixture: &Fixture, id: OutboxId) {
    fixture.server.set_append_limit(None);
    fixture
        .storage
        .clone()
        .set_outbox_progress(
            id,
            Some(&OutboxState::Failed(Failure::new(
                FailureKind::Unavailable,
                "test: connection lost",
            ))),
            None,
        )
        .unwrap();
}

#[test]
fn a_sent_copy_the_server_never_stored_is_stored_by_a_later_round_without_sending_again() {
    let (fixture, account, smtp) = setup();
    fixture.server.set_append_limit(Some(1));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Conflict);
    lose_the_copy(&fixture, id);

    sync(&engine, &events, account);
    sync(&engine, &events, account);

    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn a_draft_the_server_never_stored_is_stored_by_a_later_round() {
    let (fixture, account, smtp) = setup();
    fixture.server.set_append_limit(Some(1));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::SaveDraft {
            draft: draft(account),
            replaces: None,
        })
        .unwrap();
    let id = failed(&events, FailureKind::Conflict);
    lose_the_copy(&fixture, id);

    sync(&engine, &events, account);
    sync(&engine, &events, account);

    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Drafts"), [1]);
}

#[test]
fn a_copy_the_server_puts_off_is_stored_by_the_next_round() {
    for (sending, folder, before) in [
        (true, "Sent", OutboxPhase::Submitted),
        (false, "Drafts", OutboxPhase::Ready),
    ] {
        let (fixture, account, smtp) = setup();
        fixture
            .server
            .put_off(Some(|call| matches!(call, Call::Append { .. })));
        let (engine, events) = start(&fixture, &smtp, Http::default());
        if sending {
            queue(&engine, draft(account));
        } else {
            engine
                .execute(Command::SaveDraft {
                    draft: draft(account),
                    replaces: None,
                })
                .unwrap();
        }
        let id = failed(&events, FailureKind::Unavailable);
        let failure = failure_of(&engine, id);
        assert!(!failure.message.contains("duplicate"), "{failure:?}");
        let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
        assert_eq!(entry.phase, before, "{folder}");

        fixture.server.put_off(None);
        sync(&engine, &events, account);

        assert!(outbox(&engine).is_empty(), "{folder}");
        assert_eq!(fixture.server.uids_of(folder), [1]);
        let sends = smtp.0.lock().unwrap().sends.len();
        assert_eq!(sends, usize::from(sending), "{folder}");
    }
}

#[test]
fn a_copy_the_server_filed_by_itself_is_not_stored_twice() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().files_into = Some(fixture.server.clone());
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    sync(&engine, &events, account);

    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(
        !fixture
            .server
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Append { .. }))
    );
    latest(&engine, MailboxRole::Sent);
}

#[test]
fn a_copy_is_stored_though_the_connection_is_lost_while_looking_for_it() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.server.lose_next_reply();
    queue(&engine, draft(account));
    until(&events, |event| {
        matches!(event, Event::MessageSent { .. })
            || matches!(event, Event::OutboxChanged(items)
                if items.iter().any(|item| matches!(item.state, OutboxState::Failed(_))))
    });

    assert!(outbox(&engine).is_empty(), "{:?}", outbox(&engine));
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    let calls = fixture.server.calls();
    let count = |which: fn(&Call) -> bool| calls.iter().filter(|call| which(call)).count();
    assert_eq!(count(|call| matches!(call, Call::SearchMessageId(_))), 1);
    assert_eq!(count(|call| matches!(call, Call::SearchThread(_))), 0);
    assert_eq!(count(|call| matches!(call, Call::Append { .. })), 1);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn replaces_a_draft_after_success_and_recovers_appended_uid_without_uidplus() {
    let (fixture, account, smtp) = setup();
    fixture.server.offer(|features| features.uidplus = false);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut first = draft(account);
    first.to.clear();
    first.bcc.clear();
    engine
        .execute(Command::SaveDraft {
            draft: first,
            replaces: None,
        })
        .unwrap();
    let first = match until(&events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved { message, .. } => message,
        event => panic!("unexpected event: {event:?}"),
    };
    let mut replacement = draft(account);
    replacement.subject = "Changed draft".into();
    engine
        .execute(Command::SaveDraft {
            draft: replacement,
            replaces: Some(first),
        })
        .unwrap();
    let replacement = match until(&events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved {
            compose: ComposeId(42),
            message,
            ..
        } => message,
        event => panic!("unexpected event: {event:?}"),
    };
    assert_ne!(replacement, first);
    assert!(fixture.storage.message_location(first).unwrap().is_none());
    assert_eq!(latest(&engine, MailboxRole::Drafts), replacement);
    let raw = fixture.storage.message_body(replacement).unwrap().unwrap();
    assert_eq!(
        parse::body(replacement, &raw).bcc,
        [person(None, "blind@example.org")]
    );
    sync(&engine, &events, account);
    assert_eq!(fixture.server.uids_of("Drafts"), [2]);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

fn save_draft(
    engine: &Engine,
    events: &Receiver<Event>,
    account: AccountId,
    subject: &str,
    replaces: Option<MessageId>,
) -> MessageId {
    let mut draft = draft(account);
    draft.to.clear();
    draft.bcc.clear();
    draft.subject = subject.into();
    engine
        .execute(Command::SaveDraft { draft, replaces })
        .unwrap();
    match until(events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved { message, .. } => message,
        event => panic!("unexpected event: {event:?}"),
    }
}

#[test]
fn a_replaced_draft_is_swapped_in_one_step_when_the_server_offers_replace() {
    let (fixture, account, smtp) = setup();
    fixture.server.offer(|features| features.replace = true);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let first = save_draft(&engine, &events, account, "First", None);
    let replacement = save_draft(&engine, &events, account, "Second", Some(first));
    assert_ne!(replacement, first);
    assert!(fixture.storage.message_location(first).unwrap().is_none());
    assert_eq!(latest(&engine, MailboxRole::Drafts), replacement);
    sync(&engine, &events, account);
    let calls = fixture.server.calls();
    let replaces = |call: &&Call| matches!(call, Call::Replace { uid: 1, .. });
    assert_eq!(calls.iter().filter(replaces).count(), 1);
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::Expunge { .. })),
        "the swap leaves nothing to delete: {calls:?}"
    );
    assert_eq!(fixture.server.uids_of("Drafts"), [2]);
}

#[test]
fn a_draft_the_server_will_not_swap_now_is_appended_over_and_deleted() {
    let (fixture, account, smtp) = setup();
    fixture.server.offer(|features| features.replace = true);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let first = save_draft(&engine, &events, account, "First", None);
    fixture
        .server
        .put_off(Some(|call| matches!(call, Call::Replace { .. })));
    let replacement = save_draft(&engine, &events, account, "Second", Some(first));
    assert_eq!(latest(&engine, MailboxRole::Drafts), replacement);
    sync(&engine, &events, account);
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Drafts"), [2]);
}

#[test]
fn without_replace_the_old_draft_is_appended_over_and_deleted() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let first = save_draft(&engine, &events, account, "First", None);
    save_draft(&engine, &events, account, "Second", Some(first));
    sync(&engine, &events, account);
    let calls = fixture.server.calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::Replace { .. }))
    );
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, Call::Expunge { .. }))
    );
    assert_eq!(fixture.server.uids_of("Drafts"), [2]);
}

#[test]
fn a_draft_the_server_no_longer_has_is_appended_once_the_swap_is_refused() {
    let (fixture, account, smtp) = setup();
    fixture.server.offer(|features| features.replace = true);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let first = save_draft(&engine, &events, account, "First", None);
    fixture.server.expunge("Drafts", 1);
    fixture.server.clear_calls();
    // Saving does not wait for a sync, so only the server knows that the
    // draft is gone.
    let replacement = save_draft(&engine, &events, account, "Second", Some(first));
    assert_eq!(latest(&engine, MailboxRole::Drafts), replacement);
    sync(&engine, &events, account);
    let calls = fixture.server.calls();
    let stores: Vec<&Call> = calls
        .iter()
        .filter(|call| matches!(call, Call::Replace { .. } | Call::Append { .. }))
        .collect();
    assert!(
        matches!(
            stores.as_slice(),
            [Call::Replace { uid: 1, .. }, Call::Append { .. }]
        ),
        "{calls:?}"
    );
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Drafts"), [2]);
}

#[test]
fn a_draft_over_the_append_limit_fails_for_good_without_being_uploaded() {
    let (fixture, account, smtp) = setup();
    fixture
        .server
        .offer(|features| features.max_upload = Some(50));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::SaveDraft {
            draft: draft(account),
            replaces: None,
        })
        .unwrap();
    let id = failed(&events, FailureKind::InvalidInput);
    let failure = failure_of(&engine, id);
    assert!(failure.message.contains("50 bytes"), "{}", failure.message);
    sync(&engine, &events, account);
    assert_eq!(failure_of(&engine, id), failure, "no automatic retry");
    let calls = fixture.server.calls();
    assert!(!calls.iter().any(|call| matches!(call, Call::Append { .. })));
    assert!(fixture.server.uids_of("Drafts").is_empty());
}

#[test]
fn sends_one_receipt_and_uses_one_click_before_mailto() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw("INBOX", b"From: bob@example.org\r\nMessage-ID: <original@example.org>\r\nDisposition-Notification-To: bob@example.org\r\nList-Unsubscribe: <https://lists.example.org/u/abc>, <mailto:list@example.org?subject=remove>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nBody", unseen());
    let http = Http::default();
    let (engine, events) = start(&fixture, &smtp, http.clone());
    let message = latest(&engine, MailboxRole::Inbox);
    engine.execute(Command::SendReceipt { message }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert!(engine.execute(Command::SendReceipt { message }).is_err());
    engine.execute(Command::Unsubscribe { message }).unwrap();
    assert_eq!(*http.0.lock().unwrap(), ["https://lists.example.org/u/abc"]);
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 1);
    let (envelope, bytes) = state.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["bob@example.org"]);
    let receipt = String::from_utf8_lossy(bytes);
    assert!(receipt.contains("Original-Message-ID: <original@example.org>"));
    assert!(receipt.contains("manual-action/MDN-sent-manually; displayed"));
    assert_eq!(
        fixture
            .server
            .calls()
            .iter()
            .filter(|call| matches!(call, Call::Append { .. }))
            .count(),
        1
    );
}

#[test]
fn unsigned_one_click_falls_back_to_list_mailto() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"List-Unsubscribe: <https://lists.example.org/u/abc>, <mailto:list@example.org?subject=remove&body=please%20remove>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nBody",
        unseen(),
    );
    let http = Http::default();
    let (engine, events) = start_with_verifier(&fixture, &smtp, http.clone(), false);
    let message = latest(&engine, MailboxRole::Inbox);
    engine.execute(Command::Unsubscribe { message }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert!(http.0.lock().unwrap().is_empty());
    let sends = smtp.0.lock().unwrap();
    let (envelope, bytes) = sends.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["list@example.org"]);
    assert_eq!(parse::listing(bytes).subject, "remove");
    assert_eq!(
        parse::body(message, bytes).text.as_deref().map(str::trim),
        Some("please remove")
    );
}

#[test]
fn the_address_chosen_in_the_editor_must_still_match_for_every_kind_of_submission() {
    let (fixture, account, smtp) = setup();
    let (engine, _) = start(&fixture, &smtp, Http::default());
    let id = identity_of(&engine, "ada@example.com");
    let mut draft = draft(account);
    draft.identity = Some(id);
    draft.expected_sender = Some("ada@example.com".to_owned());
    engine
        .execute(Command::UpdateIdentity {
            id,
            fields: IdentityFields {
                name: "Work".to_owned(),
                address: EmailAddress::parse("work@example.org").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
        .unwrap();

    for command in [
        Command::SaveDraft {
            draft: draft.clone(),
            replaces: None,
        },
        Command::SendMessage {
            draft: draft.clone(),
            replaces: None,
        },
        Command::SendWithUndo {
            draft: draft.clone(),
            replaces: None,
            seconds: 8,
        },
        Command::SendLater {
            draft,
            replaces: None,
            at: fixture.clock.now() + 3600,
            server_hold: false,
        },
    ] {
        let error = engine.execute(command).unwrap_err();
        assert!(matches!(error, Error::OutgoingInvalid(_)), "{error}");
    }
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn removing_default_alias_promotes_account_identity_and_last_one_stays() {
    let (fixture, account, smtp) = setup();
    let (engine, _) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::AddIdentity {
            account,
            fields: IdentityFields {
                name: " Alias ".into(),
                address: EmailAddress::parse("alias@example.org").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
        .unwrap();
    let identities = engine.identities().unwrap();
    let alias = identities
        .iter()
        .find(|identity| identity.is_default)
        .unwrap();
    assert_eq!(alias.name, "Alias");
    engine
        .execute(Command::RemoveIdentity { id: alias.id })
        .unwrap();
    let identities = engine.identities().unwrap();
    let original = identities.first().unwrap();
    assert!(original.is_default);
    assert_eq!(original.address.as_str(), "ada@example.com");
    assert!(
        engine
            .execute(Command::RemoveIdentity { id: original.id })
            .is_err()
    );
}

/// Issues `token-1`, `token-2` and `token-3`, one for each refresh.
#[derive(Default)]
struct Renewing(AtomicUsize);

impl Authorizer for Renewing {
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
        let issued = self.0.fetch_add(1, Ordering::Relaxed);
        let access_token = ["token-1", "token-2", "token-3"]
            .get(issued)
            .ok_or_else(|| AuthError::new(AuthErrorKind::Denied, "no more tokens"))?;
        Ok(Refreshed {
            token: Token {
                access_token: (*access_token).into(),
                expires_at: i64::MAX,
            },
            refresh_token: None,
        })
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

#[test]
fn a_token_revoked_before_it_expires_is_renewed_to_store_a_draft_and_to_send() {
    let (fixture, account, smtp) = setup();
    let mut settings = imap_settings();
    settings.auth = Auth::OAuth2(OAuthProvider::Google);
    fixture
        .storage
        .clone()
        .set_account_settings(account, &ServerSettings::Imap(settings))
        .unwrap();
    fixture
        .secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    fixture.server.set_bearer("token-1");
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    services.authorizer = Box::new(Renewing::default());
    let (engine, events) = open(&fixture, services);
    let outcome = |events: &Receiver<Event>| {
        until(events, |event| match event {
            Event::DraftSaved { .. } | Event::MessageSent { .. } => true,
            Event::OutboxChanged(items) => items
                .iter()
                .any(|item| matches!(item.state, OutboxState::Failed(_))),
            _ => false,
        })
    };

    fixture.server.set_bearer("token-2");
    engine
        .execute(Command::SaveDraft {
            draft: draft(account),
            replaces: None,
        })
        .unwrap();
    let saved = outcome(&events);
    assert!(matches!(saved, Event::DraftSaved { .. }), "{saved:?}");

    smtp.0.lock().unwrap().revoked = Some("token-2");
    fixture.server.set_bearer("token-3");
    queue(&engine, draft(account));
    let sent = outcome(&events);
    assert!(matches!(sent, Event::MessageSent { .. }), "{sent:?}");
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

/// A store whose server takes `token-1` no more.
struct Revoking(Script);

impl StoreConnector for Revoking {
    fn connect(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        if matches!(login.credential, Credential::Bearer("token-1")) {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "test: the token was revoked",
            ));
        }
        self.0.connect(endpoint, login)
    }
}

#[test]
fn a_token_revoked_before_it_expires_is_renewed_to_send_through_an_object_store() {
    for (settings, provider, purpose, secret) in [
        (
            ServerSettings::Graph(GraphSettings::default()),
            OAuthProvider::Microsoft,
            TokenPurpose::Graph,
            "microsoft\nrefresh",
        ),
        (
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            OAuthProvider::Google,
            TokenPurpose::Mail,
            "google\nrefresh",
        ),
    ] {
        let fixture = Fixture::new();
        let account = fixture.configured_account("ada@example.com").id;
        let mut storage = fixture.storage.clone();
        storage.set_account_settings(account, &settings).unwrap();
        fixture
            .secrets
            .set(SecretSlot::OAuthRefresh(account), secret)
            .unwrap();
        let raw = b"Message-ID: <revoked@example.com>\r\nSubject: native\r\n\r\nBody".to_vec();
        let envelope = Envelope::new("ada@example.com", vec!["bob@example.org".into()]);
        storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(42),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw: raw.clone(),
                envelope: envelope.clone(),
                subject: "native".into(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                schedule: None,
            })
            .unwrap();
        let script = Script::new([Action::Submit {
            raw,
            envelope,
            sent_folder: None,
            result: Ok(()),
        }]);
        let mut services = fixture.services();
        services.graph = Box::new(Revoking(script.clone()));
        services.gmail = Box::new(Revoking(script.clone()));
        services.authorizer = Box::new(Renewing::default());
        let shared = Shared::new(services, manual_sync(20));
        let kept = resolve_token(&shared, account, &provider, purpose).unwrap();
        assert_eq!(kept, "token-1");
        let signals = Signals::default();
        let ctx = Ctx {
            shared: &shared,
            account,
            signals: &signals,
        };

        super::drain(&ctx, || true).unwrap();

        let remaining = storage.outbox(Some(account)).unwrap();
        assert!(remaining.is_empty(), "{settings:?}: {remaining:?}");
        script.assert_done();
    }
}

#[test]
fn object_stores_submit_once_and_keep_their_own_sent_copy() {
    for settings in [
        ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.com/jmap".into(),
            username: "ada@example.com".into(),
            auth: fluxmail_proto::Auth::Password,
            account_id: None,
        }),
        ServerSettings::Graph(GraphSettings::default()),
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
    ] {
        let fixture = Fixture::new();
        let account = fixture.configured_account("ada@example.com").id;
        let jmap = matches!(settings, ServerSettings::Jmap(_));
        let gmail = matches!(settings, ServerSettings::Gmail(_));
        let mut storage = fixture.storage.clone();
        storage.set_account_settings(account, &settings).unwrap();
        if !jmap {
            fixture
                .secrets
                .set(
                    SecretSlot::OAuthRefresh(account),
                    if gmail {
                        "google\nrefresh"
                    } else {
                        "microsoft\nrefresh"
                    },
                )
                .unwrap();
        }
        let sent = storage
            .insert_mailbox(
                account,
                &MailboxRecord {
                    remote: "sent-id".into(),
                    path: vec!["Sent".into()],
                    role: MailboxRole::Sent,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
        let raw = b"Message-ID: <native@example.com>\r\nSubject: native\r\n\r\nBody".to_vec();
        let envelope = Envelope::new("ada@example.com", vec!["blind@example.org".into()]);
        storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(42),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw: raw.clone(),
                envelope: envelope.clone(),
                subject: "native".into(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                schedule: None,
            })
            .unwrap();
        let login = gmail.then_some(Action::Connect {
            username: "ada@example.com",
            bearer: "access",
        });
        let script = Script::new(login.into_iter().chain([Action::Submit {
            raw,
            envelope,
            sent_folder: jmap.then(|| "sent-id".to_owned()),
            result: Ok(()),
        }]));
        let mut services = fixture.services();
        services.jmap = Box::new(script.clone());
        services.graph = Box::new(script.clone());
        services.gmail = Box::new(script.clone());
        services.authorizer = Box::new(if gmail {
            NativeGrant(OAuthProvider::Google, TokenPurpose::Mail)
        } else {
            NativeGrant(OAuthProvider::Microsoft, TokenPurpose::Graph)
        });
        let shared = Shared::new(services, manual_sync(20));
        let signals = Signals::default();
        let ctx = Ctx {
            shared: &shared,
            account,
            signals: &signals,
        };
        super::drain(&ctx, || true).unwrap();
        let remaining = storage.outbox(Some(account)).unwrap();
        assert!(
            remaining.is_empty(),
            "{settings:?} left messages in the outbox: {remaining:?}"
        );
        script.assert_done();
        assert!(storage.newest_refs(sent.mailbox.id, 10).unwrap().is_empty());
    }
}

/// A JMAP account with a Sent and a Drafts folder.
fn jmap_account() -> (Fixture, AccountId) {
    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    let mut storage = fixture.storage.clone();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.com/jmap".into(),
                username: "ada@example.com".into(),
                auth: fluxmail_proto::Auth::Password,
                account_id: None,
            }),
        )
        .unwrap();
    for (remote, role) in [
        ("sent-id", MailboxRole::Sent),
        ("drafts-id", MailboxRole::Drafts),
    ] {
        storage
            .insert_mailbox(
                account,
                &MailboxRecord {
                    remote: remote.into(),
                    path: vec![remote.into()],
                    role,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
    }
    (fixture, account)
}

#[test]
fn a_reviewed_mailbox_switch_before_dispatch_refuses_save_send_undo_and_later() {
    let (fx, account) = jmap_account();
    let mut storage = fx.storage.clone();
    let before = storage.account(account).unwrap().unwrap();
    let mut reviewed = draft(account);
    reviewed.expected_sender = Some(before.address.to_string());
    reviewed.expected_mailbox = Some(before.mailbox_fingerprint());
    let mut target = jmap_settings();
    if let ServerSettings::Jmap(jmap) = &mut target {
        jmap.account_id = Some("shared-finance".into());
    }
    // The engine already sees the new account details, while the client
    // still has the old snapshot, including exactly the same From address.
    storage
        .set_account_settings(account, &target)
        .unwrap()
        .unwrap();
    let engine = Engine::new(fx.services(), manual_sync(50));
    for command in [
        Command::SaveDraft {
            draft: reviewed.clone(),
            replaces: None,
        },
        Command::SendMessage {
            draft: reviewed.clone(),
            replaces: None,
        },
        Command::SendWithUndo {
            draft: reviewed.clone(),
            replaces: None,
            seconds: 15,
        },
        Command::SendLater {
            draft: reviewed.clone(),
            replaces: None,
            at: fx.clock.now() + 90,
            server_hold: false,
        },
    ] {
        let err = engine.execute(command).unwrap_err();
        assert!(matches!(err, Error::OutgoingServerChanged), "{err}");
        assert!(storage.outbox(Some(account)).unwrap().is_empty());
    }
    // The same draft is accepted once its actual destination is reviewed.
    reviewed.expected_mailbox = Some(
        storage
            .account(account)
            .unwrap()
            .unwrap()
            .mailbox_fingerprint(),
    );
    engine
        .execute(Command::SendWithUndo {
            draft: reviewed,
            replaces: None,
            seconds: 30,
        })
        .unwrap();
    assert_eq!(storage.outbox(Some(account)).unwrap().len(), 1);
}

/// One round of the outbox against the scripted store.
fn drain_jmap(fixture: &Fixture, account: AccountId, script: &Script) {
    let mut services = fixture.services();
    services.jmap = Box::new(script.clone());
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
}

/// The submission of the message [`queued_send`] queues as number 1.
fn submission(result: Result<(), RemoteError>) -> Action {
    Action::Submit {
        raw: b"Message-ID: <m1@example.com>\r\nSubject: m1\r\n\r\nbody".to_vec(),
        envelope: Envelope::new("ada@example.com", vec!["bob@example.org".into()]),
        sent_folder: Some("sent-id".to_owned()),
        result,
    }
}

#[test]
fn a_store_that_limits_the_rate_gets_the_message_again_once_the_wait_is_over() {
    use std::time::Duration;
    for (kind, retry_after, waits, told) in [
        (RemoteErrorKind::RateLimited, Some(7), 8, false),
        (RemoteErrorKind::Paced, Some(7), 8, false),
        // Too long to keep quiet about, or of unknown length.
        (RemoteErrorKind::RateLimited, Some(300), 301, true),
        (RemoteErrorKind::RateLimited, None, 61, true),
    ] {
        let (fixture, account) = jmap_account();
        let mut storage = fixture.storage.clone();
        let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
        let mut limited = RemoteError::new(kind, "slow down");
        if let Some(seconds) = retry_after {
            limited = limited.with_retry_after(Duration::from_secs(seconds));
        }
        let script = Script::new([submission(Err(limited)), submission(Ok(()))]);
        let now = fixture.clock.now();

        drain_jmap(&fixture, account, &script);

        let entry = storage.outbox_entry(id).unwrap().unwrap();
        assert_eq!(
            entry.phase,
            OutboxPhase::LocalHold {
                until: now + waits,
                limited: 1,
            }
        );
        match &entry.item.state {
            OutboxState::Queued => assert!(!told, "{kind:?} {retry_after:?}"),
            OutboxState::Failed(failure) => {
                assert!(told, "{kind:?} {retry_after:?}");
                assert_eq!(failure.kind, FailureKind::RateLimited);
            }
            state @ (OutboxState::Working | OutboxState::Returned) => {
                panic!("unexpected state: {state:?}")
            }
        }

        fixture.clock.set(now + waits - 1);
        drain_jmap(&fixture, account, &script);
        assert!(storage.outbox_entry(id).unwrap().is_some());

        fixture.clock.set(now + waits);
        drain_jmap(&fixture, account, &script);
        assert!(storage.outbox_entry(id).unwrap().is_none());
        script.assert_done();
    }
}

#[test]
fn a_store_that_goes_on_limiting_the_rate_is_asked_less_and_less_and_the_person_is_told() {
    let (fixture, account) = jmap_account();
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
    // The count so far, what the server asks for, the wait, and whether the
    // person sees why the message is still here.
    for (before, asked, waits, told) in [
        (0, 2, 3, false),
        (1, 2, 3, false),
        (2, 2, 61, true),
        (3, 2, 121, true),
        // The server may ask for more.
        (4, 500, 501, true),
        (40, 2, 3601, true),
    ] {
        let now = fixture.clock.now();
        if before == 40 {
            let long = OutboxPhase::LocalHold {
                until: now,
                limited: before,
            };
            storage.set_outbox_progress(id, None, Some(&long)).unwrap();
        }
        let limited = RemoteError::new(RemoteErrorKind::RateLimited, "slow down")
            .with_retry_after(std::time::Duration::from_secs(asked));
        let script = Script::new([submission(Err(limited))]);

        drain_jmap(&fixture, account, &script);

        script.assert_done();
        let entry = storage.outbox_entry(id).unwrap().unwrap();
        assert_eq!(
            entry.phase,
            OutboxPhase::LocalHold {
                until: now + waits,
                limited: before + 1,
            }
        );
        let shown = matches!(&entry.item.state,
            OutboxState::Failed(failure) if failure.kind == FailureKind::RateLimited);
        assert_eq!(shown, told, "after {before}: {:?}", entry.item.state);
        fixture.clock.set(now + waits);
    }

    let script = Script::new([submission(Ok(()))]);
    drain_jmap(&fixture, account, &script);
    assert!(storage.outbox_entry(id).unwrap().is_none());
    script.assert_done();
}

#[test]
fn a_hold_stored_before_rate_limits_were_counted_is_still_read() {
    let held: OutboxPhase = serde_json::from_str(r#"{"local_hold":{"until":7}}"#).unwrap();
    assert_eq!(
        held,
        OutboxPhase::LocalHold {
            until: 7,
            limited: 0
        }
    );
}

#[test]
fn a_store_that_refuses_a_message_leaves_it_safe_to_send_again() {
    use RemoteErrorKind::{Denied, InvalidInput, OverQuota, Protocol, Rejected, Unsupported};
    for kind in [
        Denied,
        InvalidInput,
        OverQuota,
        Protocol,
        Rejected,
        Unsupported,
    ] {
        let (fixture, account) = jmap_account();
        let mut storage = fixture.storage.clone();
        let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
        let script = Script::new([submission(Err(RemoteError::new(kind, "refused")))]);

        drain_jmap(&fixture, account, &script);

        let entry = storage.outbox_entry(id).unwrap().unwrap();
        assert_eq!(entry.phase, OutboxPhase::Ready, "{kind:?}");
        let OutboxState::Failed(failure) = entry.item.state else {
            panic!("{kind:?}: {:?}", entry.item.state);
        };
        assert!(
            !failure.message.contains("duplicate"),
            "{kind:?}: {}",
            failure.message
        );
        // The person decides what happens to a refused message.
        drain_jmap(&fixture, account, &script);
        script.assert_done();
    }
}

#[test]
fn a_store_that_took_nothing_yet_gets_the_message_once_a_wait_is_over() {
    let (fixture, account) = jmap_account();
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
    let script = Script::new([
        submission(Err(RemoteError::new(RemoteErrorKind::Deferred, "not sent"))),
        submission(Ok(())),
    ]);
    let now = fixture.clock.now();

    drain_jmap(&fixture, account, &script);
    let entry = storage.outbox_entry(id).unwrap().unwrap();
    assert_eq!(
        entry.phase,
        OutboxPhase::LocalHold {
            until: now + 61,
            limited: 1
        }
    );
    drain_jmap(&fixture, account, &script);
    assert!(storage.outbox_entry(id).unwrap().is_some());
    fixture.clock.set(now + 61);
    drain_jmap(&fixture, account, &script);

    assert!(storage.outbox_entry(id).unwrap().is_none());
    script.assert_done();
}

#[test]
fn a_message_the_server_puts_off_waits_longer_each_time_but_a_retry_sends_it_at_once() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(100);
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .extend([RemoteErrorKind::Deferred, RemoteErrorKind::Deferred]);
    let attempts = || smtp.0.lock().unwrap().sends.len();
    let phase = |id| fixture.storage.outbox_entry(id).unwrap().unwrap().phase;
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unavailable);
    assert_eq!(
        phase(id),
        OutboxPhase::LocalHold {
            until: 161,
            limited: 1
        }
    );
    fixture.clock.set(160);
    sync(&engine, &events, account);
    assert_eq!(attempts(), 1);

    fixture.clock.set(161);
    sync(&engine, &events, account);
    assert_eq!(attempts(), 2);
    assert_eq!(
        phase(id),
        OutboxPhase::LocalHold {
            until: 161 + 121,
            limited: 2
        }
    );

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(attempts(), 3);
}

#[test]
fn a_message_waits_for_the_queued_move_of_the_draft_it_replaces_and_holds_up_no_other() {
    let (fixture, account) = jmap_account();
    let mut storage = fixture.storage.clone();
    let folder = |role: MailboxRole| {
        let folders = fixture.storage.mailboxes(Some(account)).unwrap();
        let found = folders.iter().find(|stored| stored.mailbox.role == role);
        found.unwrap().mailbox.id
    };
    let replaced = storage
        .insert_messages(
            folder(MailboxRole::Drafts),
            vec![crate::NewMessage {
                remote_id: Some("d1".into()),
                ..crate::NewMessage::default()
            }],
        )
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    let location = storage.message_location(replaced).unwrap().unwrap();
    let moved = crate::ops::Op::Move {
        items: vec![crate::ops::Origin::of(replaced, &location)],
        to: folder(MailboxRole::Sent),
        add_keywords: Vec::new(),
        remove_keywords: Vec::new(),
        can_cancel: false,
        quiet: false,
    };
    storage
        .enqueue_op(
            account,
            crate::OpKind::Move,
            serde_json::to_vec(&moved).unwrap(),
            0,
        )
        .unwrap();
    let waiting = storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(2),
            account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: b"Message-ID: <m2@example.com>\r\nSubject: m2\r\n\r\nbody".to_vec(),
            envelope: Envelope::new("ada@example.com", vec!["bob@example.org".into()]),
            subject: "m2".into(),
            to: Vec::new(),
            replaces: Some(replaced),
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            schedule: None,
        })
        .unwrap()
        .item
        .id;
    let free = queued_send(&mut storage, account, 1, &["bob@example.org"]);
    let script = Script::new([submission(Ok(()))]);
    let mut services = fixture.services();
    services.jmap = Box::new(script.clone());
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };

    let drained = super::drain_ahead(&ctx, || true).unwrap();

    assert!(drained.held_back);
    let entry = storage.outbox_entry(waiting).unwrap().unwrap();
    assert_eq!(entry.phase, OutboxPhase::Ready);
    assert_eq!(entry.item.state, OutboxState::Queued);
    assert!(storage.outbox_entry(free).unwrap().is_none());
    script.assert_done();
}

#[test]
fn a_store_whose_answer_was_lost_never_gets_the_message_again_by_itself() {
    let (fixture, account) = jmap_account();
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
    let script = Script::new([submission(Err(RemoteError::new(
        RemoteErrorKind::Unreachable,
        "lost",
    )))]);

    drain_jmap(&fixture, account, &script);
    drain_jmap(&fixture, account, &script);

    let entry = storage.outbox_entry(id).unwrap().unwrap();
    assert_eq!(entry.phase, OutboxPhase::Submitting);
    assert!(matches!(
        entry.item.state,
        OutboxState::Failed(failure) if failure.kind == FailureKind::Unconfirmed
    ));
    script.assert_done();
}

#[test]
fn a_draft_the_store_limits_the_rate_of_is_saved_once_the_wait_is_over() {
    let (fixture, account) = jmap_account();
    let mut storage = fixture.storage.clone();
    let raw = b"Message-ID: <d1@example.com>\r\nSubject: d1\r\n\r\nbody".to_vec();
    let id = storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(1),
            account,
            kind: OutboxKind::SaveDraft,
            phase: OutboxPhase::Ready,
            raw: raw.clone(),
            envelope: Envelope::new("ada@example.com", Vec::new()),
            subject: "d1".into(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            schedule: None,
        })
        .unwrap()
        .item
        .id;
    let script = Script::new([
        Action::AppendFailure(
            RemoteError::new(RemoteErrorKind::RateLimited, "slow down")
                .with_retry_after(std::time::Duration::from_secs(7)),
        ),
        Action::Append {
            folder: "drafts-id",
            raw,
            flags: fluxmail_proto::MessageFlags {
                seen: true,
                draft: true,
                ..Default::default()
            },
            received: None,
            id: "saved",
        },
    ]);

    drain_jmap(&fixture, account, &script);
    assert!(storage.outbox_entry(id).unwrap().is_some());
    fixture.clock.set(fixture.clock.now() + 8);
    drain_jmap(&fixture, account, &script);

    assert!(storage.outbox_entry(id).unwrap().is_none());
    script.assert_done();
}

#[test]
fn gmail_draft_is_cached_under_its_message_id_with_blind_recipients() {
    let fixture = Fixture::new();
    let account = fixture.account("ada@gmail.com").id;
    fixture
        .secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    let mut storage = fixture.storage.clone();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        )
        .unwrap();
    let drafts = storage
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "DRAFT".into(),
                path: vec!["Drafts".into()],
                role: MailboxRole::Drafts,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap();
    let raw =
        b"Message-ID: <draft@example.com>\r\nSubject: Draft\r\nBcc: blind@example.org\r\n\r\nBody";
    storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(42),
            account,
            kind: OutboxKind::SaveDraft,
            raw: raw.to_vec(),
            envelope: Envelope::new("ada@gmail.com", vec!["blind@example.org".into()]),
            subject: "Draft".into(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            phase: crate::OutboxPhase::Ready,
            schedule: None,
        })
        .unwrap();
    let flags = fluxmail_proto::MessageFlags {
        seen: true,
        draft: true,
        ..Default::default()
    };
    let script = Script::new([
        Action::Connect {
            username: "ada@gmail.com",
            bearer: "access",
        },
        Action::Append {
            folder: "DRAFT",
            raw: raw.to_vec(),
            flags,
            received: None,
            id: "draft-message",
        },
    ]);
    let mut services = fixture.services();
    services.gmail = Box::new(script.clone());
    services.authorizer = Box::new(NativeGrant(OAuthProvider::Google, TokenPurpose::Mail));
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
    assert!(storage.outbox(Some(account)).unwrap().is_empty());
    let saved = storage
        .refs_by_remote(drafts.mailbox.id, &["draft-message".into()])
        .unwrap();
    let saved = saved.first().unwrap();
    assert_eq!(saved.flags, flags);
    let cached = storage.message_body(saved.id).unwrap().unwrap();
    assert_eq!(
        parse::body(saved.id, &cached).bcc,
        [person(None, "blind@example.org")]
    );
    script.assert_done();
}

fn replacing_store_draft(native: bool) {
    let fixture = Fixture::new();
    let account = fixture.account("ada@gmail.com").id;
    fixture
        .secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    let mut storage = fixture.storage.clone();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        )
        .unwrap();
    let drafts = storage
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "DRAFT".into(),
                path: vec!["Drafts".into()],
                role: MailboxRole::Drafts,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap();
    let flags = fluxmail_proto::MessageFlags {
        seen: true,
        draft: true,
        ..Default::default()
    };
    let old = storage
        .insert_messages(
            drafts.mailbox.id,
            vec![crate::NewMessage {
                remote_id: Some("old-draft".into()),
                flags,
                ..Default::default()
            }],
        )
        .unwrap()
        .added[0]
        .id;
    let raw = b"Message-ID: <new@example.com>\r\nSubject: Draft\r\n\r\nBody";
    storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(43),
            account,
            kind: OutboxKind::SaveDraft,
            raw: raw.to_vec(),
            envelope: Envelope::new("ada@gmail.com", vec![]),
            subject: "Draft".into(),
            to: vec![],
            replaces: Some(old),
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            phase: crate::OutboxPhase::Ready,
            schedule: None,
        })
        .unwrap();
    let script = Script::new([
        Action::Connect {
            username: "ada@gmail.com",
            bearer: "access",
        },
        if native {
            Action::AppendReplacing {
                old: "old-draft",
                new: "new-draft",
            }
        } else {
            Action::Append {
                folder: "DRAFT",
                raw: raw.to_vec(),
                flags,
                received: None,
                id: "new-draft",
            }
        },
    ]);
    let mut services = fixture.services();
    services.gmail = Box::new(script.clone());
    services.authorizer = Box::new(NativeGrant(OAuthProvider::Google, TokenPurpose::Mail));
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
    script.assert_done();
    assert!(storage.outbox(Some(account)).unwrap().is_empty());
    assert!(storage.message_location(old).unwrap().is_none());
    assert_eq!(
        storage
            .refs_by_remote(drafts.mailbox.id, &["new-draft".into()])
            .unwrap()
            .len(),
        1
    );
    let ops = storage.queued_ops(account).unwrap();
    if native {
        assert!(ops.is_empty());
    } else {
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, crate::OpKind::Delete);
    }
}

#[test]
fn native_draft_replacement_removes_the_local_draft_without_queuing_delete() {
    replacing_store_draft(true);
}

#[test]
fn default_draft_replacement_removes_the_local_draft_and_queues_delete() {
    replacing_store_draft(false);
}

#[test]
fn pop_saves_drafts_and_sent_messages_without_an_incoming_session() {
    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    let mut storage = fixture.storage.clone();
    let imap = crate::testing::imap_settings();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Pop3(fluxmail_proto::Pop3Settings {
                incoming: imap.incoming,
                outgoing: imap.outgoing,
                username: imap.username,
                auth: imap.auth,
                retention: fluxmail_proto::Pop3Retention::Keep,
                sieve: None,
            }),
        )
        .unwrap();
    let smtp = Smtp::default();
    for (kind, subject) in [(OutboxKind::Send, "sent"), (OutboxKind::SaveDraft, "draft")] {
        storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(42),
                account,
                kind,
                raw: format!(
                    "Message-ID: <{subject}@example.com>\r\nSubject: {subject}\r\n\r\nbody"
                )
                .into_bytes(),
                envelope: Envelope::new("ada@example.com", vec!["recipient@example.org".into()]),
                subject: subject.into(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                phase: crate::OutboxPhase::Ready,
                schedule: None,
            })
            .unwrap();
    }
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
    assert!(storage.outbox(Some(account)).unwrap().is_empty());
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    for (role, subject) in [(MailboxRole::Sent, "sent"), (MailboxRole::Drafts, "draft")] {
        let messages = storage
            .messages(MessageScope::Role(role), None, 10)
            .unwrap();
        let message = messages.first().unwrap();
        assert_eq!(message.subject, subject);
        assert!(storage.message_location(message.id).unwrap().unwrap().local);
    }
}

#[test]
fn cancel_removes_a_queued_item_before_any_submission() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    // The worker is stuck in a listing, so the message stays queued.
    let release = fixture.server.hold_next_list();
    fixture.server.clear_calls();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    fixture
        .server
        .wait_for_calls("the listing", |calls| calls.contains(&Call::List));
    queue(&engine, draft(account));
    let id = outbox(&engine).first().unwrap().id;
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    release.send(()).unwrap();
    sync(&engine, &events, account);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(fixture.server.uids_of("Sent").is_empty());
}

#[test]
fn a_message_over_the_smtp_size_limit_fails_for_good_without_being_sent() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().max_size = Some(50);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::InvalidInput);

    let failure = failure_of(&engine, id);
    assert!(failure.message.contains("50 bytes"), "{}", failure.message);
    sync(&engine, &events, account);
    assert_eq!(failure_of(&engine, id), failure, "no automatic retry");
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(fixture.server.uids_of("Sent").is_empty());
}

#[test]
fn a_message_over_the_upload_limit_is_refused_before_a_store_submission_or_append() {
    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    let mut storage = fixture.storage.clone();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.com/jmap".into(),
                username: "ada@example.com".into(),
                auth: fluxmail_proto::Auth::Password,
                account_id: None,
            }),
        )
        .unwrap();
    for (remote, name, role) in [
        ("sent-id", "Sent", MailboxRole::Sent),
        ("drafts-id", "Drafts", MailboxRole::Drafts),
    ] {
        storage
            .insert_mailbox(
                account,
                &MailboxRecord {
                    remote: remote.into(),
                    path: vec![name.into()],
                    role,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
    }
    for kind in [OutboxKind::Send, OutboxKind::SaveDraft] {
        storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(42),
                account,
                kind,
                phase: OutboxPhase::Ready,
                raw: b"Message-ID: <big@example.com>\r\nSubject: big\r\n\r\nBody".to_vec(),
                envelope: Envelope::new("ada@example.com", vec!["blind@example.org".into()]),
                subject: "big".into(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                schedule: None,
            })
            .unwrap();
    }
    // The script has no action to answer a submission or an append: the
    // refusal has to come before either call.
    let script = Script::new([]).with_features(StoreFeatures {
        max_upload: Some(10),
        ..StoreFeatures::default()
    });
    let mut services = fixture.services();
    services.jmap = Box::new(script.clone());
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
    super::drain(&ctx, || true).unwrap();

    let items = storage.outbox(Some(account)).unwrap();
    assert_eq!(items.len(), 2);
    for entry in items {
        let item = entry.item;
        let OutboxState::Failed(failure) = item.state else {
            panic!("{:?} was not refused: {:?}", item.kind, item.state);
        };
        assert_eq!(failure.kind, FailureKind::InvalidInput, "{:?}", item.kind);
        assert!(failure.message.contains("10 bytes"), "{}", failure.message);
    }
    script.assert_done();
}

fn identity_of(engine: &Engine, address: &str) -> fluxmail_proto::IdentityId {
    match engine.query(Query::Identities).unwrap() {
        Response::Identities(items) => {
            items
                .into_iter()
                .find(|identity| identity.address.as_str() == address)
                .unwrap()
                .id
        }
        response => panic!("unexpected response: {response:?}"),
    }
}

fn sign_as(engine: &Engine, identity: fluxmail_proto::IdentityId, selector: &str) {
    engine
        .execute(Command::SetDkimKey {
            identity,
            domain: "example.com".to_owned(),
            selector: selector.to_owned(),
            source: fluxmail_proto::DkimKeySource::Generate(fluxmail_proto::DkimAlgorithm::Ed25519),
        })
        .unwrap();
}

#[test]
fn a_signing_identity_sends_and_keeps_the_signed_message() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    sign_as(&engine, identity_of(&engine, "ada@example.com"), "mail");
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let sent = latest(&engine, MailboxRole::Sent);
    let stored = fixture.storage.message_body(sent).unwrap().unwrap();
    let state = smtp.0.lock().unwrap();
    let (envelope, wire) = state.sends.first().unwrap();
    let text = String::from_utf8_lossy(wire);
    assert!(
        text.starts_with("DKIM-Signature: d=example.com; s=mail; a=Ed25519; k=private-1\r\n"),
        "{text}"
    );
    // The signature is the last thing applied: the Sent copy is what went on
    // the wire, and what was signed had no signature yet and no Bcc.
    assert_eq!(stored, *wire);
    let signed = fixture.mail_auth.signed();
    assert_eq!(signed.len(), 1);
    let before = String::from_utf8_lossy(signed.first().unwrap());
    assert!(!before.contains("DKIM-Signature"));
    assert!(!before.contains("blind@example.org"));
    assert_eq!(envelope.from, "ada@example.com");
}

#[test]
fn an_identity_without_a_key_sends_unsigned() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.first().unwrap();
    assert!(!String::from_utf8_lossy(wire).contains("DKIM-Signature"));
    assert!(fixture.mail_auth.signed().is_empty());
}

#[test]
fn an_alias_signs_with_its_own_key_and_other_senders_are_left_alone() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::AddIdentity {
            account,
            fields: IdentityFields {
                name: "Alias".into(),
                address: EmailAddress::parse("alias@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
        .unwrap();
    let alias = identity_of(&engine, "alias@example.com");
    sign_as(&engine, alias, "alias");
    // The default identity has no key: unsigned.
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let mut from_alias = draft(account);
    from_alias.compose = ComposeId(43);
    from_alias.identity = Some(alias);
    queue(&engine, from_alias);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let texts: Vec<String> = state
        .sends
        .iter()
        .map(|(_, wire)| String::from_utf8_lossy(wire).into_owned())
        .collect();
    assert!(!texts.first().unwrap().contains("DKIM-Signature"));
    assert!(texts[1].starts_with("DKIM-Signature: d=example.com; s=alias;"));
}

#[test]
fn a_key_missing_from_the_secret_store_refuses_the_send_instead_of_sending_unsigned() {
    let (fixture, account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let identity = identity_of(&engine, "ada@example.com");
    sign_as(&engine, identity, "mail");
    fixture
        .secrets
        .delete(SecretSlot::DkimKey(identity))
        .unwrap();
    let error = engine
        .execute(Command::SendMessage {
            draft: draft(account),
            replaces: None,
        })
        .unwrap_err();
    assert!(matches!(error, crate::Error::DkimKeyMissing(_)), "{error}");
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_saved_draft_is_not_signed() {
    let (fixture, account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    sign_as(&engine, identity_of(&engine, "ada@example.com"), "mail");
    engine
        .execute(Command::SaveDraft {
            draft: draft(account),
            replaces: None,
        })
        .unwrap();
    assert!(fixture.mail_auth.signed().is_empty());
}

const HTML_SIGNATURE: &str = "Ada <b>Lovelace</b><br>Analytical Engines Ltd.";
const TEXT_SIGNATURE: &str = "Ada Lovelace\nAnalytical Engines Ltd.";

/// Gives the account's default identity a signature; returns the identity
/// as the engine stored it.
fn sign_with(engine: &Engine, signature: &str, html: Option<&str>) -> fluxmail_proto::Identity {
    let id = identity_of(engine, "ada@example.com");
    engine
        .execute(Command::UpdateIdentity {
            id,
            fields: IdentityFields {
                name: "Ada".into(),
                address: EmailAddress::parse("ada@example.com").unwrap(),
                reply_to: None,
                signature: signature.into(),
                signature_html: html.map(str::to_owned),
                is_default: true,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
        .unwrap();
    engine
        .identities()
        .unwrap()
        .into_iter()
        .find(|identity| identity.id == id)
        .unwrap()
}

/// The message the SMTP server received, read as a person sees it.
fn received(smtp: &Smtp) -> fluxmail_proto::MessageBody {
    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.first().unwrap();
    parse::body(MessageId::new(0), wire)
}

#[test]
fn an_html_signature_goes_below_html_bodies_and_its_text_below_text_bodies() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let identity = sign_with(&engine, "", Some(HTML_SIGNATURE));
    assert_eq!(identity.signature, TEXT_SIGNATURE);
    let mut message = draft(account);
    message.html = Some("<p>Hello</p>".into());
    queue(&engine, message);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let body = received(&smtp);
    assert_eq!(
        body.text.unwrap().replace("\r\n", "\n"),
        format!("Some body text\n\n-- \n{TEXT_SIGNATURE}")
    );
    assert_eq!(
        body.html.unwrap(),
        format!("<p>Hello</p><div>-- <br>{HTML_SIGNATURE}</div>")
    );
}

#[test]
fn a_text_only_message_gets_the_text_rendering_of_an_html_signature() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    sign_with(&engine, "", Some(HTML_SIGNATURE));
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let body = received(&smtp);
    assert_eq!(body.html, None);
    assert_eq!(
        body.text.unwrap().replace("\r\n", "\n"),
        format!("Some body text\n\n-- \n{TEXT_SIGNATURE}")
    );
}

#[test]
fn a_signed_message_with_only_html_keeps_its_words_in_the_plain_text() {
    for text in [None, Some(" \n".to_owned())] {
        let (fixture, account, smtp) = setup();
        let (engine, events) = start(&fixture, &smtp, Http::default());
        sign_with(&engine, "Ada Lovelace", None);
        let mut message = draft(account);
        message.text = text;
        message.html = Some("<p>Hello <b>Bob</b></p>".into());
        queue(&engine, message);
        until(&events, |event| matches!(event, Event::MessageSent { .. }));
        assert_eq!(
            received(&smtp).text.unwrap().replace("\r\n", "\n"),
            "Hello Bob\n\n-- \nAda Lovelace"
        );
    }
}

#[test]
fn the_plain_signature_follows_the_html_one_and_a_blank_html_signature_is_none() {
    let (fixture, _account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let both = sign_with(&engine, "stale words", Some("<p>Fresh <i>words</i></p>"));
    assert_eq!(
        both.signature_html.as_deref(),
        Some("<p>Fresh <i>words</i></p>")
    );
    assert_eq!(both.signature, "Fresh words");
    let blank = sign_with(&engine, "plain only", Some(" \n "));
    assert_eq!(blank.signature_html, None);
    assert_eq!(blank.signature, "plain only");
}

#[test]
fn a_saved_draft_carries_the_signature_and_sending_it_does_not_add_it_again() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    sign_with(&engine, "", Some(HTML_SIGNATURE));
    let mut message = draft(account);
    message.html = Some("<p>Hello</p>".into());
    engine
        .execute(Command::SaveDraft {
            draft: message,
            replaces: None,
        })
        .unwrap();
    let saved = match until(&events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved { message, .. } => message,
        event => panic!("unexpected event: {event:?}"),
    };
    let raw = fixture.storage.message_body(saved).unwrap().unwrap();
    let kept = parse::body(saved, &raw);
    let text = kept.text.unwrap().replace("\r\n", "\n");
    let html = kept.html.unwrap();
    assert_eq!(text, format!("Some body text\n\n-- \n{TEXT_SIGNATURE}"));
    assert_eq!(
        html,
        format!("<p>Hello</p><div>-- <br>{HTML_SIGNATURE}</div>")
    );

    // The compose window sends what it holds, signature included.
    let mut message = draft(account);
    message.text = Some(text.clone());
    message.html = Some(html.clone());
    queue(&engine, message);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let body = received(&smtp);
    assert_eq!(body.text.unwrap().replace("\r\n", "\n"), text);
    assert_eq!(body.html.unwrap(), html);
}

#[test]
fn a_signature_with_trailing_blanks_is_not_added_again_after_a_draft_round_trip() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    sign_with(&engine, "Ada  \nAnalytical Engines Ltd. ", None);
    engine
        .execute(Command::SaveDraft {
            draft: draft(account),
            replaces: None,
        })
        .unwrap();
    let saved = match until(&events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved { message, .. } => message,
        event => panic!("unexpected event: {event:?}"),
    };
    let raw = fixture.storage.message_body(saved).unwrap().unwrap();
    let text = parse::body(saved, &raw).text.unwrap().replace("\r\n", "\n");
    assert_eq!(text, "Some body text\n\n-- \nAda\nAnalytical Engines Ltd.");
    let mut message = draft(account);
    message.text = Some(text.clone());
    queue(&engine, message);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(received(&smtp).text.unwrap().replace("\r\n", "\n"), text);
}

mod copies;
mod editing;
mod identity;
mod sharing;
mod undo;

#[test]
fn delivery_options_travel_in_the_envelope_to_the_submission() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let dsn = DsnRequest {
        notify: DsnNotify::On {
            success: true,
            failure: true,
            delay: false,
        },
        ret: Some(DsnReturn::Headers),
        envelope_id: Some("job-7".to_owned()),
    };
    let mut asking = draft(account);
    asking.dsn = Some(dsn.clone());
    asking.require_tls = true;
    queue(&engine, asking);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (envelope, _) = state.sends.first().unwrap();
    assert_eq!(envelope.dsn, Some(dsn));
    assert!(envelope.require_tls);
}

#[test]
fn a_message_without_delivery_options_goes_with_none() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (envelope, _) = state.sends.first().unwrap();
    assert_eq!(envelope.dsn, None);
    assert!(!envelope.require_tls);
}

#[test]
fn a_refusal_by_the_server_is_told_from_a_lost_connection() {
    // A lost connection leaves it open whether the message arrived (a
    // conflict until the person decides); a server that said no, or asked
    // to try later, did not take the message.
    for (kind, expected) in [
        (RemoteErrorKind::Deferred, FailureKind::Unavailable),
        (RemoteErrorKind::InvalidInput, FailureKind::InvalidInput),
        (RemoteErrorKind::Unsupported, FailureKind::Unsupported),
    ] {
        let (fixture, account, smtp) = setup();
        smtp.0.lock().unwrap().send_errors.push_back(kind);
        let (engine, events) = start(&fixture, &smtp, Http::default());
        queue(&engine, draft(account));
        let id = failed(&events, expected);
        let failure = failure_of(&engine, id);
        assert!(
            !failure.message.contains("could not be confirmed"),
            "{kind:?}: {}",
            failure.message
        );
        // Sending it again is safe, and the server takes it this time.
        engine.execute(Command::RetryOutgoing { id }).unwrap();
        until(
            &events,
            |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
        );
        assert_eq!(smtp.0.lock().unwrap().sends.len(), 2, "{kind:?}");
    }
}

#[test]
fn a_draft_asking_for_what_its_way_of_sending_cannot_carry_is_refused_before_queueing() {
    let fixture = Fixture::new();
    let smtp_account = fixture.configured_account("ada@example.com");
    let jmap = ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.com/jmap".into(),
        username: "ada@example.com".into(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    });
    let asking = |dsn: bool, require_tls: bool| {
        let mut asking = draft(smtp_account.id);
        asking.dsn = dsn.then_some(DsnRequest {
            notify: DsnNotify::Never,
            ret: None,
            envelope_id: None,
        });
        asking.require_tls = require_tls;
        asking
    };
    let smtp_settings = smtp_account.settings.clone().unwrap();
    // (the account's settings, asks for DSN, asks for REQUIRETLS, refused)
    let cases = [
        (smtp_settings, true, true, false),
        (
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            true,
            false,
            true,
        ),
        (
            ServerSettings::Graph(GraphSettings::default()),
            true,
            false,
            true,
        ),
        (
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            false,
            true,
            true,
        ),
        (
            ServerSettings::Graph(GraphSettings::default()),
            false,
            true,
            true,
        ),
        (jmap.clone(), false, true, true),
        // A JMAP server may offer DSN: its submission says.
        (jmap, true, false, false),
        (
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            false,
            false,
            false,
        ),
    ];
    for (settings, dsn, require_tls, refused) in cases {
        let account = Account {
            settings: Some(settings.clone()),
            ..smtp_account.clone()
        };
        match super::check_delivery_options(&account, &asking(dsn, require_tls), None) {
            Ok(()) => assert!(!refused, "{settings:?} dsn={dsn} tls={require_tls}"),
            Err(Error::Remote(error)) => {
                assert!(refused, "{settings:?} dsn={dsn} tls={require_tls}");
                assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            }
            Err(error) => panic!("unexpected error: {error:?}"),
        }
    }
}

#[test]
fn a_delivery_deadline_is_checked_against_what_the_way_of_sending_offers() {
    use fluxmail_proto::{DeliverBy, DeliverByMode};
    let fixture = Fixture::new();
    let smtp_account = fixture.configured_account("ada@example.com");
    let asking = |seconds: u32, mode: DeliverByMode| {
        let mut asking = draft(smtp_account.id);
        asking.deliver_by = Some(DeliverBy {
            seconds,
            mode,
            trace: false,
        });
        asking
    };
    let check = |account: &Account, draft: &Draft, offer: Option<u32>| {
        let features = SubmissionFeatures {
            deliver_by: offer,
            ..SubmissionFeatures::default()
        };
        super::check_delivery_options(account, draft, Some(features))
    };
    let unsupported = |result: Result<(), Error>| match result {
        Err(Error::Remote(error)) => {
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            error.message
        }
        other => panic!("expected a refusal, found {other:?}"),
    };
    // A server without the extension refuses it.
    let message = unsupported(check(
        &smtp_account,
        &asking(600, DeliverByMode::Return),
        None,
    ));
    assert!(message.contains("DELIVERBY"), "{message}");
    // One that states a minimum refuses less only when the message is to be returned.
    check(
        &smtp_account,
        &asking(600, DeliverByMode::Return),
        Some(300),
    )
    .unwrap();
    check(&smtp_account, &asking(60, DeliverByMode::Notify), Some(300)).unwrap();
    let message = unsupported(check(
        &smtp_account,
        &asking(60, DeliverByMode::Return),
        Some(300),
    ));
    assert!(message.contains("300 seconds"), "{message}");
    // No time at all is no deadline.
    assert!(matches!(
        check(&smtp_account, &asking(0, DeliverByMode::Return), Some(0)),
        Err(Error::OutgoingInvalid(_))
    ));
    // Gmail, Microsoft Graph and JMAP have no way to carry it.
    for settings in [
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        ServerSettings::Graph(GraphSettings::default()),
        ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.com/jmap".into(),
            username: "ada@example.com".into(),
            auth: fluxmail_proto::Auth::Password,
            account_id: None,
        }),
    ] {
        let account = Account {
            settings: Some(settings),
            ..smtp_account.clone()
        };
        let message = unsupported(super::check_delivery_options(
            &account,
            &asking(600, DeliverByMode::Notify),
            None,
        ));
        assert!(message.contains("DELIVERBY"), "{message}");
    }
}

#[test]
fn a_delivery_deadline_travels_in_the_envelope_to_the_submission() {
    use fluxmail_proto::{DeliverBy, DeliverByMode};
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().deliver_by = Some(0);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let by = DeliverBy {
        seconds: 3600,
        mode: DeliverByMode::Return,
        trace: true,
    };
    let mut asking = draft(account);
    asking.deliver_by = Some(by);
    queue(&engine, asking);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (envelope, _) = state.sends.first().unwrap();
    assert_eq!(envelope.deliver_by, Some(by));
}

#[test]
fn the_enhanced_status_code_of_a_refusal_reaches_the_failed_entry() {
    for (kind, status, expected) in [
        (
            RemoteErrorKind::InvalidInput,
            "5.1.1",
            FailureKind::InvalidInput,
        ),
        (
            RemoteErrorKind::Denied,
            "5.7.1",
            FailureKind::PermissionDenied,
        ),
        (RemoteErrorKind::Deferred, "4.2.0", FailureKind::Unavailable),
    ] {
        let (fixture, account, smtp) = setup();
        {
            let mut state = smtp.0.lock().unwrap();
            state.send_errors.push_back(kind);
            state.send_status = Some(status);
        }
        let (engine, events) = start(&fixture, &smtp, Http::default());
        queue(&engine, draft(account));
        let id = failed(&events, expected);
        assert_eq!(failure_of(&engine, id).status.as_deref(), Some(status));
    }
}

mod invitation;
mod unsubscribe;

fn jmap_settings() -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.com/jmap".into(),
        username: "ada@example.com".into(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    })
}

const RECEIPT_RAW: &[u8] = b"Message-ID: <receipt@example.com>\r\n\
Subject: Read: Hello\r\n\
Content-Type: multipart/report; report-type=disposition-notification; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain\r\n\
\r\n\
The message was displayed.\r\n\
--b\r\n\
Content-Type: message/disposition-notification\r\n\
\r\n\
Final-Recipient: rfc822; ada@example.com\r\n\
Disposition: manual-action/MDN-sent-manually; displayed\r\n\
\r\n\
--b--\r\n";

/// A JMAP account holding the message "Hello" (known to the server as
/// `remote`, when it is) with the read receipt for it queued, delivered over
/// a session that follows `script`. What is left in the outbox.
fn deliver_receipt(script: &Script, remote: Option<&str>) -> usize {
    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    let mut storage = fixture.storage.clone();
    storage
        .set_account_settings(account, &jmap_settings())
        .unwrap();
    let record = |remote: &str, name: &str, role| MailboxRecord {
        remote: remote.into(),
        path: vec![name.into()],
        role,
        subscribed: true,
        selectable: true,
        parent_remote: None,
    };
    let inbox = storage
        .insert_mailbox(account, &record("inbox-id", "Inbox", MailboxRole::Inbox))
        .unwrap();
    storage
        .insert_mailbox(account, &record("sent-id", "Sent", MailboxRole::Sent))
        .unwrap();
    let message = storage
        .insert_messages(
            inbox.mailbox.id,
            vec![crate::NewMessage {
                remote_id: remote.map(str::to_owned),
                subject: "Hello".into(),
                ..crate::NewMessage::default()
            }],
        )
        .unwrap()
        .added
        .remove(0)
        .id;
    storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(0),
            account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: RECEIPT_RAW.to_vec(),
            envelope: Envelope::new("ada@example.com", vec!["bob@example.org".into()]),
            subject: "Read: Hello".into(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: Some(message),
            queued_at: 0,
            schedule: None,
        })
        .unwrap();
    let mut services = fixture.services();
    services.jmap = Box::new(script.clone());
    let shared = Shared::new(services, manual_sync(20));
    let signals = Signals::default();
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    super::drain(&ctx, || true).unwrap();
    storage.outbox(Some(account)).unwrap().len()
}

#[test]
fn a_server_that_sends_read_receipts_sends_this_one_and_nothing_else_goes_out() {
    let script = Script::new([Action::Receipt {
        message: "srv-1",
        from: "ada@example.com",
        subject: "Read: Hello",
        text: crate::compose::receipt_note(
            fluxmail_proto::ReceiptKind::Displayed,
            "Hello",
            "ada@example.com",
        ),
        result: Ok(()),
    }])
    .with_features(StoreFeatures {
        receipts: true,
        ..StoreFeatures::default()
    });
    // No submission is scripted: one would fail the test.
    assert_eq!(deliver_receipt(&script, Some("srv-1")), 0);
    script.assert_done();
}

#[test]
fn a_receipt_the_server_cannot_send_goes_out_as_an_ordinary_message() {
    let envelope = Envelope::new("ada@example.com", vec!["bob@example.org".into()]);
    let submit = || {
        Script::new([Action::Submit {
            raw: RECEIPT_RAW.to_vec(),
            envelope: envelope.clone(),
            sent_folder: Some("sent-id".to_owned()),
            result: Ok(()),
        }])
    };
    // The server does not send receipts.
    let plain = submit();
    assert_eq!(deliver_receipt(&plain, Some("srv-1")), 0);
    plain.assert_done();
    // The server does, but never held the message the receipt answers.
    let unknown = submit().with_features(StoreFeatures {
        receipts: true,
        ..StoreFeatures::default()
    });
    assert_eq!(deliver_receipt(&unknown, None), 0);
    unknown.assert_done();
}

/// Queues a message for `to` straight into the outbox, as a restart finds it.
fn queued_send(
    storage: &mut impl Storage,
    account: AccountId,
    compose: u64,
    to: &[&str],
) -> OutboxId {
    storage
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(compose),
            account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: format!("Message-ID: <m{compose}@example.com>\r\nSubject: m{compose}\r\n\r\nbody")
                .into_bytes(),
            envelope: Envelope::new(
                "ada@example.com",
                to.iter().map(|address| (*address).to_owned()).collect(),
            ),
            subject: format!("m{compose}"),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            schedule: None,
        })
        .unwrap()
        .item
        .id
}

#[test]
fn one_smtp_session_serves_every_entry_of_a_round_and_quits_once() {
    let (fixture, account, smtp) = setup();
    let mut storage = fixture.storage.clone();
    for compose in 1..=3 {
        queued_send(&mut storage, account, compose, &["bob@example.org"]);
    }
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 3);
    assert_eq!((state.connects, state.quits), (1, 1));
    drop(state);
    assert_eq!(fixture.server.uids_of("Sent"), [1, 2, 3]);
}

#[test]
fn a_send_failure_replaces_the_session_without_retrying_the_failed_message() {
    use RemoteErrorKind::{
        Deferred, Denied, InvalidInput, OverQuota, Protocol, Rejected, Unreachable, Unsupported,
    };
    for kind in [
        Protocol,
        Denied,
        OverQuota,
        InvalidInput,
        Unsupported,
        Deferred,
        Unreachable,
        Rejected,
    ] {
        let (fixture, account, smtp) = setup();
        smtp.0.lock().unwrap().send_errors.push_back(kind);
        let mut storage = fixture.storage.clone();
        let first = queued_send(&mut storage, account, 1, &["bob@example.org"]);
        queued_send(&mut storage, account, 2, &["bob@example.org"]);
        let (engine, _) = start(&fixture, &smtp, Http::default());
        let state = smtp.0.lock().unwrap();
        assert_eq!(state.sends.len(), 2, "{kind:?}");
        assert_eq!((state.connects, state.quits), (2, 2), "{kind:?}");
        drop(state);
        let left = outbox(&engine);
        assert_eq!(left.len(), 1, "{kind:?}");
        assert_eq!(left.first().unwrap().id, first, "{kind:?}");
        assert_eq!(fixture.server.uids_of("Sent"), [1], "{kind:?}");
    }
}

#[test]
fn a_session_with_no_transactions_left_is_replaced_by_a_new_one() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().max_transactions = Some(2);
    let mut storage = fixture.storage.clone();
    for compose in 1..=3 {
        queued_send(&mut storage, account, compose, &["bob@example.org"]);
    }
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 3);
    assert_eq!((state.connects, state.quits), (2, 2));
}

const FIVE: [&str; 5] = [
    "a@x.example",
    "b@x.example",
    "c@y.example",
    "d@y.example",
    "e@z.example",
];

fn recipients_of(smtp: &Smtp) -> Vec<Vec<String>> {
    let state = smtp.0.lock().unwrap();
    state
        .sends
        .iter()
        .map(|(envelope, _)| envelope.recipients.clone())
        .collect()
}

#[test]
fn more_recipients_than_a_transaction_takes_go_in_groups_of_one_session() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().max_recipients = Some(2);
    let mut storage = fixture.storage.clone();
    queued_send(&mut storage, account, 1, &FIVE);
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    assert_eq!(
        recipients_of(&smtp),
        [
            vec!["a@x.example", "b@x.example"],
            vec!["c@y.example", "d@y.example"],
            vec!["e@z.example"],
        ]
    );
    let state = smtp.0.lock().unwrap();
    // One message, one copy, one session.
    assert!(state.sends.iter().all(|(_, raw)| *raw == state.sends[0].1));
    assert_eq!((state.connects, state.quits), (1, 1));
    drop(state);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_server_that_turns_out_to_take_fewer_recipients_gets_smaller_groups() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().unstated_limit = Some(2);
    let mut storage = fixture.storage.clone();
    queued_send(&mut storage, account, 1, &FIVE);
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    // The refused transaction reached nobody, and nobody is reached twice.
    assert_eq!(
        recipients_of(&smtp),
        [
            vec!["a@x.example", "b@x.example"],
            vec!["c@y.example", "d@y.example"],
            vec!["e@z.example"],
        ]
    );
    assert_eq!(smtp.0.lock().unwrap().connects, 2);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn recipient_domains_are_counted_per_transaction() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().max_recipient_domains = Some(1);
    let mut storage = fixture.storage.clone();
    queued_send(&mut storage, account, 1, &FIVE);
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    assert_eq!(
        recipients_of(&smtp),
        [
            vec!["a@x.example", "b@x.example"],
            vec!["c@y.example", "d@y.example"],
            vec!["e@z.example"],
        ]
    );
}

#[test]
fn restart_recovers_attachment_use_between_smtp_narrow_and_history_write() {
    let (fixture, account, smtp) = setup();
    let mut storage = fixture.storage.clone();
    let id = queued_send(
        &mut storage,
        account,
        1,
        &["first@example.org", "later@example.org"],
    );
    storage
        .track_attachment_send(id, &[staged::source(&fixture)])
        .unwrap();
    storage
        .set_outbox_progress(
            id,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitting),
        )
        .unwrap();
    storage
        .set_outbox_recipients(id, &["later@example.org".into()])
        .unwrap();
    assert_eq!(staged::recent(&fixture), 0);

    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert_eq!(failure_of(&engine, id).kind, FailureKind::Unconfirmed);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert_eq!(staged::recent(&fixture), 1);
}

#[test]
fn a_retry_after_a_failed_group_sends_only_the_recipients_not_yet_reached() {
    let (fixture, account, smtp) = setup();
    {
        let mut state = smtp.0.lock().unwrap();
        state.max_recipients = Some(2);
        state.refuse_at = Some((1, RemoteErrorKind::InvalidInput));
    }
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &FIVE[..4]);
    storage
        .track_attachment_send(id, &[staged::source(&fixture)])
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    // The first group went through; the second was refused.
    assert_eq!(failure_of(&engine, id).kind, FailureKind::InvalidInput);
    assert_eq!(staged::recent(&fixture), 1);
    engine
        .execute(Command::ClearAttachmentHistory { account: None })
        .unwrap();
    assert_eq!(staged::recent(&fixture), 0);
    assert_eq!(
        storage
            .outbox_entry(id)
            .unwrap()
            .unwrap()
            .envelope
            .recipients,
        ["c@y.example", "d@y.example"]
    );
    assert!(fixture.server.uids_of("Sent").is_empty());

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(
        recipients_of(&smtp),
        [
            vec!["a@x.example", "b@x.example"],
            vec!["c@y.example", "d@y.example"],
            vec!["c@y.example", "d@y.example"],
        ]
    );
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(
        staged::recent(&fixture),
        0,
        "retry must not restore cleared use"
    );
}

#[test]
fn discarding_the_rest_of_a_split_send_keeps_the_first_groups_attachment_use() {
    let (fixture, account, smtp) = setup();
    {
        let mut state = smtp.0.lock().unwrap();
        state.max_recipients = Some(2);
        state.refuse_at = Some((1, RemoteErrorKind::InvalidInput));
    }
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &FIVE);
    storage
        .track_attachment_send(id, &[staged::source(&fixture)])
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    assert_eq!(failure_of(&engine, id).kind, FailureKind::InvalidInput);
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert!(outbox(&engine).is_empty());
    assert_eq!(staged::recent(&fixture), 1);
}

#[test]
fn canceling_after_a_group_went_through_keeps_the_message_as_sent() {
    let (fixture, account, smtp) = setup();
    {
        let mut state = smtp.0.lock().unwrap();
        state.max_recipients = Some(2);
        state.refuse_at = Some((1, RemoteErrorKind::InvalidInput));
    }
    let mut storage = fixture.storage.clone();
    let id = queued_send(&mut storage, account, 1, &FIVE[..4]);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    assert_eq!(failure_of(&engine, id).kind, FailureKind::InvalidInput);
    let items = outbox(&engine);
    let item = items.first().unwrap();
    assert!(item.accepted && item.partial, "{item:?}");

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    let end = until(&events, |event| {
        matches!(
            event,
            Event::MessageSent { .. } | Event::OutgoingCanceled { .. }
        )
    });
    assert!(
        matches!(end, Event::MessageSent { id: sent, .. } if sent == id),
        "{end:?}"
    );
    // The group that went through and the refused one: nothing after them.
    assert_eq!(
        recipients_of(&smtp),
        [
            vec!["a@x.example", "b@x.example"],
            vec!["c@y.example", "d@y.example"],
        ]
    );
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn an_international_domain_is_ascii_in_the_envelope_and_the_headers() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut abroad = draft(account);
    abroad.to = vec![person(None, "bob@b\u{fc}cher.example")];
    abroad.bcc = Vec::new();
    queue(&engine, abroad);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (envelope, wire) = state.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["bob@xn--bcher-kva.example"]);
    assert!(wire.is_ascii());
    assert!(String::from_utf8_lossy(wire).contains("<bob@xn--bcher-kva.example>"));
}

#[test]
fn forward_inspection_excludes_blind_recipients_without_changing_the_source() {
    let (fixture, _, smtp) = setup();
    let raw = b"From: bob@example.org\r\nBcc: hidden@example.org,\r\n secret@example.org\r\n\
Subject: Original\r\nResent-Bcc: later@example.org\r\n\r\nBcc: this line is text\r\n";
    fixture.server.deliver_raw("INBOX", raw, unseen());
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let id = latest(&engine, MailboxRole::Inbox);
    assert_eq!(
        engine.query(Query::ForwardedMessage { id }).unwrap(),
        Response::ForwardedMessage(fluxmail_proto::Bytes(
            b"From: bob@example.org\r\nSubject: Original\r\n\r\nBcc: this line is text\r\n"
                .to_vec()
        ))
    );
    assert_eq!(
        engine.query(Query::MessageSource { id }).unwrap(),
        Response::MessageSource(fluxmail_proto::MessageSource {
            id,
            raw: fluxmail_proto::Bytes(raw.to_vec()),
        })
    );
}

#[test]
fn a_message_forwarded_as_a_file_does_not_name_its_blind_recipients() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"From: bob@example.org\r\nBcc: hidden@example.org,\r\n secret@example.org\r\n\
Subject: Original\r\nResent-Bcc: later@example.org\r\n\r\nBcc: this line is text\r\n",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let Response::MessageSource(source) =
        engine.query(Query::MessageSource { id: original }).unwrap()
    else {
        panic!("missing source");
    };
    // The composer sends the copy it inspected.
    let mut copy = staged::file(&engine, &source.raw.0, None).content;
    if let fluxmail_proto::AttachmentContent::Staged { copied_from, .. } = &mut copy {
        *copied_from = Some((original, None));
    }
    for content in [fluxmail_proto::AttachmentContent::Message(original), copy] {
        let mut forward = draft(account);
        forward.attachments = vec![fluxmail_proto::NewAttachment {
            name: "Original.eml".to_owned(),
            mime_type: "message/rfc822".to_owned(),
            content_id: None,
            content,
        }];
        queue(&engine, forward);
        until(&events, |event| matches!(event, Event::MessageSent { .. }));
    }
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 2);
    for (_, raw) in &state.sends {
        let wire = String::from_utf8_lossy(raw);
        for hidden in [
            "hidden@example.org",
            "secret@example.org",
            "later@example.org",
        ] {
            assert!(!wire.contains(hidden), "{wire}");
        }
        assert!(
            wire.contains(
                "From: bob@example.org\r\nSubject: Original\r\n\r\nBcc: this line is text\r\n"
            ),
            "{wire}"
        );
    }
}

#[test]
fn a_drafts_priority_goes_to_the_submission_in_the_envelope() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut urgent = draft(account);
    urgent.priority = Some(fluxmail_proto::Priority::High);
    queue(&engine, urgent);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    assert_eq!(
        state.sends.first().unwrap().0.priority,
        Some(fluxmail_proto::Priority::High)
    );
}

#[test]
fn what_the_server_said_it_lacks_refuses_a_draft_before_it_is_queued() {
    let (fixture, account, smtp) = setup();
    {
        let mut state = smtp.0.lock().unwrap();
        state.max_size = Some(5_000);
        state.dsn = false;
        state.require_tls = false;
    }
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let ask = |engine: &Engine, draft: Draft| {
        engine
            .execute(Command::SendMessage {
                draft,
                replaces: None,
            })
            .unwrap_err()
    };
    let dsn = |mut draft: Draft| {
        draft.dsn = Some(DsnRequest {
            notify: DsnNotify::Never,
            ret: None,
            envelope_id: None,
        });
        draft
    };

    // Nobody has seen the server yet: the draft is queued, and the session
    // that sends it learns what the server offers.
    queue(&engine, dsn(draft(account)));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let mut big = draft(account);
    big.text = Some("x".repeat(10_000));
    let mut tls = draft(account);
    tls.require_tls = true;

    let error = ask(&engine, dsn(draft(account)));
    assert!(
        matches!(&error, Error::Remote(remote)
            if remote.kind == RemoteErrorKind::Unsupported && remote.message.contains("DSN")),
        "{error}"
    );
    let error = ask(&engine, tls);
    assert!(
        matches!(&error, Error::Remote(remote) if remote.message.contains("REQUIRETLS")),
        "{error}"
    );
    let error = ask(&engine, big);
    assert!(
        matches!(error, Error::TooLarge { limit: 5_000, .. }),
        "{error}"
    );
    assert!(outbox(&engine).is_empty());
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    // A server that offers them takes the drafts.
    {
        let mut state = smtp.0.lock().unwrap();
        state.dsn = true;
        state.require_tls = true;
    }
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    queue(&engine, dsn(draft(account)));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let mut tls = draft(account);
    tls.require_tls = true;
    queue(&engine, tls);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
}

#[test]
fn disabling_contact_history_excludes_successful_deliveries_including_bcc() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::SetRememberRecipients { enabled: false })
        .unwrap();
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let history = engine
        .query(Query::Contacts {
            search: String::new(),
            limit: 0,
        })
        .unwrap();
    assert!(matches!(history,Response::Contacts(rows) if rows.is_empty()));
}

fn collected_addresses(engine: &Engine) -> Vec<String> {
    let response = engine.query(Query::Contacts {
        search: String::new(),
        limit: 0,
    });
    let Ok(Response::Contacts(found)) = response else {
        panic!("not contacts");
    };
    let mut addresses: Vec<String> = found
        .into_iter()
        .flat_map(|contact| contact.fields.emails)
        .map(|email| email.address)
        .collect();
    addresses.sort_unstable();
    addresses
}

#[test]
fn leaving_a_list_by_mail_collects_nobody() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"From: News <news@example.org>\r\nList-Unsubscribe: <mailto:owner@example.org?subject=remove&cc=office@example.org>\r\nSubject: News\r\n\r\nBody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    engine.execute(Command::Unsubscribe { message }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(
        smtp.0.lock().unwrap().sends.first().unwrap().0.recipients,
        ["owner@example.org", "office@example.org"]
    );
    assert_eq!(collected_addresses(&engine), ["news@example.org"]);
}

#[test]
fn a_random_address_is_collected_only_when_the_person_named_it() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nMessage-ID: <original@example.org>\r\nSubject: Original\r\n\r\nbody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let send = |compose: u64, to: &str, reply_of: Option<MessageId>| {
        let mut message = draft(account);
        message.compose = ComposeId(compose);
        message.to = vec![person(None, to)];
        message.bcc.clear();
        message.reply_of = reply_of;
        queue(&engine, message);
        until(&events, |event| matches!(event, Event::MessageSent { .. }));
    };
    send(
        50,
        "reply+d41d8cd98f00b204e9800998ecf8427e@example.org",
        Some(original),
    );
    send(51, "unsubscribe@lists.example", None);
    assert_eq!(collected_addresses(&engine), ["bob@example.org"]);

    let board = "ada+550e8400-e29b-41d4-a716-446655440000@boards.example";
    send(52, board, None);
    assert_eq!(collected_addresses(&engine), [board, "bob@example.org"]);
}

#[test]
fn sending_collects_the_recipients_and_the_sender_answered_as_contacts() {
    let contacts = |engine: &Engine| match engine
        .query(Query::Contacts {
            search: String::new(),
            limit: 0,
        })
        .unwrap()
    {
        Response::Contacts(found) => found,
        response => panic!("unexpected response: {response:?}"),
    };
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nMessage-ID: <original@example.org>\r\nSubject: Original\r\n\r\nbody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let mut reply = draft(account);
    reply.to = vec![
        person(Some("Rec Ipient"), "recipient@example.com"),
        // The person's own address is not somebody to collect.
        person(None, "ada@example.com"),
    ];
    reply.reply_of = Some(original);
    queue(&engine, reply);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let found = contacts(&engine);
    let mut addresses: Vec<&str> = found
        .iter()
        .map(|contact| contact.fields.emails[0].address.as_str())
        .collect();
    addresses.sort_unstable();
    assert_eq!(
        addresses,
        [
            "blind@example.org",
            "bob@example.org",
            "recipient@example.com"
        ]
    );
    let uses: Vec<(&str, u32)> = found
        .iter()
        .map(|contact| (contact.fields.emails[0].address.as_str(), contact.uses))
        .collect();
    assert!(found.iter().all(|contact| contact.collected));
    assert!(uses.contains(&("recipient@example.com", 1)), "{uses:?}");
    assert!(uses.contains(&("blind@example.org", 1)), "{uses:?}");
    // The incoming original was already collected from mail history.
    assert!(uses.contains(&("bob@example.org", 2)), "{uses:?}");
    let recipient = found
        .iter()
        .find(|contact| contact.fields.emails[0].address == "recipient@example.com")
        .unwrap();
    assert_eq!(recipient.fields.name, "Rec Ipient");
    assert_eq!(recipient.last_used, Some(fixture.clock.now()));

    // The next message adds a use instead of a contact.
    let mut again = draft(account);
    again.compose = ComposeId(43);
    queue(&engine, again);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let found = contacts(&engine);
    assert_eq!(found.len(), 3);
    let uses: Vec<(&str, u32)> = found
        .iter()
        .map(|contact| (contact.fields.emails[0].address.as_str(), contact.uses))
        .collect();
    assert!(uses.contains(&("recipient@example.com", 2)), "{uses:?}");
    assert!(uses.contains(&("blind@example.org", 2)), "{uses:?}");
    assert!(uses.contains(&("bob@example.org", 2)), "{uses:?}");
    assert_eq!(found.len(), 3);

    // The person saving one of them keeps its uses.
    engine
        .execute(Command::AddContact {
            fields: fluxmail_proto::ContactFields {
                name: "Bob Smith".to_owned(),
                emails: vec![fluxmail_proto::ContactEmail {
                    address: "Bob@Example.org".to_owned(),
                    label: None,
                }],
                ..fluxmail_proto::ContactFields::default()
            },
            account: None,
            group: None,
        })
        .unwrap();
    let found = contacts(&engine);
    assert_eq!(found.len(), 3);
    let bob = found
        .iter()
        .find(|contact| contact.fields.name == "Bob Smith")
        .unwrap();
    assert!(!bob.collected);
    assert_eq!(bob.uses, 2);
}

// open() waits for one account. Waiting for the worker request queue to
// drain does not imply the other account has indexed its Sent folder.
fn await_both_inboxes(engine: &Engine, events: &Receiver<Event>, accounts: [AccountId; 2]) {
    for account in accounts {
        if !matches!(engine.query(Query::SyncStates).unwrap(), Response::SyncStates(states)
            if states.iter().any(|sync| sync.account == account && sync.state == SyncState::Idle))
        {
            until(events, |event| {
                matches!(
                    event,
                    Event::SyncStateChanged(AccountSync { account: who, state: SyncState::Idle, .. })
                        if *who == account
                )
            });
        }
    }
}

#[test]
fn review_probe_outbox_cross_account_reply() {
    let (fixture, account, smtp) = setup();
    let second = fixture.configured_account("other@example.org").id;
    fixture.server.deliver_raw("INBOX", b"From: Bob <bob@example.org>\r\nMessage-ID: <ticket@example.org>\r\nSubject: Help\r\n\r\nquestion", unseen());
    let (engine, events) = start(&fixture, &smtp, Http::default());
    // Both accounts see the same Message-ID on the scripted server.
    // Their local rows must not be confused, even with the same recipient.
    await_both_inboxes(&engine, &events, [account, second]);
    let original = latest(&engine, MailboxRole::Inbox);
    let read = || {
        engine
            .reply_activity(fluxmail_proto::ReplySource::Original(original))
            .unwrap()
    };
    let baseline = read();
    let owner = baseline.account;
    let alternate = if owner == account { second } else { account };
    assert_ne!(owner, alternate);
    assert!(baseline.comparable && baseline.queued.is_empty());
    let submit = |id, compose, reviewed| {
        engine.execute(Command::SendReviewedReply {
            draft: Draft {
                reply_of: Some(original),
                compose: ComposeId(compose),
                to: vec![person(None, "bob@example.org")],
                bcc: vec![],
                ..draft(id)
            },
            replaces: None,
            timing: fluxmail_proto::ReplyTiming::Later {
                at: 1_900_000_000,
                server_hold: false,
            },
            reviewed: Box::new(reviewed),
        })
    };
    submit(alternate, 100, baseline.clone()).unwrap();
    assert_eq!(outbox(&engine).len(), 1);
    let activity = read();
    let outcome = submit(owner, 101, baseline);
    assert!(
        matches!(outcome, Err(Error::ReplyActivityChanged)),
        "First direct reply has queued evidence {:?}; second submission {outcome:?}, pending messages {}",
        activity.queued,
        outbox(&engine).len()
    );
    assert_eq!(outbox(&engine).len(), 1);
    assert_eq!(activity.queued, [outbox(&engine).first().unwrap().id]);
    let unrelated = fixture
        .storage
        .messages(MessageScope::Role(MailboxRole::Inbox), None, 2)
        .unwrap()
        .into_iter()
        .find(|row| row.account == alternate)
        .unwrap();
    let other = engine
        .reply_activity(fluxmail_proto::ReplySource::Original(unrelated.id))
        .unwrap();
    assert_eq!(other.parent, activity.parent);
    assert!(other.queued.is_empty());
    // The user can still deliberately continue after seeing the new entry.
    submit(owner, 102, activity).unwrap();
    assert_eq!(read().queued.len(), 2);
    assert_eq!(outbox(&engine).len(), 2);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn review_probe_unloaded_sent_mail_evidence_is_incomplete() {
    use fluxmail_proto::ReplyHistoryGap;

    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw("INBOX", b"From: Bob <bob@example.org>\r\nMessage-ID: <old-ticket@example.org>\r\nDate: Sat, 7 Oct 2023 00:00:00 +0000\r\nSubject: Help\r\n\r\nquestion", unseen());
    fixture.server.deliver_raw("Sent", b"Message-ID: <later@example.org>\r\nDate: Tue, 7 Oct 2025 00:00:00 +0000\r\nSubject: different\r\n\r\nyes", seen());
    let (engine, _) = start(&fixture, &smtp, Http::default());
    let original = latest(&engine, MailboxRole::Inbox);
    let read = || {
        engine
            .reply_activity(fluxmail_proto::ReplySource::Original(original))
            .unwrap()
    };
    let sent = fixture
        .storage
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|f| f.mailbox.role == MailboxRole::Sent)
        .unwrap()
        .mailbox
        .id;
    assert!(read().comparable);
    let mut db = fixture.storage.clone();
    let inbox = db.message_location(original).unwrap().unwrap().mailbox;
    db.set_mailbox_has_older(inbox, true).unwrap();
    let reviewed = read();
    assert!(reviewed.comparable);
    assert_eq!(reviewed.history_gap, None);
    db.set_mailbox_has_older(sent, true).unwrap();
    assert!(
        fixture
            .storage
            .mailbox(sent)
            .unwrap()
            .unwrap()
            .mailbox
            .has_older
    );
    assert!(
        !read().comparable,
        "Sent is incomplete but treated as conclusive: {:?}",
        read()
    );
    assert_eq!(read().history_gap, Some(ReplyHistoryGap::OlderMessages));
    let submit = |activity| {
        engine.execute(Command::SendReviewedReply {
            draft: Draft {
                reply_of: Some(original),
                ..draft(account)
            },
            replaces: None,
            timing: fluxmail_proto::ReplyTiming::Later {
                at: 1_900_000_000,
                server_hold: false,
            },
            reviewed: Box::new(activity),
        })
    };
    assert!(matches!(submit(reviewed), Err(Error::ReplyActivityChanged)));
    assert!(outbox(&engine).is_empty());
    // An informed user may still continue from the full composer.
    submit(read()).unwrap();
    assert_eq!(outbox(&engine).len(), 1);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn sent_evidence_distinguishes_empty_local_and_synced_folders_from_unknown_history() {
    use fluxmail_proto::ReplyHistoryGap;
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw("INBOX", b"From: Bob <bob@example.org>\r\nMessage-ID: <ticket@example.org>\r\nSubject: Help\r\n\r\nquestion", unseen());
    let (engine, _) = start(&fixture, &smtp, Http::default());
    let source = fluxmail_proto::ReplySource::Original(latest(&engine, MailboxRole::Inbox));
    let read = || engine.reply_activity(source).unwrap();
    let mut db = fixture.storage.clone();
    assert!(read().comparable);
    db.create_local_mailbox(account, vec!["Local".into()], MailboxRole::Sent)
        .unwrap();
    assert!(read().comparable);

    let additional = |remote: &str, selectable| MailboxRecord {
        remote: remote.into(),
        path: vec![remote.into()],
        role: MailboxRole::Sent,
        subscribed: true,
        selectable,
        parent_remote: None,
    };
    let second = db
        .insert_mailbox(account, &additional("Second", true))
        .unwrap()
        .mailbox
        .id;
    assert!(!read().comparable);
    assert_eq!(read().history_gap, Some(ReplyHistoryGap::NotSynced));
    db.set_mailbox_sync_state(second, Some("empty-listing"))
        .unwrap();
    assert!(read().comparable);

    db.set_mailbox_access(
        account,
        &[crate::MailboxAccess {
            remote: "Sent".into(),
            shared: true,
            rights: Some(fluxmail_proto::MailboxRights::from_letters("l")),
        }],
    )
    .unwrap();
    assert!(!read().comparable);
    assert_eq!(read().history_gap, Some(ReplyHistoryGap::Unreadable));
    db.set_mailbox_access(account, &[]).unwrap();
    assert!(read().comparable);

    db.insert_mailbox(account, &additional("Container", false))
        .unwrap();
    assert!(!read().comparable);
    assert_eq!(read().history_gap, Some(ReplyHistoryGap::Unreadable));
}

#[test]
fn an_archive_while_the_sent_copy_is_in_flight_marks_the_surviving_original_answered() {
    let (fixture, owner, smtp) = setup();
    let sender = fixture.configured_account("other@example.org").id;
    fixture.server.offer(|features| features.objectid = true);
    fixture
        .server
        .add_mailbox("Archive", Some(MailboxRole::Archive));
    let raw = b"From: Bob <bob@example.org>\r\nMessage-ID: <issue@example.org>\r\nSubject: Help\r\n\r\nquestion";
    let inbox = fixture.server.deliver_raw("INBOX", raw, unseen());
    let archive = fixture.server.deliver_raw("Archive", raw, unseen());
    fixture.server.set_object_ids("INBOX", inbox, "E1", None);
    fixture
        .server
        .set_object_ids("Archive", archive, "E1", None);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    await_both_inboxes(&engine, &events, [owner, sender]);
    let at = |account, role, uid| {
        let mailbox = fixture
            .storage
            .mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .find(|folder| folder.mailbox.role == role)
            .unwrap()
            .mailbox;
        fixture
            .storage
            .refs_in(mailbox.id, uid..=uid)
            .unwrap()
            .first()
            .unwrap()
            .id
    };
    let original = at(owner, MailboxRole::Inbox, inbox);
    let held = at(owner, MailboxRole::Archive, archive);
    let foreign = at(sender, MailboxRole::Archive, archive);
    let (release, reached) = fixture.server.hold_next_append();
    queue(
        &engine,
        Draft {
            reply_of: Some(original),
            bcc: vec![],
            ..draft(sender)
        },
    );
    reached.recv().unwrap();
    // An independent client archives it while the second account is still
    // filing the sent copy and its worker holds the original queue snapshot.
    fixture.server.expunge("INBOX", inbox);
    engine
        .execute(Command::Sync {
            account: Some(owner),
        })
        .unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessagesRemoved { ids } if ids.contains(&original)),
    );
    let queued = fixture.storage.outbox(Some(sender)).unwrap();
    release.send(()).unwrap();
    assert_eq!(queued.first().unwrap().reply_of, Some(held));
    until(
        &events,
        |event| matches!(event, Event::MessageSent { account, .. } if *account == sender),
    );
    let answered = |id| {
        fixture
            .storage
            .message_location(id)
            .unwrap()
            .unwrap()
            .flags
            .answered
    };
    assert!(answered(held));
    assert!(!answered(foreign));
    assert_eq!(
        fixture.storage.sent_elsewhere(held).unwrap(),
        [queued.first().unwrap().item.id]
    );
    assert!(fixture.storage.sent_elsewhere(foreign).unwrap().is_empty());
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn prior_review_cannot_queue_a_duplicate_after_another_account_files_the_reply() {
    let (fixture, account, smtp) = setup();
    let second = fixture.configured_account("other@example.org").id;
    fixture.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nMessage-ID: <test-ticket@example.org>\r\nSubject: Help\r\n\r\nquestion",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    await_both_inboxes(&engine, &events, [account, second]);
    let original = latest(&engine, MailboxRole::Inbox);
    let read = || {
        engine
            .reply_activity(fluxmail_proto::ReplySource::Original(original))
            .unwrap()
    };
    let baseline = read();
    let owner = baseline.account;
    let alternate = if owner == account { second } else { account };
    assert!(baseline.comparable && !baseline.has_replies());
    let submit = |id, compose, reviewed, timing| {
        engine.execute(Command::SendReviewedReply {
            draft: Draft {
                reply_of: Some(original),
                compose: ComposeId(compose),
                to: vec![person(None, "bob@example.org")],
                bcc: vec![],
                ..draft(id)
            },
            replaces: None,
            timing,
            reviewed: Box::new(reviewed),
        })
    };
    submit(
        alternate,
        100,
        baseline.clone(),
        fluxmail_proto::ReplyTiming::Now,
    )
    .unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent {account,..} if *account==alternate),
    );
    settled(&engine, alternate);
    let copies = fixture
        .storage
        .direct_replies(alternate, "test-ticket@example.org")
        .unwrap();
    assert_eq!(copies.len(), 1);
    let latest_review = read();
    assert!(latest_review.queued.is_empty());
    assert_eq!(latest_review.sent_elsewhere.len(), 1);
    assert!(latest_review.has_replies());
    assert!(
        latest_review
            .sent
            .iter()
            .all(|sent| !copies.contains(&sent.id))
    );
    let later = fluxmail_proto::ReplyTiming::Later {
        at: 1_900_000_000,
        server_hold: false,
    };
    assert!(matches!(
        submit(owner, 101, baseline, later),
        Err(Error::ReplyActivityChanged)
    ));
    assert!(outbox(&engine).is_empty());
    submit(owner, 102, latest_review, later).unwrap();
    assert_eq!(outbox(&engine).len(), 1);
}
