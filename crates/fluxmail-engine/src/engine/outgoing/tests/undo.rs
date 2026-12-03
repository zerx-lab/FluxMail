use std::sync::mpsc::{self, Receiver as GateReceiver, Sender};
use std::time::Duration;

use fluxmail_proto::{MessageFlags, Quota, SearchCriteria};

use super::*;
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, RemoteFolder, RemoteItem, StoreConnector,
    StoreFeatures, StoreSession, SubmissionStatus,
};

const SUBMISSION: &str = "submission-1";
const START: i64 = 100;
const WINDOW: u32 = 20;
const UNTIL: i64 = 120;

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Capability,
    Delayed(u32),
    Immediate,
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
            status: SubmissionStatus::Pending,
            cancellation: CancelResult::Confirmed,
            calls: Vec::new(),
            connect_gate: None,
            capability_gate: None,
            status_gate: None,
        })))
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
        StoreFeatures {
            max_upload: self.0.lock().unwrap().max_upload,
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

    fn submit(&mut self, _: &[u8], _: &Envelope, _: Option<&str>) -> Result<(), RemoteError> {
        self.0.lock().unwrap().calls.push(Call::Immediate);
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

    fn create_folder(&mut self, _: Option<&str>, _: &str) -> Result<String, RemoteError> {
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

    fn append(&mut self, _: &str, _: &[u8], _: MessageFlags) -> Result<String, RemoteError> {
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
