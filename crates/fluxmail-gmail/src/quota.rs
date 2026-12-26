//! Shared quota accounting for one Gmail user in the application's Google Cloud project.

use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use ureq::http::Method;

use crate::failures::Failures;

const WINDOW: Duration = Duration::from_secs(60);
const USER_LIMIT: u32 = 6_000;
const BACKGROUND_LIMIT: u32 = 4_800;
// Gmail counts each part of a batch. Allow a few metadata batches to get
// the first view on screen, then replenish at 80 units per second.
const BACKGROUND_BURST: u32 = 2_000;
const BACKGROUND_UNIT: Duration = Duration::from_micros(12_500);
const MAX_SERVER_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const BATCH_GROW_AFTER: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Priority {
    Foreground,
    /// Search is interactive but may consume many quota units in one request.
    Search,
    Background,
}

/// What the sessions of each account share.
#[derive(Default)]
pub(crate) struct Accounts(Mutex<HashMap<String, Account>>);

#[derive(Clone, Default)]
struct Account {
    budget: Arc<Budget>,
    failures: Arc<Failures>,
}

impl Accounts {
    pub(crate) fn budget(&self, username: &str) -> Arc<Budget> {
        self.account(username).budget
    }

    pub(crate) fn failures(&self, username: &str) -> Arc<Failures> {
        self.account(username).failures
    }

    fn account(&self, username: &str) -> Account {
        let mut key = username.to_ascii_lowercase();
        if let Some(name) = key.strip_suffix("@googlemail.com") {
            key.truncate(name.len());
            key.push_str("@gmail.com");
        }
        lock(&self.0).entry(key).or_default().clone()
    }
}

pub(crate) struct Budget {
    state: Mutex<State>,
    jitter: RandomState,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::new(now())),
            jitter: RandomState::new(),
        }
    }
}

impl Budget {
    pub(crate) fn admit(&self, cost: u32, priority: Priority) -> Result<(), RemoteError> {
        lock(&self.state).admit(now(), cost, priority)
    }

    pub(crate) fn batch_limit(&self) -> usize {
        lock(&self.state).batch_limit
    }

    pub(crate) fn shrink_batch(&self, attempted: usize) {
        lock(&self.state).shrink_batch(attempted);
    }

    pub(crate) fn throttle(&self, error: RemoteError) -> RemoteError {
        let mut state = lock(&self.state);
        let now = now();
        let jitter = self.jitter.hash_one((now, state.failures));
        let wait = state.throttle(now, error.retry_after, jitter);
        error.with_retry_after(wait)
    }
    pub(crate) fn throttle_batch(&self, error: RemoteError, attempted: usize) -> RemoteError {
        let mut state = lock(&self.state);
        let now = now();
        let jitter = self.jitter.hash_one((now, state.failures));
        let wait = state.throttle(now, error.retry_after, jitter);
        state.shrink_batch(attempted);
        error.with_retry_after(wait)
    }

    pub(crate) fn success(&self) {
        lock(&self.state).success(now());
    }
}

struct State {
    charges: VecDeque<(Instant, u32)>,
    used: u32,
    refilled_at: Instant,
    available: Duration,
    failures: u32,
    blocked_until: Option<Instant>,
    batch_limit: usize,
    batch_successes: u32,
}

impl State {
    fn new(now: Instant) -> Self {
        Self {
            charges: VecDeque::new(),
            used: 0,
            refilled_at: now,
            available: BACKGROUND_UNIT * BACKGROUND_BURST,
            failures: 0,
            blocked_until: None,
            batch_limit: crate::batch::READ_LIMIT,
            batch_successes: 0,
        }
    }

    fn admit(&mut self, now: Instant, cost: u32, priority: Priority) -> Result<(), RemoteError> {
        if let Some(wait) = self.cooldown(now) {
            return Err(RemoteError::new(
                RemoteErrorKind::RateLimited,
                "Gmail asked to wait before sending more requests",
            )
            .with_retry_after(wait));
        }
        if cost == 0 {
            return Ok(());
        }
        while let Some(&(at, units)) = self.charges.front() {
            if now.duration_since(at) < WINDOW {
                break;
            }
            self.used -= units;
            self.charges.pop_front();
        }
        let limit = if priority == Priority::Foreground {
            USER_LIMIT
        } else {
            BACKGROUND_LIMIT
        };
        let mut excess = self.used.saturating_add(cost).saturating_sub(limit);
        let mut wait = Duration::ZERO;
        if excess > 0 {
            wait = WINDOW;
            for &(at, units) in &self.charges {
                excess = excess.saturating_sub(units);
                if excess == 0 {
                    wait = WINDOW - now.duration_since(at);
                    break;
                }
            }
        }
        let charge = if priority == Priority::Background {
            let charge = BACKGROUND_UNIT * cost;
            self.available = (self.available + now.duration_since(self.refilled_at))
                .min(BACKGROUND_UNIT * BACKGROUND_BURST);
            self.refilled_at = now;
            wait = wait.max(charge.saturating_sub(self.available));
            charge
        } else {
            Duration::ZERO
        };
        if !wait.is_zero() {
            return Err(RemoteError::new(
                RemoteErrorKind::Paced,
                "Gmail request paused to stay within its quota",
            )
            .with_retry_after(wait));
        }
        self.available -= charge;
        self.charges.push_back((now, cost));
        self.used += cost;
        Ok(())
    }

    fn cooldown(&self, now: Instant) -> Option<Duration> {
        self.blocked_until?
            .checked_duration_since(now)
            .filter(|wait| !wait.is_zero())
    }

    fn throttle(&mut self, now: Instant, requested: Option<Duration>, jitter: u64) -> Duration {
        let requested = requested.unwrap_or_default().min(MAX_SERVER_WAIT);
        let wait = match self.cooldown(now) {
            // Concurrent refusals from an already blocked account can extend
            // a server deadline, but do not each count as another attempt.
            Some(remaining) => remaining.max(requested),
            None => {
                let base = 1_000_u64 << self.failures.min(5);
                self.failures = self.failures.saturating_add(1);
                Duration::from_millis(base + jitter % base).max(requested)
            }
        };
        self.blocked_until = Some(now + wait);
        wait
    }

    fn shrink_batch(&mut self, attempted: usize) {
        let base = self.batch_limit.min(attempted.max(1));
        self.batch_limit = (base / 2).max(1);
        self.batch_successes = 0;
    }

    fn success(&mut self, now: Instant) {
        if self.cooldown(now).is_some() {
            return;
        }
        if self.blocked_until.is_some() {
            self.failures = 0;
            self.blocked_until = None;
        }
        if self.batch_limit < crate::batch::READ_LIMIT {
            self.batch_successes = self.batch_successes.saturating_add(1);
            if self.batch_successes >= BATCH_GROW_AFTER {
                self.batch_limit = (self.batch_limit + 1).min(crate::batch::READ_LIMIT);
                self.batch_successes = 0;
            }
        }
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[expect(
    clippy::disallowed_methods,
    reason = "the native Gmail transport measures its quota on a monotonic clock; State accepts injected instants"
)]
fn now() -> Instant {
    Instant::now()
}

/// Gmail quota units per REST method, including the body format multiplier.
/// https://developers.google.com/workspace/gmail/api/guides/quotas#per-method-quota
pub(crate) fn cost(method: &Method, path: &str) -> u32 {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let mut route = path.trim_start_matches('/').split('/');
    let light = || {
        query
            .split('&')
            .any(|part| matches!(part, "format=metadata" | "format=minimal"))
    };
    match (method.as_str(), route.next(), route.next(), route.next()) {
        ("GET", Some("profile" | "labels" | "settings"), ..) => 1,
        ("GET", Some("history"), ..) => 2,
        ("GET", Some("messages" | "drafts"), None, _) => 5,
        ("GET", Some("messages"), Some(_), Some("attachments")) => 20,
        ("GET", Some("messages" | "drafts"), Some(_), _) => {
            if light() {
                20
            } else {
                60
            }
        }
        ("GET", Some("threads"), None, _) => 10,
        ("GET", Some("threads"), Some(_), _) => {
            if light() {
                40
            } else {
                120
            }
        }
        ("POST" | "DELETE" | "PATCH" | "PUT", Some("labels"), ..) => 5,
        ("POST", Some("messages"), Some("batchDelete" | "batchModify"), _) => 50,
        ("POST", Some("messages"), Some("import" | "insert") | None, _) => 25,
        ("POST", Some("messages" | "drafts"), Some("send"), _) => 100,
        ("DELETE", Some("messages" | "drafts"), Some(_), _) => 10,
        ("POST", Some("messages"), Some(_), Some("trash")) => 20,
        ("POST", Some("messages"), Some(_), Some("modify" | "untrash")) => 5,
        ("POST", Some("drafts"), None, _) => 10,
        ("PUT", Some("drafts"), Some(_), _) => 15,
        ("POST", Some("stop"), ..) => 50,
        ("POST", Some("watch"), ..) => 100,
        (_, Some("settings"), Some("sendAs"), _) => 100,
        (_, Some("settings"), _, _) => 5,
        _ => 100,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Priority::{Background, Foreground, Search};

    #[test]
    fn bulk_calls_pace_and_leave_room_for_foreground_work() {
        let at = now();
        let mut state = State::new(at);
        state.admit(at, 2_000, Background).unwrap();
        let blocked = state.admit(at, 500, Background).unwrap_err();
        assert_eq!(blocked.retry_after, Some(Duration::from_millis(6_250)));
        assert_eq!(blocked.kind, RemoteErrorKind::Paced);
        let later = at + Duration::from_secs(35);
        for units in [1_500, 500] {
            state.admit(later, units, Background).unwrap();
        }
        let latest = later + Duration::from_secs(10);
        state.admit(latest, 800, Background).unwrap();
        assert!(state.admit(latest, 1, Search).is_err());
        state.admit(latest, 1_200, Foreground).unwrap();
        let blocked = state.admit(latest, 1, Foreground).unwrap_err();
        assert_eq!(blocked.retry_after, Some(Duration::from_secs(15)));
        state.admit(at + WINDOW, 1, Foreground).unwrap();
    }

    #[test]
    fn server_cooldown_grows_and_success_after_it_resets_the_streak() {
        let at = now();
        let mut state = State::new(at);
        let first = state.throttle(at, None, 150);
        assert_eq!(first, Duration::from_millis(1_150));
        state.success(at);
        let blocked = state.admit(at, 1, Foreground).unwrap_err();
        assert_eq!(blocked.retry_after, Some(first));
        let second = state.throttle(at + first, None, 150);
        assert_eq!(second, Duration::from_millis(2_150));
        let requested = Duration::from_secs(15);
        let next = at + first + second;
        assert_eq!(state.throttle(next, Some(requested), 150), requested);
        state.success(next + requested);
        assert_eq!(state.throttle(next + requested, None, 150), first);
    }

    #[test]
    fn a_free_request_passes_a_full_window_but_not_a_server_cooldown() {
        let at = now();
        let mut state = State::new(at);
        state.admit(at, USER_LIMIT, Foreground).unwrap();
        assert!(state.admit(at, 1, Foreground).is_err());
        for priority in [Foreground, Search, Background] {
            state.admit(at, 0, priority).unwrap();
        }
        state.throttle(at, None, 0);
        let blocked = state.admit(at, 0, Foreground).unwrap_err();
        assert_eq!(blocked.kind, RemoteErrorKind::RateLimited);
    }

    #[test]
    fn batch_limit_halves_on_throttle_and_recovers_after_sustained_successes() {
        let at = now();
        let mut state = State::new(at);
        assert_eq!(state.batch_limit, crate::batch::READ_LIMIT);

        let wait = state.throttle(at, None, 0);
        state.shrink_batch(crate::batch::READ_LIMIT);
        assert_eq!(state.batch_limit, (crate::batch::READ_LIMIT / 2).max(1));

        // Successes during cooldown do not grow the batch limit.
        for _ in 0..BATCH_GROW_AFTER {
            state.success(at);
        }
        assert_eq!(state.batch_limit, (crate::batch::READ_LIMIT / 2).max(1));

        // Repeated throttling shrinks all the way down to single requests.
        let mut current = state.batch_limit;
        while current > 1 {
            state.shrink_batch(current);
            current = (current / 2).max(1);
            assert_eq!(state.batch_limit, current);
        }
        state.shrink_batch(1);
        assert_eq!(state.batch_limit, 1);

        // After cooldown expires, sustained successes grow the limit by one at a time.
        let after_cooldown = at + wait;
        for _ in 0..BATCH_GROW_AFTER {
            state.success(after_cooldown);
        }
        assert_eq!(state.batch_limit, 2);
    }

    #[test]
    fn requests_spend_quota_by_method_and_message_format() {
        for (method, path, expected) in [
            (Method::GET, "/profile", 1),
            (Method::GET, "/history?maxResults=25", 2),
            (Method::GET, "/messages?maxResults=25", 5),
            (Method::GET, "/messages/id?format=metadata&fields=id", 20),
            (Method::GET, "/messages/id?format=raw", 60),
            (Method::GET, "/messages/id", 60),
            (Method::GET, "/messages/id/attachments/part", 20),
            (Method::GET, "/threads/id?format=full", 120),
            (Method::POST, "/messages/batchModify", 50),
            (Method::POST, "/messages/id/trash", 20),
            (Method::POST, "/messages/id/untrash", 5),
            (Method::POST, "/messages/send", 100),
        ] {
            assert_eq!(cost(&method, path), expected, "{method} {path}");
        }
    }
}
