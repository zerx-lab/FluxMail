//! JSON batching: up to 20 requests in one HTTP round trip. A request that
//! Graph throttles or fails is sent again, alone, a bounded number of times;
//! what succeeded is never sent again.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use fluxmail_engine::{RemoteError, RemoteErrorKind, parse_retry_after};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::http::Method;

use crate::http::{Body, Http, IMMUTABLE_IDS, Reply, failure, protocol};

/// How many requests Graph accepts in one batch.
pub(crate) const BATCH_LIMIT: usize = 20;

/// How often one request is sent at the most: the first time and two more.
const ATTEMPTS: usize = 3;

/// The wait before the first repetition when Graph names none; it doubles
/// with each one after.
const BACKOFF: Duration = Duration::from_millis(250);

/// The longest the session waits before it sends failed requests again. A
/// request Graph asks to wait longer for stays failed, and its error carries
/// the wait: the engine retries after it, and no thread is parked for it
/// here.
const MAX_WAIT: Duration = Duration::from_secs(30);

/// The wait between the attempts at a batch. It ends early when the session
/// closes, so a closing account is not held up by Graph's wait.
#[derive(Default)]
pub(crate) struct Pause {
    stopped: Mutex<bool>,
    woke: Condvar,
    /// Every wait asked for, so tests see what was honoured.
    #[cfg(test)]
    pub(crate) asked: Mutex<Vec<Duration>>,
    /// Whether tests wait for real; they do not, but for the one that tests
    /// the wait itself.
    #[cfg(test)]
    real: std::sync::atomic::AtomicBool,
}

impl Pause {
    /// Waits `wait`. False when the session closed meanwhile (or before).
    fn wait(&self, wait: Duration) -> bool {
        #[cfg(test)]
        {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(wait);
            if !self.real.load(std::sync::atomic::Ordering::Relaxed) {
                return !*self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
            }
        }
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (stopped, _) = self
            .woke
            .wait_timeout_while(stopped, wait, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        !*stopped
    }

    /// Ends every wait, now and later.
    pub(crate) fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.woke.notify_all();
    }
}

/// One request of a batch.
pub(crate) struct Call {
    method: &'static str,
    /// A path and query under the API root (`/me/messages/{id}`).
    url: String,
    body: Option<Value>,
    /// The calls, by their place in the list given to [`Http::batch`], that
    /// must have succeeded before this one runs (`dependsOn`). Graph runs
    /// the requests of a batch in no particular order otherwise.
    after: Vec<usize>,
    /// Whether sending the request again after a server failure does what
    /// the first time did, or nothing. A failure of a request that is not
    /// leaves open whether it ran, so it is not repeated.
    idempotent: bool,
}

impl Call {
    pub(crate) fn get(url: String) -> Self {
        Self {
            method: "GET",
            url,
            body: None,
            after: Vec::new(),
            idempotent: true,
        }
    }

    pub(crate) fn post(url: String, body: Option<Value>) -> Self {
        Self {
            method: "POST",
            url,
            body,
            after: Vec::new(),
            idempotent: false,
        }
    }

    pub(crate) fn patch(url: String, body: Value) -> Self {
        Self {
            method: "PATCH",
            url,
            body: Some(body),
            after: Vec::new(),
            idempotent: true,
        }
    }

    /// Runs only once the call at `earlier` (its place in the list) has
    /// succeeded.
    pub(crate) fn after(mut self, earlier: usize) -> Self {
        self.after.push(earlier);
        self
    }

    /// Marks a `POST` that is harmless to repeat (a move, a deletion).
    pub(crate) fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }

    /// The request as the batch carries it. `id` is its place in the batch,
    /// `depends_on` the places of the requests it waits for.
    fn to_json(&self, id: usize, depends_on: &[usize]) -> Value {
        let id = id.to_string();
        let mut request = match &self.body {
            Some(body) => json!({
                "id": id, "method": self.method, "url": self.url, "body": body,
                "headers": { "Prefer": IMMUTABLE_IDS, "Content-Type": "application/json" },
            }),
            None => json!({
                "id": id, "method": self.method, "url": self.url,
                "headers": { "Prefer": IMMUTABLE_IDS },
            }),
        };
        if !depends_on.is_empty()
            && let Some(object) = request.as_object_mut()
        {
            let places: Vec<String> = depends_on.iter().map(ToString::to_string).collect();
            object.insert("dependsOn".to_owned(), json!(places));
        }
        request
    }
}

/// What Graph answered to one request of a batch.
pub(crate) struct Answer {
    /// Graph's status; 0 when there is no answer.
    pub(crate) status: u16,
    retry_after: Option<Duration>,
    body: Option<Value>,
    /// Why there is no answer: the batch carrying the request could not be
    /// sent or read.
    cause: Option<RemoteError>,
    /// Whether the answer came, but among others that made it unreadable:
    /// Graph can pass on a failing server's text or HTML as a `body`, and the
    /// whole batch is no JSON then.
    garbled: bool,
}

impl Answer {
    fn unanswered(cause: RemoteError) -> Self {
        Self {
            status: 0,
            retry_after: None,
            body: None,
            cause: Some(cause),
            garbled: false,
        }
    }

    /// The answer of a request that was not sent because one it waits for
    /// did not succeed (Graph's own 424).
    fn blocked() -> Self {
        Self {
            status: 424,
            retry_after: None,
            body: None,
            cause: None,
            garbled: false,
        }
    }

    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Whether the session cannot go on with this: no answer at all, a
    /// refused token, a timeout, throttling or a failing server. Other
    /// failures are the request's own.
    pub(crate) fn is_transient(&self) -> bool {
        matches!(self.status, 0 | 401 | 408 | 429 | 500..=599)
    }

    /// Whether what failed at every try can be the one message asked for:
    /// Graph answers 500 for some broken ones, or with what is no JSON.
    pub(crate) fn may_be_its_own(&self) -> bool {
        self.status == 500 || self.garbled
    }

    /// Whether the request may have run though it failed: no answer at all, a
    /// timeout or a failing server. Throttling and a refused token come
    /// before anything runs.
    pub(crate) fn outcome_unknown(&self) -> bool {
        matches!(self.status, 0 | 408 | 500..)
    }

    /// `self` when the status says success, else the error it means.
    pub(crate) fn ok(self) -> Result<Self, RemoteError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(self.error())
        }
    }

    pub(crate) fn error(&self) -> RemoteError {
        match &self.cause {
            Some(cause) => cause.clone(),
            None => failure(self.status, self.retry_after, self.body.as_ref()),
        }
    }

    /// The body as `T`.
    pub(crate) fn json<T: DeserializeOwned>(self) -> Result<T, RemoteError> {
        serde_json::from_value(self.body.unwrap_or(Value::Null))
            .map_err(|error| protocol(format!("Graph answered unexpected JSON: {error}")))
    }

    /// Whether `call` may be sent again: Graph refused it before it ran (a
    /// token it did not take, throttling), or it failed in a way that doing
    /// it twice does no harm after.
    fn repeatable(&self, call: &Call) -> bool {
        match self.status {
            401 | 429 => true,
            0 => self.garbled && call.idempotent,
            408 | 500..=599 => call.idempotent,
            _ => false,
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    responses: Vec<Response>,
}

#[derive(Deserialize)]
struct Response {
    id: String,
    status: u16,
    #[serde(default)]
    headers: HashMap<String, String>,
    body: Option<Value>,
}

impl Http {
    /// Runs `calls` in as few batches as Graph allows, and returns one answer
    /// per call, in order. A refused token, throttling, a timeout or a failing
    /// server in any answer that still stands after the repetitions
    /// ([`Self::batch_settled`]) fails the whole call: the session is of no
    /// further use. Other failures are the answer's to report.
    pub(crate) fn batch(&self, calls: &[Call]) -> Result<Vec<Answer>, RemoteError> {
        let answers = self.batch_settled(calls)?;
        match answers.iter().find(|answer| answer.is_transient()) {
            Some(answer) => Err(answer.error()),
            None => Ok(answers),
        }
    }

    /// Runs `calls` as [`Self::batch`] does, but returns what each request
    /// ended with, a failure of the session's kind included: the caller
    /// keeps the results of the requests that succeeded.
    ///
    /// A request that was throttled (429), refused for its token (401), timed
    /// out (408) or failed on the server (5xx) is sent again, alone, after the
    /// wait Graph asked for (or a doubling one), at most [`ATTEMPTS`] times in
    /// all. A request that is not idempotent is repeated only where Graph says
    /// it did not run. A request that succeeded is never sent again, so its
    /// answer stands whatever happens to the rest. A batch that could not be
    /// sent leaves its requests unanswered, with its error as the cause, and
    /// they are not repeated: what ran is unknown. Of one whose answer cannot
    /// be read the idempotent requests are repeated, at last each in a batch
    /// of its own, so that one of them does not spoil the others' answers.
    pub(crate) fn batch_settled(&self, calls: &[Call]) -> Result<Vec<Answer>, RemoteError> {
        let mut answers: Vec<Option<Answer>> = calls.iter().map(|_| None).collect();
        let mut pending: Vec<usize> = (0..calls.len()).collect();
        for attempt in 1..=ATTEMPTS {
            let apart = attempt == ATTEMPTS
                && pending.iter().any(|&index| {
                    answers
                        .get(index)
                        .and_then(Option::as_ref)
                        .is_some_and(|answer| answer.garbled)
                });
            for chunk in pending.chunks(if apart { 1 } else { BATCH_LIMIT }) {
                send_chunk(self, calls, chunk, &mut answers);
            }
            if attempt == ATTEMPTS {
                break;
            }
            let backoff = BACKOFF.saturating_mul(1 << attempt.saturating_sub(1).min(8));
            let (again, wait) = repeat(calls, &answers, &pending, backoff);
            if again.is_empty() || !self.pause.wait(wait) {
                break;
            }
            pending = again;
        }
        answers
            .into_iter()
            .map(|answer| answer.ok_or_else(|| protocol("Graph left a batch request unanswered")))
            .collect()
    }
}

/// Sends the calls at `chunk` (at most [`BATCH_LIMIT`], in order) as one
/// batch and records an answer for each in `answers`.
fn send_chunk(http: &Http, calls: &[Call], chunk: &[usize], answers: &mut [Option<Answer>]) {
    let mut requests: Vec<Value> = Vec::with_capacity(chunk.len());
    let mut sent: Vec<usize> = Vec::with_capacity(chunk.len());
    for (place, &index) in chunk.iter().enumerate() {
        let Some(call) = calls.get(index) else {
            continue;
        };
        let mut depends_on = Vec::new();
        let mut blocked = false;
        for &earlier in &call.after {
            match chunk.iter().position(|&member| member == earlier) {
                Some(before) if before < place => depends_on.push(before),
                // Answered before this batch: it must have succeeded.
                _ => {
                    blocked |= !answers
                        .get(earlier)
                        .and_then(Option::as_ref)
                        .is_some_and(Answer::is_success);
                }
            }
        }
        if blocked {
            if let Some(slot) = answers.get_mut(index) {
                *slot = Some(Answer::blocked());
            }
            continue;
        }
        requests.push(call.to_json(place, &depends_on));
        sent.push(place);
    }
    if requests.is_empty() {
        return;
    }
    let envelope = json!({ "requests": requests });
    let reply = http
        .send(
            Method::POST,
            &http.url("/$batch"),
            &Body::Json(&envelope),
            None,
        )
        .and_then(Reply::ok);
    let mut found: HashMap<usize, Answer> = HashMap::new();
    let mut garbled = false;
    let outcome = reply.and_then(|reply| {
        let Envelope { responses } = reply.json().map_err(|error| {
            garbled = true;
            RemoteError::new(RemoteErrorKind::Unreachable, error.message).as_answer()
        })?;
        for response in responses {
            let place = response
                .id
                .parse::<usize>()
                .ok()
                .filter(|place| sent.contains(place))
                .ok_or_else(|| {
                    protocol(format!(
                        "Graph answered a batch request that was never sent: {}",
                        response.id
                    ))
                })?;
            found.insert(
                place,
                Answer {
                    status: response.status,
                    retry_after: response
                        .headers
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
                        .and_then(|(_, value)| parse_retry_after(value, reply.date())),
                    body: response.body,
                    cause: None,
                    garbled: false,
                },
            );
        }
        Ok(())
    });
    let cause = match outcome {
        Ok(()) => protocol("Graph left a batch request unanswered"),
        Err(error) => error,
    };
    for place in sent {
        let Some(slot) = chunk.get(place).and_then(|&index| answers.get_mut(index)) else {
            continue;
        };
        *slot = Some(found.remove(&place).unwrap_or_else(|| Answer {
            garbled,
            ..Answer::unanswered(cause.clone())
        }));
    }
}

/// The calls among `pending` to send again, and how long to wait first. A
/// call goes again when its answer allows it and the wait asked for (Graph's,
/// or `backoff`) is within [`MAX_WAIT`]. A call that did not run for one it
/// waits for (424) goes again along with it.
fn repeat(
    calls: &[Call],
    answers: &[Option<Answer>],
    pending: &[usize],
    backoff: Duration,
) -> (Vec<usize>, Duration) {
    let answer = |index: usize| answers.get(index).and_then(Option::as_ref);
    let mut again: Vec<usize> = Vec::new();
    let mut wait = Duration::ZERO;
    for &index in pending {
        let (Some(call), Some(answer)) = (calls.get(index), answer(index)) else {
            continue;
        };
        let asked = answer.retry_after.unwrap_or(backoff);
        if answer.repeatable(call) && asked <= MAX_WAIT {
            again.push(index);
            wait = wait.max(asked);
        }
    }
    // Calls come in order and wait only for earlier ones, so one pass sees
    // every dependent of a repeated call.
    for &index in pending {
        let (Some(call), Some(this)) = (calls.get(index), answer(index)) else {
            continue;
        };
        if this.status == 424
            && call.after.iter().any(|earlier| again.contains(earlier))
            && call.after.iter().all(|earlier| {
                again.contains(earlier) || answer(*earlier).is_some_and(Answer::is_success)
            })
        {
            again.push(index);
        }
    }
    again.sort_unstable();
    (again, wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_names_its_body_and_opts_in_to_stable_ids() {
        let get = Call::get("/me/messages/m".into()).to_json(3, &[]);
        assert_eq!(get["id"], "3");
        assert_eq!(get["method"], "GET");
        assert!(get.get("body").is_none());
        assert_eq!(get["headers"]["Prefer"], IMMUTABLE_IDS);
        assert!(get["headers"].get("Content-Type").is_none());

        let patch = Call::patch("/me/messages/m".into(), json!({"isRead": true})).to_json(0, &[]);
        assert_eq!(patch["body"]["isRead"], true);
        assert_eq!(patch["headers"]["Content-Type"], "application/json");
        assert_eq!(patch["headers"]["Prefer"], IMMUTABLE_IDS);
    }

    // ---- repeating failed requests ---------------------------------------

    use std::sync::Arc;
    use std::time::Duration;

    use fluxmail_engine::RemoteErrorKind;
    use fluxmail_net::Network;

    use crate::fake::{BatchFault, FakeGraph, INBOX, TOKEN, TRASH};

    const T0: i64 = 1_700_000_000;

    fn http(fake: &FakeGraph) -> Http {
        Http::new(&Network::new(), &fake.api(), TOKEN, false, "")
    }

    fn read(http: &Http, id: &str) -> Call {
        Call::patch(
            http.under(&format!("/messages/{id}")),
            json!({ "isRead": true }),
        )
    }

    fn fault(
        method: &'static str,
        needle: &str,
        status: u16,
        retry_after: Option<u32>,
    ) -> BatchFault {
        BatchFault {
            method,
            needle: needle.to_owned(),
            status,
            retry_after,
            committed: false,
        }
    }

    fn requests(fake: &FakeGraph) -> Vec<Vec<String>> {
        fake.state()
            .batches
            .iter()
            .map(|batch| batch.iter().map(|item| item.request.clone()).collect())
            .collect()
    }

    fn asked(http: &Http) -> Vec<Duration> {
        http.pause.asked.lock().unwrap().clone()
    }

    #[test]
    fn a_throttled_request_is_sent_again_alone_after_the_wait_graph_named() {
        let fake = FakeGraph::start();
        let ids: Vec<String> = (0..3)
            .map(|n| fake.state().message(INBOX, &format!("m{n}"), T0 + n))
            .collect();
        fake.state().batch_faults.push(fault(
            "PATCH",
            &format!("/messages/{}", ids[1]),
            429,
            Some(2),
        ));
        let http = http(&fake);

        let calls: Vec<Call> = ids.iter().map(|id| read(&http, id)).collect();
        let answers = http.batch(&calls).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        assert_eq!(
            requests(&fake),
            [
                vec![
                    format!("PATCH /me/messages/{}", ids[0]),
                    format!("PATCH /me/messages/{}", ids[1]),
                    format!("PATCH /me/messages/{}", ids[2]),
                ],
                // Only the one that failed: its siblings are not sent again.
                vec![format!("PATCH /me/messages/{}", ids[1])],
            ]
        );
        assert_eq!(asked(&http), [Duration::from_secs(2)]);
        assert!(fake.state().messages.iter().all(|m| m.read));
    }

    #[test]
    fn a_request_that_timed_out_is_sent_again() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        fake.state()
            .batch_faults
            .push(fault("PATCH", &id, 408, None));
        let http = http(&fake);

        let answers = http.batch(&[read(&http, &id)]).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        assert_eq!(requests(&fake).len(), 2);
    }

    #[test]
    fn a_server_failure_is_repeated_with_a_doubling_wait_and_then_given_up() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        for _ in 0..3 {
            fake.state()
                .batch_faults
                .push(fault("PATCH", &id, 503, None));
        }
        let http = http(&fake);

        let error = http.batch(&[read(&http, &id)]).err().unwrap();

        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
        assert!(error.message.contains("HTTP 503"), "{}", error.message);
        assert_eq!(requests(&fake).len(), ATTEMPTS, "bounded");
        assert_eq!(
            asked(&http),
            [Duration::from_millis(250), Duration::from_millis(500)]
        );
        assert!(!fake.state().message_ref(&id).read);
    }

    #[test]
    fn a_batch_that_cannot_be_read_is_sent_again_and_at_last_one_by_one() {
        let fake = FakeGraph::start();
        let ids: Vec<String> = (0..3)
            .map(|n| fake.state().message(INBOX, &format!("m{n}"), T0 + n))
            .collect();
        fake.state().garbling = Some((format!("/messages/{}", ids[1]), usize::MAX));
        let http = http(&fake);

        let calls: Vec<Call> = ids.iter().map(|id| read(&http, id)).collect();
        let answers = http.batch_settled(&calls).unwrap();

        assert_eq!(
            answers.iter().map(Answer::is_success).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert!(answers[1].outcome_unknown() && answers[1].may_be_its_own());
        assert_eq!(answers[1].error().kind, RemoteErrorKind::Unreachable);
        let sizes: Vec<usize> = requests(&fake).iter().map(Vec::len).collect();
        assert_eq!(sizes, [3, 3, 1, 1, 1]);
    }

    #[test]
    fn a_post_in_a_batch_that_cannot_be_read_is_not_sent_again() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        fake.state().garbling = Some(("/copy".to_owned(), 1));
        let http = http(&fake);
        let copy = Call::post(
            http.under(&format!("/messages/{id}/copy")),
            Some(json!({ "destinationId": INBOX })),
        );

        let answers = http.batch_settled(&[copy]).unwrap();

        assert!(answers[0].outcome_unknown());
        assert_eq!(requests(&fake).len(), 1);
        assert_eq!(fake.state().messages.len(), 2, "it ran");
    }

    #[test]
    fn a_failure_that_clears_up_in_time_is_no_failure() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        for status in [500, 502] {
            fake.state()
                .batch_faults
                .push(fault("PATCH", &id, status, None));
        }
        let http = http(&fake);

        let answers = http.batch(&[read(&http, &id)]).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        assert_eq!(requests(&fake).len(), 3);
        assert!(fake.state().message_ref(&id).read);
    }

    #[test]
    fn a_wait_beyond_the_cap_is_not_slept_and_travels_with_the_error() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        fake.state()
            .batch_faults
            .push(fault("PATCH", &id, 429, Some(120)));
        let http = http(&fake);

        let error = http.batch(&[read(&http, &id)]).err().unwrap();

        assert_eq!(error.kind, RemoteErrorKind::RateLimited);
        assert_eq!(error.retry_after, Some(Duration::from_secs(120)));
        assert_eq!(requests(&fake).len(), 1);
        assert_eq!(asked(&http), Vec::<Duration>::new());
    }

    #[test]
    fn a_request_that_succeeded_keeps_its_answer_when_a_sibling_gives_out() {
        let fake = FakeGraph::start();
        let a = fake.state().message(INBOX, "a", T0);
        let b = fake.state().message(INBOX, "b", T0 + 1);
        for _ in 0..ATTEMPTS {
            fake.state()
                .batch_faults
                .push(fault("PATCH", &b, 429, Some(1)));
        }
        let http = http(&fake);

        let answers = http
            .batch_settled(&[read(&http, &a), read(&http, &b)])
            .unwrap();

        assert_eq!(
            answers
                .iter()
                .map(|answer| answer.status)
                .collect::<Vec<_>>(),
            [200, 429]
        );
        assert!(fake.state().message_ref(&a).read);
        let again = requests(&fake);
        assert_eq!(again.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 1]);
    }

    #[test]
    fn a_post_that_may_have_run_is_not_sent_again() {
        let fake = FakeGraph::start();
        let a = fake.state().message(INBOX, "a", T0);
        let b = fake.state().message(INBOX, "b", T0 + 1);
        // The server copies `b`, then fails the answer.
        fake.state().batch_faults.push(BatchFault {
            committed: true,
            ..fault("POST", &format!("{b}/copy"), 503, None)
        });
        let http = http(&fake);
        let copy = |id: &str| {
            Call::post(
                http.under(&format!("/messages/{id}/copy")),
                Some(json!({ "destinationId": TRASH })),
            )
        };

        let answers = http.batch_settled(&[copy(&a), copy(&b)]).unwrap();

        assert_eq!(
            answers
                .iter()
                .map(|answer| answer.status)
                .collect::<Vec<_>>(),
            [201, 503]
        );
        assert_eq!(requests(&fake).len(), 1, "a copy repeated is two copies");
        let copies = fake
            .state()
            .messages
            .iter()
            .filter(|m| m.folder == TRASH)
            .count();
        assert_eq!(copies, 2);
    }

    #[test]
    fn a_throttled_post_is_sent_again_for_it_did_not_run() {
        let fake = FakeGraph::start();
        let a = fake.state().message(INBOX, "a", T0);
        fake.state()
            .batch_faults
            .push(fault("POST", &format!("{a}/copy"), 429, Some(1)));
        let http = http(&fake);

        let call = Call::post(
            http.under(&format!("/messages/{a}/copy")),
            Some(json!({ "destinationId": TRASH })),
        );
        let answers = http.batch(&[call]).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        let copies = fake
            .state()
            .messages
            .iter()
            .filter(|m| m.folder == TRASH)
            .count();
        assert_eq!(copies, 1);
    }

    #[test]
    fn a_dependent_request_names_its_dependency_and_follows_its_retry() {
        let fake = FakeGraph::start();
        let id = fake.state().message(INBOX, "a", T0);
        fake.state()
            .batch_faults
            .push(fault("PATCH", &id, 429, Some(1)));
        let http = http(&fake);
        let calls = [
            read(&http, &id),
            Call::patch(
                http.under(&format!("/messages/{id}")),
                json!({ "flag": { "flagStatus": "flagged" } }),
            )
            .after(0),
        ];

        let answers = http.batch(&calls).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        let state = fake.state();
        assert_eq!(state.batches.len(), 2);
        // Blocked by the failure of what it waited for (424), then sent with
        // it again.
        for batch in &state.batches {
            assert_eq!(batch.len(), 2);
            assert!(batch.first().unwrap().depends_on.is_empty());
            assert_eq!(batch[1].depends_on, ["0"]);
        }
        let stored = state.message_ref(&id);
        assert!(stored.read && stored.flagged);
        assert!(state.violations.is_empty(), "{:?}", state.violations);
    }

    #[test]
    fn a_request_whose_dependency_failed_for_good_is_not_run() {
        let fake = FakeGraph::start();
        let http = http(&fake);
        let calls = [
            read(&http, "gone"),
            Call::patch(
                http.under("/messages/gone"),
                json!({ "flag": { "flagStatus": "flagged" } }),
            )
            .after(0),
        ];

        let answers = http.batch(&calls).unwrap();

        assert_eq!(
            answers
                .iter()
                .map(|answer| answer.status)
                .collect::<Vec<_>>(),
            [404, 424]
        );
        assert_eq!(requests(&fake).len(), 1);
    }

    #[test]
    fn a_dependency_in_an_earlier_batch_is_a_fact_not_a_reference() {
        let fake = FakeGraph::start();
        let ids: Vec<String> = (0..21)
            .map(|n| fake.state().message(INBOX, &format!("m{n}"), T0 + n))
            .collect();
        let http = http(&fake);
        let mut calls: Vec<Call> = ids.iter().take(20).map(|id| read(&http, id)).collect();
        // The twenty-first request waits for the twentieth: another batch.
        calls.push(read(&http, &ids[20]).after(19));

        let answers = http.batch(&calls).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        let state = fake.state();
        assert_eq!(state.batches.len(), 2);
        assert!(state.batches[1][0].depends_on.is_empty());
        assert!(state.violations.is_empty(), "{:?}", state.violations);
    }

    #[test]
    fn a_dependency_that_gave_out_in_an_earlier_batch_blocks_and_then_retries_with_it() {
        let fake = FakeGraph::start();
        let ids: Vec<String> = (0..21)
            .map(|n| fake.state().message(INBOX, &format!("m{n}"), T0 + n))
            .collect();
        fake.state()
            .batch_faults
            .push(fault("PATCH", &ids[19], 429, Some(1)));
        let http = http(&fake);
        let mut calls: Vec<Call> = ids.iter().take(20).map(|id| read(&http, id)).collect();
        calls.push(read(&http, &ids[20]).after(19));

        let answers = http.batch(&calls).unwrap();

        assert!(answers.iter().all(Answer::is_success));
        let state = fake.state();
        // The first batch of twenty; the twenty-first was never sent, for
        // what it waits for had failed. Then the two together.
        assert_eq!(state.batches.len(), 2);
        assert_eq!(state.batches[0].len(), 20);
        assert_eq!(state.batches[1].len(), 2);
        assert_eq!(state.batches[1][1].depends_on, ["0"]);
        assert!(state.messages.iter().all(|m| m.read));
    }

    #[test]
    fn a_wait_ends_when_the_session_closes() {
        let pause = Arc::new(Pause::default());
        pause.real.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            pause.wait(Duration::from_millis(5)),
            "a short wait is served"
        );

        let waiting = Arc::clone(&pause);
        let handle = std::thread::spawn(move || waiting.wait(Duration::from_secs(600)));
        pause.stop();
        assert!(!handle.join().unwrap(), "a closed session is not waited on");
        assert!(!pause.wait(Duration::from_secs(600)), "nor later");
    }
}
