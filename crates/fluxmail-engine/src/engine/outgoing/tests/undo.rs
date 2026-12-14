use std::sync::mpsc::{self, Receiver as GateReceiver, Sender};
use std::time::Duration;

use fluxmail_proto::{MessageFlags, Quota, Scheduled, SearchCriteria};

use super::*;
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, RemoteFolder, RemoteItem, StoreConnector,
    StoreFeatures, StoreSession, SubmissionStatus,
};

const SUBMISSION: &str = "submission-1";
const START: i64 = 100;
const WINDOW: u32 = 20;
const UNTIL: i64 = 120;
const AT: i64 = START + 3600;

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Capability,
    Delayed(u32),
    Immediate,
    /// Handed over to be held until a time (FUTURERELEASE), into the Sent
    /// folder.
    Held(i64),
    Status,
    Cancel,
}

struct Gate {
    entered: Sender<()>,
    release: GateReceiver<()>,
}

impl Gate {
    fn new() -> (Self, GateReceiver<()>, Sender<()>) {
        let (entered, wait) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        (Self { entered, release }, wait, resume)
    }

    fn wait(self) {
        self.entered.send(()).unwrap();
        self.release.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

struct State {
    max_delay: u32,
    max_upload: Option<u64>,
    /// How far ahead the server holds a message until a time, when it does.
    hold: Option<crate::FutureRelease>,
    status: SubmissionStatus,
    cancellation: CancelResult,
    calls: Vec<Call>,
    connect_gate: Option<Gate>,
    capability_gate: Option<Gate>,
    status_gate: Option<Gate>,
}

#[derive(Clone, Copy)]
enum CancelResult {
    Confirmed,
    LostReply,
    Refused,
}

#[derive(Clone)]
struct Jmap(Arc<Mutex<State>>);

impl Jmap {
    fn new(max_delay: u32) -> Self {
        Self(Arc::new(Mutex::new(State {
            max_delay,
            max_upload: None,
            hold: None,
            status: SubmissionStatus::Pending,
            cancellation: CancelResult::Confirmed,
            calls: Vec::new(),
            connect_gate: None,
            capability_gate: None,
            status_gate: None,
        })))
    }

    /// The server also holds messages until a time (FUTURERELEASE), up to
    /// `max_interval` seconds ahead.
    fn holding(self, max_interval: u32) -> Self {
        self.0.lock().unwrap().hold = Some(crate::FutureRelease {
            max_interval,
            max_until: i64::MAX,
        });
        self
    }

    fn assert_calls(&self, expected: &[Call]) {
        assert_eq!(self.0.lock().unwrap().calls, expected);
    }
}

impl StoreConnector for Jmap {
    fn connect(&self, _: &str, _: &Login<'_>) -> Result<Box<dyn StoreSession>, RemoteError> {
        let gate = self.0.lock().unwrap().connect_gate.take();
        if let Some(gate) = gate {
            gate.wait();
        }
        Ok(Box::new(self.clone()))
    }
}

impl StoreSession for Jmap {
    fn features(&self) -> StoreFeatures {
        let state = self.0.lock().unwrap();
        StoreFeatures {
            max_upload: state.max_upload,
            deferred_send: state.hold.is_some(),
            hold_limit: state.hold,
            ..StoreFeatures::default()
        }
    }

    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        Ok(vec![RemoteFolder {
            id: "sent".into(),
            parent: None,
            name: "Sent".into(),
            role: Some(MailboxRole::Sent),
            total: 0,
            unread: 0,
            subscribed: true,
            color: None,
            shared: false,
            rights: None,
        }])
    }

    fn changes(&mut self, _: &str, _: Option<&str>, _: u32) -> Result<Delta, RemoteError> {
        Ok(Delta {
            upserted: Vec::new(),
            removed: Vec::new(),
            state: "unchanged".into(),
            more: false,
            reset: false,
        })
    }

    fn max_delayed_send(&self) -> u32 {
        let (max, gate) = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(Call::Capability);
            (state.max_delay, state.capability_gate.take())
        };
        if let Some(gate) = gate {
            gate.wait();
        }
        max
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert delayed send filing destination"
    )]
    fn submit_delayed(
        &mut self,
        _: &[u8],
        _: &Envelope,
        sent: Option<&str>,
        seconds: u32,
    ) -> Result<(String, SubmissionStatus), RemoteError> {
        assert_eq!(sent, Some("sent"));
        self.0.lock().unwrap().calls.push(Call::Delayed(seconds));
        Ok((SUBMISSION.into(), SubmissionStatus::Pending))
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the sent copy of a held message is filed"
    )]
    fn submit(
        &mut self,
        _: &[u8],
        envelope: &Envelope,
        sent: Option<&str>,
    ) -> Result<(), RemoteError> {
        let call = match envelope.hold_until {
            Some(until) => {
                assert_eq!(sent, Some("sent"));
                Call::Held(until)
            }
            None => Call::Immediate,
        };
        self.0.lock().unwrap().calls.push(call);
        Ok(())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the original submission is polled"
    )]
    fn submission_status(&mut self, submission: &str) -> Result<SubmissionStatus, RemoteError> {
        assert_eq!(submission, SUBMISSION);
        let (status, gate) = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(Call::Status);
            (state.status, state.status_gate.take())
        };
        if let Some(gate) = gate {
            gate.wait();
        }
        Ok(status)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the original submission is canceled"
    )]
    fn cancel_submission(&mut self, submission: &str) -> Result<(), RemoteError> {
        assert_eq!(submission, SUBMISSION);
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call::Cancel);
        if matches!(state.cancellation, CancelResult::Refused) {
            return Err(RemoteError::new(RemoteErrorKind::Protocol, "cannotUnsend"));
        }
        state.status = SubmissionStatus::Canceled;
        match state.cancellation {
            CancelResult::LostReply => {
                Err(RemoteError::new(RemoteErrorKind::Unreachable, "lost reply"))
            }
            _ => Ok(()),
        }
    }

    fn older(&mut self, _: &str, _: &str, _: u32) -> Result<BackfillPage, RemoteError> {
        unexpected()
    }

    fn fetch_raw(&mut self, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn fetch_part(&mut self, _: &str, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn set_flags(&mut self, _: &[(String, MessageFlags, Vec<String>)]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn move_items(
        &mut self,
        _: &[String],
        _: &str,
        _: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn copy_items(&mut self, _: &[String], _: &str) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn destroy(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn unread_ids(&mut self, _: &str, _: i64) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn mark_read(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn create_folder(
        &mut self,
        _: Option<&str>,
        _: &str,
        _: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        unexpected()
    }

    fn rename_folder(&mut self, _: &str, _: Option<&str>, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn delete_folder(&mut self, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn set_subscribed(&mut self, _: &str, _: bool) -> Result<(), RemoteError> {
        unexpected()
    }

    fn append(
        &mut self,
        _: &str,
        _: &[u8],
        _: MessageFlags,
        _: Option<i64>,
    ) -> Result<String, RemoteError> {
        unexpected()
    }

    fn search(
        &mut self,
        _: Option<&str>,
        _: &SearchCriteria,
        _: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        unexpected()
    }

    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        unexpected()
    }

    fn wait(&mut self, _: Duration) -> Result<IdleOutcome, RemoteError> {
        unexpected()
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn close(&mut self) {}
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "Unexpected remote calls fail the test"
)]
fn unexpected<T>() -> Result<T, RemoteError> {
    panic!("unexpected JMAP operation")
}

fn jmap_fixture() -> (Fixture, AccountId) {
    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    fixture
        .storage
        .clone()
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
    fixture.clock.set(START);
    (fixture, account)
}

fn start_jmap(fixture: &Fixture, jmap: &Jmap) -> (Engine, Receiver<Event>) {
    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().connect_gate = Some(gate);
    let mut services = fixture.services();
    services.jmap = Box::new(jmap.clone());
    let engine = Engine::new(services, manual_sync(20));
    let events = engine.subscribe();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    (engine, events)
}

fn idle(events: &Receiver<Event>) {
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

fn queue_undo(engine: &Engine, account: AccountId) -> OutboxId {
    engine
        .execute(Command::SendWithUndo {
            draft: draft(account),
            replaces: None,
            seconds: WINDOW,
        })
        .unwrap();
    outbox(engine).first().unwrap().id
}

fn phase(fixture: &Fixture, id: OutboxId) -> OutboxPhase {
    fixture.storage.outbox_entry(id).unwrap().unwrap().phase
}

fn pending(cancel: bool) -> OutboxPhase {
    OutboxPhase::ServerPending {
        submission: SUBMISSION.into(),
        until: UNTIL,
        cancel,
    }
}

fn request_cancel(engine: &Engine, id: OutboxId) {
    engine.execute(Command::CancelOutgoing { id }).unwrap();
}

fn confirmed_cancel(events: &Receiver<Event>, id: OutboxId, account: AccountId) {
    until(events, |event| match event {
        Event::MessageSent { id: sent, .. } if *sent == id => panic!("canceled message was sent"),
        Event::OutgoingCanceled {
            id: canceled,
            account: owner,
        } => (*canceled, *owner) == (id, account),
        _ => false,
    });
}

#[test]
fn undo_holds_locally_when_jmap_delay_is_too_short() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    for seconds in [0, 86_401] {
        assert!(
            engine
                .execute(Command::SendWithUndo {
                    draft: draft(account),
                    replaces: None,
                    seconds,
                })
                .is_err()
        );
    }
    assert!(outbox(&engine).is_empty());

    let id = queue_undo(&engine, account);
    idle(&events);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });
    fixture.clock.set(UNTIL - 1);
    sync(&engine, &events, account);
    jmap.assert_calls(&[Call::Capability]);
    assert_eq!(outbox(&engine).first().unwrap().id, id);

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    jmap.assert_calls(&[Call::Capability, Call::Immediate]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn undo_cancels_while_jmap_capabilities_are_being_read() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().capability_gate = Some(gate);
    let id = queue_undo(&engine, account);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();

    request_cancel(&engine, id);
    confirmed_cancel(&events, id, account);
    release.send(()).unwrap();
    idle(&events);
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[Call::Capability]);
}

#[test]
fn undo_request_during_status_poll_reaches_the_server() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    idle(&events);
    assert_eq!(phase(&fixture, id), pending(false));

    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().status_gate = Some(gate);
    fixture.clock.set(UNTIL);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    request_cancel(&engine, id);
    assert_eq!(phase(&fixture, id), pending(true));
    assert_eq!(outbox(&engine).first().unwrap().id, id);

    release.send(()).unwrap();
    confirmed_cancel(&events, id, account);
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[
        Call::Capability,
        Call::Delayed(WINDOW),
        Call::Status,
        Call::Cancel,
    ]);
}

#[test]
fn undo_restart_recovers_a_cancellation_whose_reply_was_lost() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().cancellation = CancelResult::LostReply;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    idle(&events);
    request_cancel(&engine, id);
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    idle(&events);
    assert_eq!(phase(&fixture, id), pending(true));
    drop(engine);

    let (engine, events) = start_jmap(&fixture, &jmap);
    confirmed_cancel(&events, id, account);
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[
        Call::Capability,
        Call::Delayed(WINDOW),
        Call::Status,
        Call::Cancel,
        Call::Status,
    ]);
}

#[test]
fn undo_rejection_preserves_submission_until_final_status() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().cancellation = CancelResult::Refused;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    idle(&events);
    request_cancel(&engine, id);
    assert_eq!(failed(&events, FailureKind::Conflict), id);
    idle(&events);
    assert_eq!(phase(&fixture, id), pending(false));

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    assert!(matches!(
        outbox(&engine).first().unwrap().state,
        OutboxState::Failed(_)
    ));
    jmap.0.lock().unwrap().status = SubmissionStatus::Final;
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    until(&events, |event| match event {
        Event::OutgoingCanceled { .. } => panic!("the server refused cancellation"),
        Event::MessageSent {
            id: sent,
            account: owner,
        } => (*sent, *owner) == (id, account),
        _ => false,
    });
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[
        Call::Capability,
        Call::Delayed(WINDOW),
        Call::Status,
        Call::Cancel,
        Call::Status,
        Call::Status,
    ]);
}

#[test]
fn undo_refuses_a_message_over_the_upload_limit_before_submitting() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().max_upload = Some(10);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    assert_eq!(failed(&events, FailureKind::InvalidInput), id);

    assert!(failure_of(&engine, id).message.contains("10 bytes"));
    jmap.assert_calls(&[Call::Capability]);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::UndoWindow { until: UNTIL }
    );
}

/// An IMAP account holds the undo window on this machine. The returned
/// entry sits in that hold while its engine is gone.
fn held_across_a_restart() -> (Fixture, AccountId, Smtp, OutboxId) {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_undo(&engine, account);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });
    drop(engine);
    (fixture, account, smtp, id)
}

#[test]
fn a_locally_held_undo_send_survives_a_restart_and_is_sent_once_after_its_deadline() {
    let (fixture, account, smtp, id) = held_across_a_restart();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(UNTIL - 1);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });
    assert!(smtp.0.lock().unwrap().sends.is_empty());

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_locally_held_undo_send_can_be_canceled_after_a_restart() {
    let (fixture, account, smtp, id) = held_across_a_restart();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(UNTIL - 1);
    request_cancel(&engine, id);
    confirmed_cancel(&events, id, account);
    assert!(outbox(&engine).is_empty());

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(fixture.server.uids_of("Sent").is_empty());
}

fn queue_later(engine: &Engine, account: AccountId, at: i64, server_hold: bool) -> OutboxId {
    engine
        .execute(Command::SendLater {
            draft: draft(account),
            replaces: None,
            at,
            server_hold,
        })
        .unwrap();
    outbox(engine).first().unwrap().id
}

fn scheduled(engine: &Engine) -> Option<Scheduled> {
    let items = outbox(engine);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].undo, None);
    items[0].scheduled
}

fn smtp_hold(smtp: &Smtp, max_interval: u32) {
    smtp.0.lock().unwrap().future_release = Some(crate::FutureRelease {
        max_interval,
        max_until: i64::MAX,
    });
}

#[test]
fn a_scheduled_send_waits_on_this_device_and_goes_out_at_its_time() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, false);
    assert_eq!(
        scheduled(&engine),
        Some(Scheduled {
            at: AT,
            on_server: false,
            cancelable: true,
            cancellation_requested: false,
        })
    );
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: AT });
    fixture.clock.set(AT - 1);
    sync(&engine, &events, account);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert_eq!(scheduled(&engine).map(|s| s.at), Some(AT));

    fixture.clock.set(AT);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 1);
    assert_eq!(state.sends[0].0.hold_until, None);
    drop(state);
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_scheduled_send_survives_a_restart_and_is_canceled_before_its_time() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, false);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: AT });
    drop(engine);

    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(AT - 1);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: AT });
    assert_eq!(scheduled(&engine).map(|s| s.at), Some(AT));
    request_cancel(&engine, id);
    confirmed_cancel(&events, id, account);
    assert!(outbox(&engine).is_empty());

    fixture.clock.set(AT);
    sync(&engine, &events, account);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(fixture.server.uids_of("Sent").is_empty());
}

#[test]
fn a_scheduled_send_that_survives_a_restart_is_sent_at_its_time() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, false);
    sync(&engine, &events, account);
    drop(engine);

    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(AT);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(fixture.storage.outbox_entry(id).unwrap().is_none());
}

#[test]
fn a_scheduled_time_that_has_passed_sends_at_once() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, START, true);
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 1);
    assert_eq!(state.sends[0].0.hold_until, None);
}

#[test]
fn an_smtp_server_with_future_release_holds_the_message_and_it_cannot_be_canceled() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, true);
    sync(&engine, &events, account);

    assert_eq!(phase(&fixture, id), OutboxPhase::ServerHeld { until: AT });
    {
        let state = smtp.0.lock().unwrap();
        assert_eq!(state.sends.len(), 1);
        assert_eq!(state.sends[0].0.hold_until, Some(AT));
    }
    assert_eq!(
        scheduled(&engine),
        Some(Scheduled {
            at: AT,
            on_server: true,
            cancelable: false,
            cancellation_requested: false,
        })
    );
    let error = engine.execute(Command::CancelOutgoing { id }).unwrap_err();
    assert!(matches!(error, crate::Error::OutgoingInvalid(_)));
    // The server holds it with no way to take it back: nothing is sent again.
    fixture.clock.set(AT - 1);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    fixture.clock.set(AT);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn retry_of_an_unconfirmed_scheduled_send_preserves_its_release_time() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, true);
    assert_eq!(failed(&events, FailureKind::Conflict), id);
    assert_eq!(phase(&fixture, id), OutboxPhase::Submitting);

    smtp.0.lock().unwrap().future_release = None;
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: AT });
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert!(matches!(
        engine.execute(Command::RetryOutgoing { id }),
        Err(Error::OutgoingInvalid(_))
    ));

    fixture.clock.set(AT);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 2);
    assert_eq!(state.sends.first().unwrap().0.hold_until, Some(AT));
    assert_eq!(state.sends.last().unwrap().0.hold_until, None);
    drop(state);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_time_beyond_what_the_smtp_server_holds_is_held_on_this_device() {
    for limit in [None, Some(3600)] {
        let (fixture, account, smtp) = setup();
        if let Some(limit) = limit {
            smtp_hold(&smtp, limit);
        }
        fixture.clock.set(START);
        let (engine, events) = start(&fixture, &smtp, Http::default());
        let id = queue_later(&engine, account, START + 7200, true);
        sync(&engine, &events, account);
        assert_eq!(
            phase(&fixture, id),
            OutboxPhase::LocalHold {
                until: START + 7200
            },
            "limit {limit:?}"
        );
        assert!(smtp.0.lock().unwrap().sends.is_empty());
        assert_eq!(scheduled(&engine).map(|s| s.on_server), Some(false));

        fixture.clock.set(START + 7200);
        sync(&engine, &events, account);
        sync(&engine, &events, account);
        let state = smtp.0.lock().unwrap();
        assert_eq!(state.sends.len(), 1, "limit {limit:?}");
        assert_eq!(state.sends[0].0.hold_until, None);
    }
}

#[test]
fn a_scheduled_send_within_the_jmap_delay_limit_is_held_by_the_server_and_can_be_canceled() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, false);
    idle(&events);
    assert_eq!(phase(&fixture, id), pending(false));
    assert_eq!(
        scheduled(&engine),
        Some(Scheduled {
            at: UNTIL,
            on_server: true,
            cancelable: true,
            cancellation_requested: false,
        })
    );

    request_cancel(&engine, id);
    confirmed_cancel(&events, id, account);
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[
        Call::Capability,
        Call::Delayed(WINDOW),
        Call::Status,
        Call::Cancel,
    ]);
}

#[test]
fn a_scheduled_send_beyond_the_jmap_delay_limit_is_held_on_this_device() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, false);
    idle(&events);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });
    assert_eq!(scheduled(&engine).map(|s| s.on_server), Some(false));

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    jmap.assert_calls(&[Call::Capability, Call::Immediate]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_scheduled_send_beyond_the_jmap_delay_limit_is_held_by_a_server_that_holds_until_a_time() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1).holding(3600);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, true);
    idle(&events);
    // Past the delay a person can cancel, the server's FUTURERELEASE keeps
    // the message, and files the sent copy.
    jmap.assert_calls(&[Call::Capability, Call::Held(UNTIL)]);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::ServerHeld { until: UNTIL }
    );
    assert_eq!(scheduled(&engine).map(|s| s.on_server), Some(true));
}

#[test]
fn a_scheduled_send_past_what_the_jmap_server_holds_stays_on_this_device() {
    let (fixture, account) = jmap_fixture();
    // The server holds for 10 seconds, the person wants 20.
    let jmap = Jmap::new(WINDOW - 1).holding(10);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, true);
    idle(&events);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    jmap.assert_calls(&[Call::Capability, Call::Immediate]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_jmap_server_that_does_not_hold_until_a_time_is_not_asked_to() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, true);
    idle(&events);
    assert_eq!(phase(&fixture, id), OutboxPhase::LocalHold { until: UNTIL });
    assert!(
        !jmap
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| matches!(call, Call::Held(_)))
    );
}
