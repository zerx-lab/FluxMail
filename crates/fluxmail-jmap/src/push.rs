//! Push: the WebSocket of RFC 8887 when the session offers one (see
//! [`web_socket`]), else the EventSource stream of RFC 8620 §7.3.
//!
//! EventSource:
//! A reader thread owns the stream and turns its `state` events into
//! [`Frame`]s on a channel. [`JmapSession::wait_push`] waits on the channel,
//! so a wait honors its timeout without a clock and ends at once when the
//! client's [`Interrupt`](fluxmail_engine::Interrupt) cuts the stream.
//! Events that arrive between two waits stay queued: none is lost.
//!
//! Both kinds of connection share a [`Resume`]: what the session heard of
//! the server's state before the connection ended. The next connection
//! resumes from the last push state (`Last-Event-ID` on the stream,
//! `pushState` of `WebSocketPushEnable`), and a change counts as news only
//! when the state of one of its types differs from the one heard before.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use fluxmail_engine::{IdleOutcome, RemoteError, RemoteErrorKind};
use serde::Deserialize;
use serde_json::Value;

use crate::api::unsupported;
use crate::client::JmapSession;
use crate::http::{Http, interrupted};
use crate::session::{Session, expand};
use crate::web_socket;

/// The kinds of object whose changes the client hears of.
pub(crate) const TYPES: [&str; 4] = ["Email", "Mailbox", "EmailSubmission", "Identity"];
/// How often the server is asked to send a keep-alive `ping` event, in
/// seconds. Servers may raise it (Stalwart never goes below 30).
const PING_SECONDS: &str = "60";
/// How long the stream may stay silent before it counts as dead: three
/// missed pings.
const SILENCE: Duration = Duration::from_secs(180);
/// The longest event line accepted.
const MAX_LINE: u64 = 1024 * 1024;

/// What the reader thread reports.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// The state of an account's email or mailboxes changed.
    State,
    /// The stream ended, and why.
    End(String),
}

/// A `StateChange` (RFC 8620 §7.1), reduced to what a session uses.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StateChange {
    /// `StateChange` on a WebSocket; an event stream leaves it out.
    #[serde(rename = "@type", default)]
    pub(crate) kind: Option<String>,
    /// For each account, the new state of each type that changed.
    #[serde(default)]
    changed: HashMap<String, HashMap<String, Value>>,
    /// Encodes the entire server state visible to the user.
    #[serde(default)]
    push_state: Option<String>,
}

impl StateChange {
    /// The change in `text`, when it is one.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

/// What a session heard of the server's state, kept from one push
/// connection to the next.
#[derive(Debug, Default)]
pub(crate) struct Resume {
    heard: Mutex<Heard>,
}

#[derive(Debug, Default)]
struct Heard {
    /// Where to resume from: the last `pushState`, or event id.
    push_state: Option<String>,
    /// The state of each type of the account's objects as of the last change.
    states: BTreeMap<String, String>,
}

impl Resume {
    fn lock(&self) -> MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The push state a new connection resumes from.
    pub(crate) fn push_state(&self) -> Option<String> {
        self.lock().push_state.clone()
    }

    /// Remembers `state` as the point to resume from.
    pub(crate) fn note_push_state(&self, state: &str) {
        if !state.is_empty() {
            self.lock().push_state = Some(state.to_owned());
        }
    }

    /// Takes in `change`; whether it is news for `account`: the state of
    /// one of its types differs from the one heard before.
    pub(crate) fn news(&self, change: &StateChange, account: &str) -> bool {
        let mut heard = self.lock();
        if let Some(state) = change
            .push_state
            .as_deref()
            .filter(|state| !state.is_empty())
        {
            heard.push_state = Some(state.to_owned());
        }
        let Some(types) = change.changed.get(account) else {
            return false;
        };
        let mut news = false;
        for (kind, state) in types {
            let state = state
                .as_str()
                .map_or_else(|| state.to_string(), str::to_owned);
            if heard.states.get(kind) != Some(&state) {
                heard.states.insert(kind.clone(), state);
                news = true;
            }
        }
        news
    }
}

/// A connected stream.
#[derive(Debug)]
pub(crate) struct Push {
    events: Receiver<Frame>,
    /// Something, a ping at least, came over the stream: it worked.
    heard: Arc<AtomicBool>,
}

impl Push {
    pub(crate) fn new(events: Receiver<Frame>, heard: Arc<AtomicBool>) -> Self {
        Self { events, heard }
    }

    /// Opens the push connection: the WebSocket when the server offers one,
    /// else (or when it cannot be opened) the EventSource stream. It
    /// resumes from what `resume` heard.
    fn open(http: &Http, session: &Session, resume: &Arc<Resume>) -> Result<Self, RemoteError> {
        if let Some(url) = &session.web_socket_push {
            match web_socket::open(http, url, &session.account_id, resume) {
                Ok(push) => return Ok(push),
                Err(error) if session.event_source_url.is_some() && !http.interrupted() => {
                    log::warn!("the JMAP WebSocket push failed, using EventSource: {error}");
                }
                Err(error) => return Err(error),
            }
        }
        let template = session.event_source_url.as_deref().ok_or_else(|| {
            unsupported("the server offers no push (no WebSocket and no eventSourceUrl)")
        })?;
        let url = expand(
            template,
            &[
                ("types", &TYPES.join(",")),
                ("closeafter", "no"),
                ("ping", PING_SECONDS),
            ],
        );
        let last_event_id = resume.push_state();
        let body = http.open_stream(&url, SILENCE, last_event_id.as_deref())?;
        let (sender, events) = mpsc::channel();
        let heard = Arc::new(AtomicBool::new(false));
        let account = session.account_id.clone();
        let reader_heard = Arc::clone(&heard);
        let reader_resume = Arc::clone(resume);
        thread::Builder::new()
            .name("fluxmail-jmap-push".to_owned())
            .spawn(move || {
                read_events(
                    body.into_reader(),
                    &account,
                    &sender,
                    &reader_heard,
                    &reader_resume,
                );
            })
            .map_err(|error| {
                RemoteError::new(
                    RemoteErrorKind::Unreachable,
                    format!("cannot start the push reader: {error}"),
                )
            })?;
        Ok(Self { events, heard })
    }
}

impl JmapSession {
    /// Waits for news of the account for at most `timeout`.
    pub(crate) fn wait_push(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        if self.session.event_source_url.is_none() && self.session.web_socket_push.is_none() {
            return Err(unsupported(
                "the server offers no push (no WebSocket and no eventSourceUrl)",
            ));
        }
        if self.http.interrupted() {
            return Err(interrupted());
        }
        let push = match &mut self.push {
            Some(push) => push,
            slot => slot.insert(Push::open(&self.http, &self.session, &self.resume)?),
        };
        match push.events.recv_timeout(timeout) {
            Ok(Frame::State) => {
                // One wake-up covers every event queued behind it.
                while let Ok(Frame::State) = push.events.try_recv() {}
                Ok(IdleOutcome::Changed)
            }
            Ok(Frame::End(reason)) => self.push_ended(&reason),
            Err(RecvTimeoutError::Timeout) => Ok(IdleOutcome::TimedOut),
            Err(RecvTimeoutError::Disconnected) => self.push_ended("the push reader stopped"),
        }
    }

    /// The stream ended. A stream that had worked left a gap in what was
    /// heard, so the caller should look at the account; one that never
    /// worked is a failure.
    fn push_ended(&mut self, reason: &str) -> Result<IdleOutcome, RemoteError> {
        let heard = self
            .push
            .take()
            .is_some_and(|push| push.heard.load(Ordering::SeqCst));
        if self.http.interrupted() {
            return Err(interrupted());
        }
        if heard {
            Ok(IdleOutcome::Changed)
        } else {
            Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("the push stream ended: {reason}"),
            ))
        }
    }
}

/// Reads server-sent events from `reader` until it ends, sending a
/// [`Frame::State`] for every `state` event that is news for `account` and a
/// final [`Frame::End`]. An `id` field is the push state to resume from.
/// Returns early when nobody listens any more.
pub(crate) fn read_events(
    reader: impl Read,
    account: &str,
    frames: &Sender<Frame>,
    heard: &AtomicBool,
    resume: &Resume,
) {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut event = String::new();
    let mut data = String::new();
    let mut id = String::new();
    let reason = loop {
        line.clear();
        match reader.by_ref().take(MAX_LINE).read_line(&mut line) {
            Ok(0) => break "the server closed the stream".to_owned(),
            Ok(read)
                if !line.ends_with('\n') && u64::try_from(read).is_ok_and(|n| n >= MAX_LINE) =>
            {
                break "an event line is too long".to_owned();
            }
            Ok(_) => {}
            Err(error) => break format!("the stream broke off: {error}"),
        }
        heard.store(true, Ordering::SeqCst);
        let text = line.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            resume.note_push_state(&id);
            if event == "state"
                && news(&data, account, resume)
                && frames.send(Frame::State).is_err()
            {
                return;
            }
            event.clear();
            data.clear();
        } else if !text.starts_with(':') {
            let (field, value) = text.split_once(':').unwrap_or((text, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => {
                    event.clear();
                    event.push_str(value);
                }
                "data" => {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(value);
                    // Lines are bounded one by one; so is what they add up to.
                    if u64::try_from(data.len()).is_ok_and(|n| n > MAX_LINE) {
                        break "an event is too long".to_owned();
                    }
                }
                "id" if !value.contains('\0') => {
                    id.clear();
                    id.push_str(value);
                }
                _ => {}
            }
        }
    };
    drop(frames.send(Frame::End(reason)));
}

/// Whether the `StateChange` in `data` is news for `account`. Text that is
/// not one counts as news: looking at the account costs little.
fn news(data: &str, account: &str, resume: &Resume) -> bool {
    match StateChange::parse(data) {
        Some(change) => resume.news(&change, account),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(stream: &str, resume: &Resume) -> (Vec<Frame>, bool) {
        let (sender, receiver) = mpsc::channel();
        let heard = AtomicBool::new(false);
        read_events(stream.as_bytes(), "A1", &sender, &heard, resume);
        drop(sender);
        (receiver.iter().collect(), heard.load(Ordering::SeqCst))
    }

    fn frames(stream: &str) -> (Vec<Frame>, bool) {
        read(stream, &Resume::default())
    }

    #[test]
    fn state_events_for_the_account_become_frames() {
        let (frames, heard) = frames(
            ": comment\r\n\
             event: ping\r\ndata: {\"interval\": 60}\r\n\r\n\
             event: state\r\ndata: {\"@type\":\"StateChange\",\"changed\":{\"A1\":{\"Email\":\"7\"}}}\r\n\r\n\
             id: 5\nevent: state\ndata: {\"changed\":\ndata: {\"A1\":{\"Mailbox\":\"2\"}}}\n\n",
        );
        assert!(heard);
        assert_eq!(
            frames,
            [
                Frame::State,
                Frame::State,
                Frame::End("the server closed the stream".into())
            ]
        );
    }

    #[test]
    fn other_accounts_and_pings_are_ignored() {
        let (frames, _) = frames(
            "event: state\ndata: {\"changed\":{\"B2\":{\"Email\":\"7\"}}}\n\n\
             event: ping\ndata: {}\n\n\
             data: {\"changed\":{\"A1\":{}}}\n\n",
        );
        assert_eq!(frames, [Frame::End("the server closed the stream".into())]);
    }

    #[test]
    fn a_state_event_that_is_not_json_still_wakes_the_session() {
        let (frames, _) = frames("event: state\ndata: huh\n\n");
        assert_eq!(frames.first(), Some(&Frame::State));
    }

    #[test]
    fn an_endless_line_ends_the_stream() {
        let long = format!("data: {}", "x".repeat(2 * 1024 * 1024));
        let (frames, _) = frames(&long);
        assert_eq!(frames, [Frame::End("an event line is too long".into())]);
    }

    #[test]
    fn an_endless_event_ends_the_stream() {
        let line = format!("data: {}\n", "x".repeat(64 * 1024));
        let (frames, _) = frames(&line.repeat(32));
        assert_eq!(frames, [Frame::End("an event is too long".into())]);
    }

    #[test]
    fn an_empty_stream_was_never_heard() {
        let (frames, heard) = frames("");
        assert!(!heard);
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn the_last_event_id_is_where_a_new_stream_resumes() {
        let resume = Resume::default();
        assert_eq!(resume.push_state(), None);
        read(
            "id: p1\nevent: state\ndata: {\"changed\":{\"A1\":{\"Email\":\"1\"}}}\n\n\
             id: p2\nevent: ping\ndata: {}\n\n",
            &resume,
        );
        assert_eq!(resume.push_state().as_deref(), Some("p2"));
        // A change that names its push state moves the resume point too.
        read(
            "event: state\ndata: {\"changed\":{\"A1\":{\"Email\":\"2\"}},\"pushState\":\"p3\"}\n\n",
            &resume,
        );
        assert_eq!(resume.push_state().as_deref(), Some("p3"));
    }

    #[test]
    fn a_resumed_stream_reports_only_the_types_whose_state_differs() {
        let resume = Resume::default();
        let (first, _) = read(
            "event: state\ndata: {\"changed\":{\"A1\":{\"Email\":\"s1\",\"Mailbox\":\"m1\"}}}\n\n",
            &resume,
        );
        assert_eq!(first.first(), Some(&Frame::State));
        // The server repeats the state on resuming: nothing is new.
        let (repeat, _) = read(
            "event: state\ndata: {\"changed\":{\"A1\":{\"Email\":\"s1\",\"Mailbox\":\"m1\"}}}\n\n",
            &resume,
        );
        assert_eq!(repeat, [Frame::End("the server closed the stream".into())]);
        // One type moved, another did not.
        let (moved, _) = read(
            "event: state\ndata: {\"changed\":{\"A1\":{\"Email\":\"s1\",\"Mailbox\":\"m2\"}}}\n\n",
            &resume,
        );
        assert_eq!(moved.first(), Some(&Frame::State));
        // A type not heard of before is news too.
        let (added, _) = read(
            "event: state\ndata: {\"changed\":{\"A1\":{\"Identity\":\"i1\"}}}\n\n",
            &resume,
        );
        assert_eq!(added.first(), Some(&Frame::State));
    }
}
