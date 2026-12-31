use std::sync::mpsc::{self, Receiver as GateReceiver, Sender};
use std::time::Duration;

use fluxmail_proto::{MessageFlags, Quota, Scheduled, SearchCriteria};

use super::*;
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, RemoteFolder, RemoteItem, StoreConnector,
    StoreFeatures, StoreSession, SubmissionStatus,
};

mod sender;

const SUBMISSION: &str = "submission-1";
const SECOND: &str = "submission-2";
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
    Find,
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
    /// Fails the next delayed submission, or the next one held until a time,
    /// with this kind.
    delay_error: Option<RemoteErrorKind>,
    /// Whether the server finds the submission by its message.
    found: bool,
    /// Another submission of the same message, with its status.
    second: Option<SubmissionStatus>,
    /// Fails the next search for the submission with this kind.
    find_error: Option<RemoteErrorKind>,
    calls: Vec<Call>,
    connect_gate: Option<Gate>,
    capability_gate: Option<Gate>,
    status_gate: Option<Gate>,
    /// Whether there is an Archive folder besides Sent.
    archive: bool,
    /// Holds the next reads of a folder's changes, one gate each, and fails
    /// those that have an error.
    changes: VecDeque<(Gate, Option<RemoteError>)>,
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
            delay_error: None,
            found: true,
            second: None,
            find_error: None,
            calls: Vec::new(),
            connect_gate: None,
            capability_gate: None,
            status_gate: None,
            archive: false,
            changes: VecDeque::new(),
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

    /// Holds the next read of a folder's changes, which then ends with
    /// `error`, if any.
    fn hold_changes(&self, error: Option<RemoteError>) -> (GateReceiver<()>, Sender<()>) {
        let (gate, entered, release) = Gate::new();
        self.0.lock().unwrap().changes.push_back((gate, error));
        (entered, release)
    }

    fn count(&self, call: &Call) -> usize {
        let state = self.0.lock().unwrap();
        state.calls.iter().filter(|made| *made == call).count()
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
        let folder = |id: &str, name: &str, role| RemoteFolder {
            id: id.into(),
            parent: None,
            name: name.into(),
            role: Some(role),
            total: 0,
            unread: 0,
            subscribed: true,
            color: None,
            shared: false,
            rights: None,
        };
        let mut folders = vec![folder("sent", "Sent", MailboxRole::Sent)];
        if self.0.lock().unwrap().archive {
            folders.push(folder("archive", "Archive", MailboxRole::Archive));
        }
        Ok(folders)
    }

    fn changes(&mut self, _: &str, _: Option<&str>, _: u32) -> Result<Delta, RemoteError> {
        let step = self.0.lock().unwrap().changes.pop_front();
        if let Some((gate, error)) = step {
            gate.wait();
            if let Some(error) = error {
                return Err(error);
            }
        }
        Ok(Delta {
            state: "unchanged".into(),
            ..Delta::default()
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
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call::Delayed(seconds));
        match state.delay_error.take() {
            Some(kind) => Err(RemoteError::new(kind, "test: not taken")),
            None => Ok((SUBMISSION.into(), SubmissionStatus::Pending)),
        }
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
        let mut state = self.0.lock().unwrap();
        let held = matches!(call, Call::Held(_));
        state.calls.push(call);
        match state.delay_error.take_if(|_| held) {
            Some(kind) => Err(RemoteError::new(kind, "test: not taken")),
            None => Ok(()),
        }
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the message is looked for by its bare id"
    )]
    fn find_submissions(&mut self, message_id: &str) -> Result<Vec<String>, RemoteError> {
        assert!(!message_id.is_empty() && !message_id.contains('<'));
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call::Find);
        if let Some(kind) = state.find_error.take() {
            return Err(RemoteError::new(kind, "test: cannot look"));
        }
        let first = state.found.then_some(SUBMISSION);
        let second = state.second.map(|_| SECOND);
        Ok(first.into_iter().chain(second).map(str::to_owned).collect())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the original submission is polled"
    )]
    fn submission_status(&mut self, submission: &str) -> Result<SubmissionStatus, RemoteError> {
        let (status, gate) = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(Call::Status);
            if submission == SECOND {
                return Ok(state.second.unwrap());
            }
            assert_eq!(submission, SUBMISSION);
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
        let mut state = self.0.lock().unwrap();
        state.calls.push(Call::Cancel);
        if submission == SECOND {
            state.second = Some(SubmissionStatus::Canceled);
            return Ok(());
        }
        assert_eq!(submission, SUBMISSION);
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

    fn set_flags(&mut self, _: &[crate::RemoteEdit]) -> Result<(), RemoteError> {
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

    fn destroy(&mut self, _: &[String], _: &str) -> Result<Vec<String>, RemoteError> {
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

/// Queues a message whose hold ends at [`UNTIL`], [`WINDOW`] whole seconds
/// away: one more than was asked for, as the current one may be nearly over.
fn queue_undo(engine: &Engine, account: AccountId) -> OutboxId {
    engine
        .execute(Command::SendWithUndo {
            draft: draft(account),
            replaces: None,
            seconds: WINDOW - 1,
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
        return_to_editor: false,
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
    settled(&engine, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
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
fn an_undo_hold_never_ends_before_the_time_that_was_asked_for() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(1);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    engine
        .execute(Command::SendWithUndo {
            draft: draft(account),
            replaces: None,
            seconds: 5,
        })
        .unwrap();
    settled(&engine, account);

    // The clock may have been about to turn to the next second.
    fixture.clock.set(START + 5);
    sync(&engine, &events, account);
    assert_eq!(jmap.count(&Call::Immediate), 0);
    fixture.clock.set(START + 6);
    sync(&engine, &events, account);
    assert_eq!(jmap.count(&Call::Immediate), 1);
}

#[test]
fn a_message_leaves_between_two_folders_of_a_round() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().archive = true;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let (first, release_first) = jmap.hold_changes(None);
    let (second, release_second) = jmap.hold_changes(None);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    first.recv_timeout(Duration::from_secs(5)).unwrap();
    queue(&engine, draft(account));
    release_first.send(()).unwrap();

    // The round is stuck in its second folder.
    second.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(jmap.count(&Call::Immediate), 1);
    assert!(outbox(&engine).is_empty());

    release_second.send(()).unwrap();
    sync(&engine, &events, account);
    assert_eq!(jmap.count(&Call::Immediate), 1);
}

#[test]
fn a_message_is_taken_back_from_the_server_between_two_folders_of_a_round() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().archive = true;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    assert_eq!(phase(&fixture, id), pending(false));
    let (first, release_first) = jmap.hold_changes(None);
    let (second, release_second) = jmap.hold_changes(None);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    first.recv_timeout(Duration::from_secs(5)).unwrap();
    request_cancel(&engine, id);
    release_first.send(()).unwrap();

    second.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(jmap.count(&Call::Cancel), 1);
    assert!(outbox(&engine).is_empty());
    confirmed_cancel(&events, id, account);
    release_second.send(()).unwrap();
}

#[test]
fn a_message_leaves_while_the_sync_waits_for_its_quota() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let paced = RemoteError::new(RemoteErrorKind::Paced, "test: quota used up")
        .with_retry_after(Duration::from_secs(60));
    let (entered, release) = jmap.hold_changes(Some(paced));
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    settled(&engine, account);

    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(jmap.count(&Call::Immediate), 1);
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
    settled(&engine, account);
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[Call::Capability]);
}

#[test]
fn an_undo_window_ended_while_the_server_is_asked_does_not_start_again_here() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().capability_gate = Some(gate);
    queue_undo(&engine, account);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();

    engine.execute(Command::EndUndoWindows).unwrap();
    release.send(()).unwrap();
    settled(&engine, account);
    jmap.assert_calls(&[Call::Capability, Call::Immediate]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn undo_request_during_status_poll_reaches_the_server() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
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
    settled(&engine, account);
    request_cancel(&engine, id);
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    settled(&engine, account);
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
fn returning_a_held_send_survives_a_lost_answer_and_cannot_be_retried() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().cancellation = CancelResult::LostReply;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    let raw = fixture.storage.outbox_raw(id).unwrap().unwrap();
    let request = |account, compose| Command::ReturnHeldOutgoing {
        id,
        account,
        compose,
    };
    let compose = draft(account).compose;
    assert!(engine.execute(Command::TakeBackOutgoing { id }).is_err());
    assert!(engine.execute(request(account, ComposeId(99))).is_err());
    assert!(
        engine
            .execute(request(AccountId::new(999), compose))
            .is_err()
    );
    assert_eq!(phase(&fixture, id), pending(false));

    engine.execute(request(account, compose)).unwrap();
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    settled(&engine, account);
    assert!(matches!(
        phase(&fixture, id),
        OutboxPhase::ServerPending {
            cancel: true,
            return_to_editor: true,
            ..
        }
    ));
    assert!(engine.execute(request(account, compose)).is_err());
    assert!(engine.execute(Command::TakeBackOutgoing { id }).is_err());
    drop(engine);

    let (engine, events) = start_jmap(&fixture, &jmap);
    until(&events, |event| {
        event
            .outbox_items()
            .iter()
            .any(|item| item.id == id && item.state == OutboxState::Returned)
    });
    settled(&engine, account);
    assert!(engine.execute(Command::RetryOutgoing { id }).is_err());
    fixture.clock.set(UNTIL + 100);
    sync(&engine, &events, account);
    assert_eq!(fixture.storage.outbox_raw(id).unwrap().unwrap(), raw);
    assert_eq!(phase(&fixture, id), OutboxPhase::Ready);
    let Response::EditableDraft(edited) = engine
        .query(Query::EditableDraft {
            source: fluxmail_proto::DraftSource::Outbox(id),
            compose: ComposeId(99),
        })
        .unwrap()
    else {
        panic!("expected an editable message");
    };
    assert_eq!(edited.text, "Some body text");
    assert_eq!(edited.draft.bcc, draft(account).bcc);
    engine.execute(Command::TakeBackOutgoing { id }).unwrap();
    confirmed_cancel(&events, id, account);
    assert!(engine.execute(Command::TakeBackOutgoing { id }).is_err());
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
fn a_return_requested_during_a_status_poll_keeps_the_canceled_message() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    let (gate, entered, release) = Gate::new();
    jmap.0.lock().unwrap().status_gate = Some(gate);
    fixture.clock.set(UNTIL);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    engine
        .execute(Command::ReturnHeldOutgoing {
            id,
            account,
            compose: draft(account).compose,
        })
        .unwrap();
    release.send(()).unwrap();
    settled(&engine, account);
    let items = outbox(&engine);
    let item = items.first().unwrap();
    assert_eq!(item.state, OutboxState::Returned);
    assert!(item.undo.is_none());
    assert_eq!(jmap.count(&Call::Cancel), 1);
    request_cancel(&engine, id);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_refused_return_does_not_release_a_draft_of_mail_that_can_still_go_out() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().cancellation = CancelResult::Refused;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    engine
        .execute(Command::ReturnHeldOutgoing {
            id,
            account,
            compose: draft(account).compose,
        })
        .unwrap();
    assert_eq!(failed(&events, FailureKind::Conflict), id);
    assert_eq!(phase(&fixture, id), pending(false));
    assert!(engine.execute(Command::TakeBackOutgoing { id }).is_err());
    jmap.0.lock().unwrap().status = SubmissionStatus::Final;
    fixture.clock.set(UNTIL);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    until(&events, |event| match event {
        Event::OutgoingCanceled { .. } => panic!("the server refused to return the message"),
        Event::MessageSent { id: sent, .. } => *sent == id,
        _ => false,
    });
    assert!(outbox(&engine).is_empty());
}

#[test]
fn undo_rejection_preserves_submission_until_final_status() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().cancellation = CancelResult::Refused;
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    request_cancel(&engine, id);
    assert_eq!(failed(&events, FailureKind::Conflict), id);
    settled(&engine, account);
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
fn a_submission_the_server_forgot_after_its_time_counts_as_sent() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    jmap.0.lock().unwrap().status = SubmissionStatus::Unknown;

    // It may only be between two folders.
    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), pending(false));

    fixture.clock.set(UNTIL + 600);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    until(&events, |event| match event {
        Event::OutgoingCanceled { .. } => panic!("nobody took the message back"),
        Event::MessageSent { id: sent, .. } => *sent == id,
        _ => false,
    });
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_message_wanted_back_that_the_server_forgot_is_left_to_the_person() {
    for resend in [false, true] {
        let (fixture, account) = jmap_fixture();
        let jmap = Jmap::new(WINDOW);
        let (engine, events) = start_jmap(&fixture, &jmap);
        idle(&events);
        let id = queue_undo(&engine, account);
        settled(&engine, account);
        jmap.0.lock().unwrap().status = SubmissionStatus::Unknown;
        request_cancel(&engine, id);
        settled(&engine, account);
        assert_eq!(phase(&fixture, id), pending(true));

        fixture.clock.set(UNTIL + 600);
        sync(&engine, &events, account);
        assert_eq!(failure_of(&engine, id).kind, FailureKind::Unconfirmed);
        assert_eq!(outbox(&engine).first().unwrap().undo, None);

        if resend {
            engine.execute(Command::RetryOutgoing { id }).unwrap();
            until(
                &events,
                |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
            );
        } else {
            request_cancel(&engine, id);
        }
        assert!(outbox(&engine).is_empty());
        let sent_again = jmap.0.lock().unwrap().calls.contains(&Call::Immediate);
        assert_eq!(sent_again, resend);
    }
}

#[test]
fn a_far_scheduled_message_the_server_forgot_does_not_stay_canceling_until_its_time() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(3600);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, AT, false);
    settled(&engine, account);
    jmap.0.lock().unwrap().status = SubmissionStatus::Unknown;
    request_cancel(&engine, id);
    settled(&engine, account);
    assert!(scheduled(&engine).unwrap().cancellation_requested);

    fixture.clock.set(START + 600);
    sync(&engine, &events, account);

    assert_eq!(failure_of(&engine, id).kind, FailureKind::Unconfirmed);
    request_cancel(&engine, id);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_server_that_takes_no_requests_now_leaves_the_hold_to_this_device() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().delay_error = Some(RemoteErrorKind::RateLimited);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    settled(&engine, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
    assert_eq!(outbox(&engine).first().unwrap().state, OutboxState::Queued);

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    jmap.assert_calls(&[Call::Capability, Call::Delayed(WINDOW), Call::Immediate]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_refused_hold_can_be_undone_but_one_whose_answer_was_lost_is_unconfirmed() {
    for (kind, expected) in [
        (
            RemoteErrorKind::Denied,
            OutboxPhase::UndoWindow { until: UNTIL },
        ),
        (RemoteErrorKind::Unreachable, unanswered(false, false)),
    ] {
        let (fixture, account) = jmap_fixture();
        let jmap = Jmap::new(WINDOW);
        jmap.0.lock().unwrap().delay_error = Some(kind);
        let (engine, events) = start_jmap(&fixture, &jmap);
        idle(&events);
        let id = queue_undo(&engine, account);
        settled(&engine, account);
        assert_eq!(phase(&fixture, id), expected, "{kind:?}");
        let unconfirmed = failure_of(&engine, id).message.contains("duplicate");
        assert_eq!(
            unconfirmed,
            expected == unanswered(false, false),
            "{kind:?}"
        );

        // Neither goes out again by itself.
        sync(&engine, &events, account);
        jmap.assert_calls(&[Call::Capability, Call::Delayed(WINDOW)]);
    }
}

fn unanswered(retry: bool, unknown: bool) -> OutboxPhase {
    OutboxPhase::HoldSubmitting {
        until: UNTIL,
        retry,
        unknown,
    }
}

/// A message whose undo window the server was asked to keep, the answer
/// having been lost, at the time `now`. The calls so far are forgotten.
fn unanswered_hold(now: i64) -> (Fixture, AccountId, Jmap, Engine, Receiver<Event>, OutboxId) {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().delay_error = Some(RemoteErrorKind::Unreachable);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_undo(&engine, account);
    assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
    settled(&engine, account);
    assert_eq!(phase(&fixture, id), unanswered(false, false));
    fixture.clock.set(now);
    jmap.0.lock().unwrap().calls.clear();
    (fixture, account, jmap, engine, events, id)
}

fn retry(engine: &Engine, id: OutboxId) {
    engine.execute(Command::RetryOutgoing { id }).unwrap();
}

fn sent(events: &Receiver<Event>, id: OutboxId) {
    until(
        events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
}

#[test]
fn a_message_the_server_may_hold_is_not_given_back_to_be_written_again() {
    let (_fixture, _, jmap, engine, _events, id) = unanswered_hold(START + 1);

    let edited = engine
        .query(Query::EditableDraft {
            source: fluxmail_proto::DraftSource::Outbox(id),
            compose: ComposeId(77),
        })
        .unwrap_err();
    let taken_back = engine
        .execute(Command::TakeBackOutgoing { id })
        .unwrap_err();

    assert_eq!(Failure::from(edited).kind, FailureKind::Unconfirmed);
    assert_eq!(Failure::from(taken_back).kind, FailureKind::Unconfirmed);
    assert_eq!(outbox(&engine).len(), 1);
    jmap.assert_calls(&[]);

    // The person may still give the entry up, knowing that.
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_message_the_server_may_hold_is_taken_back_before_it_is_sent_again() {
    // Within its time, and once that has passed.
    for now in [START + 1, UNTIL + 1] {
        let (_fixture, _, jmap, engine, events, id) = unanswered_hold(now);
        retry(&engine, id);
        sent(&events, id);
        jmap.assert_calls(&[
            Call::Find,
            Call::Status,
            Call::Cancel,
            Call::Find,
            Call::Status,
            Call::Immediate,
        ]);
        assert!(outbox(&engine).is_empty());
    }
}

#[test]
fn a_message_the_server_held_and_sent_is_not_sent_again() {
    let (_fixture, _, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
    jmap.0.lock().unwrap().status = SubmissionStatus::Final;
    retry(&engine, id);
    sent(&events, id);
    jmap.assert_calls(&[Call::Find, Call::Status]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_message_the_server_will_not_give_back_counts_as_sent_and_a_second_one_is_stopped() {
    // Of two submissions one is out, or the server will not stop it.
    for (status, cancellation) in [
        (SubmissionStatus::Final, CancelResult::Confirmed),
        (SubmissionStatus::Pending, CancelResult::Refused),
    ] {
        let (_fixture, _, jmap, engine, events, id) = unanswered_hold(START + 1);
        {
            let mut state = jmap.0.lock().unwrap();
            state.status = status;
            state.cancellation = cancellation;
            state.second = Some(SubmissionStatus::Pending);
        }
        retry(&engine, id);
        sent(&events, id);
        assert!(outbox(&engine).is_empty());
        let state = jmap.0.lock().unwrap();
        assert_eq!(state.second, Some(SubmissionStatus::Canceled), "{status:?}");
        assert!(!state.calls.contains(&Call::Immediate), "{status:?}");
    }
}

#[test]
fn a_message_is_sent_again_once_every_submission_of_it_was_taken_back() {
    let (_fixture, _, jmap, engine, events, id) = unanswered_hold(START + 1);
    jmap.0.lock().unwrap().second = Some(SubmissionStatus::Pending);
    retry(&engine, id);
    sent(&events, id);
    let state = jmap.0.lock().unwrap();
    assert_eq!(state.status, SubmissionStatus::Canceled);
    assert_eq!(state.second, Some(SubmissionStatus::Canceled));
    let sends = state.calls.iter().filter(|call| **call == Call::Immediate);
    assert_eq!(sends.count(), 1);
}

#[test]
fn a_message_the_server_has_no_record_of_is_sent_again_only_when_the_person_insists() {
    // Not found, forgotten, or a server that cannot search.
    for (found, error) in [
        (false, None),
        (true, None),
        (false, Some(RemoteErrorKind::Unsupported)),
    ] {
        let (fixture, account, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
        {
            let mut state = jmap.0.lock().unwrap();
            state.found = found;
            state.find_error = error;
            state.status = SubmissionStatus::Unknown;
        }
        retry(&engine, id);
        assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
        settled(&engine, account);
        assert!(failure_of(&engine, id).message.contains("duplicate"));
        assert_eq!(phase(&fixture, id), unanswered(false, true));
        sync(&engine, &events, account);
        let sends = |jmap: &Jmap| {
            let state = jmap.0.lock().unwrap();
            state
                .calls
                .iter()
                .filter(|call| **call == Call::Immediate)
                .count()
        };
        assert_eq!(sends(&jmap), 0);

        retry(&engine, id);
        sent(&events, id);
        assert_eq!(sends(&jmap), 1);
        let state = jmap.0.lock().unwrap();
        let finds = state.calls.iter().filter(|call| **call == Call::Find);
        assert_eq!(finds.count(), 2, "it is looked for each time");
    }
}

#[test]
fn only_a_first_try_the_server_gave_back_lets_a_later_one_be_called_taken_back() {
    for given_back in [true, false] {
        let (_fixture, account, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
        // The second try is refused before it leaves.
        jmap.0.lock().unwrap().max_upload = Some(10);
        if !given_back {
            jmap.0.lock().unwrap().found = false;
            retry(&engine, id);
            assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
            settled(&engine, account);
        }
        retry(&engine, id);
        assert_eq!(failed(&events, FailureKind::InvalidInput), id);
        settled(&engine, account);

        engine.execute(Command::CancelOutgoing { id }).unwrap();
        assert!(outbox(&engine).is_empty());
        let told = std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::OutgoingCanceled { .. }));
        assert_eq!(told, given_back);
    }
}

#[test]
fn nothing_is_sent_again_while_the_server_cannot_be_asked_about_the_first_try() {
    for (error, shown) in [
        (RemoteErrorKind::Unreachable, FailureKind::Unavailable),
        (RemoteErrorKind::RateLimited, FailureKind::RateLimited),
    ] {
        let (fixture, account, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
        jmap.0.lock().unwrap().find_error = Some(error);
        retry(&engine, id);
        assert_eq!(failed(&events, shown), id);
        jmap.assert_calls(&[Call::Find]);
        assert_eq!(phase(&fixture, id), unanswered(true, false));

        // The next round asks again by itself.
        engine
            .execute(Command::Sync {
                account: Some(account),
            })
            .unwrap();
        sent(&events, id);
        jmap.assert_calls(&[
            Call::Find,
            Call::Find,
            Call::Status,
            Call::Cancel,
            Call::Find,
            Call::Status,
            Call::Immediate,
        ]);
    }
}

#[test]
fn a_hold_the_server_gives_no_usable_answer_about_stays_unconfirmed() {
    let (fixture, account, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
    jmap.0.lock().unwrap().find_error = Some(RemoteErrorKind::Protocol);
    retry(&engine, id);
    assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
    settled(&engine, account);

    assert_eq!(phase(&fixture, id), unanswered(true, false));
    assert_eq!(failure_of(&engine, id).kind, FailureKind::Unconfirmed);
    jmap.assert_calls(&[Call::Find]);
}

#[test]
fn a_message_whose_taking_back_was_not_confirmed_is_asked_about_again() {
    let (_fixture, account, jmap, engine, events, id) = unanswered_hold(UNTIL + 1);
    jmap.0.lock().unwrap().cancellation = CancelResult::LostReply;
    retry(&engine, id);
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    jmap.assert_calls(&[Call::Find, Call::Status, Call::Cancel]);

    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    sent(&events, id);
    jmap.assert_calls(&[
        Call::Find,
        Call::Status,
        Call::Cancel,
        Call::Find,
        Call::Status,
        Call::Immediate,
    ]);
}

#[test]
fn a_scheduled_send_the_server_took_for_good_is_not_handed_over_again() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW - 1).holding(3600);
    jmap.0.lock().unwrap().delay_error = Some(RemoteErrorKind::Unreachable);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let id = queue_later(&engine, account, UNTIL, true);
    assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
    settled(&engine, account);
    jmap.0.lock().unwrap().status = SubmissionStatus::Final;

    retry(&engine, id);
    settled(&engine, account);

    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::ServerHeld { until: UNTIL }
    );
    jmap.assert_calls(&[
        Call::Capability,
        Call::Held(UNTIL),
        Call::Find,
        Call::Status,
    ]);
}

#[test]
fn a_held_message_the_server_would_only_take_in_parts_is_held_on_this_device() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    smtp.0.lock().unwrap().unstated_limit = Some(1);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, true);
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: AT,
            limited: 0
        }
    );
    assert!(smtp.0.lock().unwrap().sends.is_empty());

    fixture.clock.set(AT);
    sync(&engine, &events, account);
    let state = smtp.0.lock().unwrap();
    let reached: Vec<&[String]> = state
        .sends
        .iter()
        .map(|(envelope, _)| envelope.recipients.as_slice())
        .collect();
    assert_eq!(reached, [["recipient@example.com"], ["blind@example.org"]]);
}

#[test]
fn a_known_store_limit_refuses_the_encoded_message_before_queueing() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    jmap.0.lock().unwrap().max_upload = Some(5_000);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    let mut draft = draft(account);
    // The file fits. Its base64 representation alone exceeds the limit.
    draft
        .attachments
        .push(staged::file(&engine, &[0; 4_000], None));
    let error = engine
        .execute(Command::SendWithUndo {
            draft,
            replaces: None,
            seconds: WINDOW,
        })
        .unwrap_err();
    assert!(matches!(error, Error::TooLarge { size, limit: 5_000 } if size > 5_000));
    assert!(outbox(&engine).is_empty());
    jmap.assert_calls(&[]);
}

#[test]
fn undo_rechecks_a_changed_upload_limit_before_submitting() {
    let (fixture, account) = jmap_fixture();
    let jmap = Jmap::new(WINDOW);
    let (engine, events) = start_jmap(&fixture, &jmap);
    idle(&events);
    jmap.0.lock().unwrap().max_upload = Some(10);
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
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
    drop(engine);
    (fixture, account, smtp, id)
}

#[test]
fn a_locally_held_undo_send_survives_a_restart_and_is_sent_once_after_its_deadline() {
    let (fixture, account, smtp, id) = held_across_a_restart();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(UNTIL - 1);
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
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
    // The worker may finish an already-due send before execute returns.
    // The queue event still identifies the accepted request.
    let queued = engine.subscribe();
    engine
        .execute(Command::SendLater {
            draft: draft(account),
            replaces: None,
            at,
            server_hold,
        })
        .unwrap();
    std::iter::from_fn(|| queued.try_recv().ok())
        .find_map(|event| {
            event
                .outbox_items()
                .iter()
                .find(|item| item.account == account)
                .map(|item| item.id)
        })
        .unwrap()
}

fn scheduled(engine: &Engine) -> Option<Scheduled> {
    let items = outbox(engine);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].undo, None);
    items[0].scheduled
}

#[test]
fn ending_the_undo_windows_sends_what_is_held_here_and_leaves_what_was_put_off() {
    let (fixture, account, smtp, _) = held_across_a_restart();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue_later(&engine, account, AT, false);
    sync(&engine, &events, account);
    assert!(smtp.0.lock().unwrap().sends.is_empty());

    engine.execute(Command::EndUndoWindows).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    settled(&engine, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    assert_eq!(scheduled(&engine).map(|held| held.at), Some(AT));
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
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: AT,
            limited: 0
        }
    );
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
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: AT,
            limited: 0
        }
    );
    drop(engine);

    let (engine, events) = start(&fixture, &smtp, Http::default());
    fixture.clock.set(AT - 1);
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: AT,
            limited: 0
        }
    );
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
        |event| matches!(event, Event::MessageSent { id: sent, account: owner } if (*sent, *owner) == (id, account)),
    );
    assert!(outbox(&engine).is_empty());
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
    let source = staged::source(&fixture);
    let mut draft = draft(account);
    draft
        .attachments
        .push(staged::file(&engine, b"abc", Some(source)));
    engine
        .execute(Command::SendLater {
            draft,
            replaces: None,
            at: AT,
            server_hold: true,
        })
        .unwrap();
    let id = outbox(&engine).first().unwrap().id;
    sync(&engine, &events, account);

    assert_eq!(phase(&fixture, id), OutboxPhase::ServerHeld { until: AT });
    assert_eq!(staged::recent(&fixture), 0);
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
    assert_eq!(staged::recent(&fixture), 1);
}

#[test]
fn a_released_hold_whose_sent_copy_cannot_be_filed_is_sent_and_can_be_discarded() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, true);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::ServerHeld { until: AT });

    // The release time passes, and Sent takes no message of this size.
    fixture
        .server
        .offer(|features| features.max_upload = Some(1));
    fixture.clock.set(AT);
    sync(&engine, &events, account);
    let item = outbox(&engine).pop().unwrap();
    assert!(item.accepted, "the server released the message");
    assert!(
        matches!(item.state, OutboxState::Failed(_)),
        "{:?}",
        item.state
    );

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn a_handover_the_server_puts_off_is_made_again_and_the_message_stays_scheduled() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Deferred);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let id = queue_later(&engine, account, AT, true);
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: START + 61,
            limited: 1
        }
    );
    assert!(matches!(outbox(&engine)[0].state, OutboxState::Queued));
    assert_eq!(
        scheduled(&engine).map(|s| (s.at, s.on_server)),
        Some((AT, false))
    );

    fixture.clock.set(START + 60);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    fixture.clock.set(START + 61);
    sync(&engine, &events, account);
    assert_eq!(phase(&fixture, id), OutboxPhase::ServerHeld { until: AT });
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 2);
    assert_eq!(state.sends[1].0.hold_until, Some(AT));
}

#[test]
fn a_handover_put_off_past_the_scheduled_time_does_not_delay_the_message() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Deferred);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue_later(&engine, account, START + 30, true);
    sync(&engine, &events, account);

    fixture.clock.set(START + 29);
    sync(&engine, &events, account);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    fixture.clock.set(START + 30);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 2);
    assert_eq!(state.sends[1].0.hold_until, None);
    drop(state);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn refused_handovers_do_not_lengthen_the_wait_of_the_send_itself() {
    let (fixture, account, smtp) = setup();
    smtp_hold(&smtp, 86_400);
    // Eight handovers, then the send at its time.
    smtp.0
        .lock()
        .unwrap()
        .send_errors
        .extend([RemoteErrorKind::Deferred; 9]);
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let at = START + 9000;
    let id = queue_later(&engine, account, at, true);
    for handover in 1..=8 {
        sync(&engine, &events, account);
        let OutboxPhase::LocalHold { until, limited } = phase(&fixture, id) else {
            panic!("the message is not held here")
        };
        assert_eq!(limited, handover);
        fixture.clock.set(until);
    }
    assert_eq!(fixture.clock.now(), at);

    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: at + 61,
            limited: 1
        }
    );
    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 9);
    assert_eq!(state.sends[8].0.hold_until, None);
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
    assert_eq!(failed(&events, FailureKind::Unconfirmed), id);
    assert_eq!(phase(&fixture, id), OutboxPhase::Submitting);

    smtp.0.lock().unwrap().future_release = None;
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: AT,
            limited: 0
        }
    );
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
                until: START + 7200,
                limited: 0,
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
    settled(&engine, account);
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
    settled(&engine, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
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
    settled(&engine, account);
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
    settled(&engine, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );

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
    settled(&engine, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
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
