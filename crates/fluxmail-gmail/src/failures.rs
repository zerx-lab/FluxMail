//! The messages Gmail fails to give, as all labels and sessions of an account
//! know them.
//!
//! Every label follows the same history, so a message that cannot be read is
//! in the way of each of them. What one label learns of it here spares the
//! others the request. The checkpoint of a label keeps a copy for the
//! messages that label went on without, which brings the knowledge back
//! after a restart.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
};

use crate::quota::lock;

/// How often Gmail may fail to give a message before the person is told.
/// With the waits in between, that takes about two hours.
pub(crate) const MAX_ATTEMPTS: u32 = 8;
/// How long, in seconds, until a message is asked for again after its first
/// failure. The wait doubles with each further one.
const FIRST_WAIT: i64 = 60;
/// The longest wait, in seconds.
const ASK_AGAIN: i64 = 60 * 60;
/// How many messages of an account may be failing before the sync waits for
/// Gmail instead of going on without more of them.
const MAX_FAILING: usize = 500;
/// How many of the messages the person was told of are remembered.
const MAX_TOLD: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Failing {
    /// How often Gmail failed to give the message, up to [`MAX_ATTEMPTS`].
    pub(crate) attempts: u32,
    /// When to ask for it again, in Unix seconds.
    pub(crate) due: i64,
}

impl Failing {
    pub(crate) const fn given_up(self) -> bool {
        self.attempts >= MAX_ATTEMPTS
    }
}

#[derive(Default)]
pub(crate) struct Failures(Mutex<State>);

#[derive(Default)]
struct State {
    failing: HashMap<String, Failing>,
    /// The labels whose checkpoint was read since the start. From there on
    /// `failing` knows better than their copies: a message it does not have
    /// was answered for.
    recalled: HashSet<String>,
    /// The messages that were given up, oldest first.
    told: VecDeque<String>,
    /// Whether the person has yet to be told of some of them.
    untold: bool,
}

impl Failures {
    /// Takes in the copies in the checkpoint of `label`, unless that was
    /// done before.
    pub(crate) fn recall<'a>(
        &self,
        label: &str,
        copies: impl IntoIterator<Item = (&'a str, Failing)>,
    ) {
        let mut state = lock(&self.0);
        if state.recalled.contains(label) {
            return;
        }
        state.recalled.insert(label.to_owned());
        for (id, copy) in copies {
            if copy.given_up() {
                state.tell(id);
            }
            state
                .failing
                .entry(id.to_owned())
                .and_modify(|known| {
                    known.attempts = known.attempts.max(copy.attempts);
                    known.due = known.due.max(copy.due);
                })
                .or_insert(copy);
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<Failing> {
        lock(&self.0).failing.get(id).copied()
    }

    /// Counts a failure to give message `id`; `None` when too many others
    /// are failing to go on without it.
    pub(crate) fn failed(&self, id: &str, now: i64) -> Option<Failing> {
        lock(&self.0).count(id, now, 1)
    }

    /// Gives message `id` up, however often it failed; `None` as for
    /// [`failed`](Self::failed).
    pub(crate) fn give_up(&self, id: &str, now: i64) -> Option<Failing> {
        lock(&self.0).count(id, now, MAX_ATTEMPTS)
    }

    /// Gmail gave message `id`, or said that it is gone.
    pub(crate) fn answered(&self, id: &str) {
        lock(&self.0).failing.remove(id);
    }

    /// Whether messages were given up for the first time since the last
    /// call.
    pub(crate) fn take_untold(&self) -> bool {
        std::mem::take(&mut lock(&self.0).untold)
    }
}

impl State {
    fn count(&mut self, id: &str, now: i64, failures: u32) -> Option<Failing> {
        let known = self.failing.get(id).map(|failing| failing.attempts);
        if known.is_none() && self.failing.len() >= MAX_FAILING {
            return None;
        }
        let attempts = known
            .unwrap_or(0)
            .saturating_add(failures)
            .min(MAX_ATTEMPTS);
        let wait = (FIRST_WAIT << attempts.saturating_sub(1)).min(ASK_AGAIN);
        let failing = Failing {
            attempts,
            due: now.saturating_add(wait),
        };
        self.failing.insert(id.to_owned(), failing);
        if failing.given_up() && self.tell(id) {
            self.untold = true;
        }
        Some(failing)
    }

    /// Notes that the person is told of message `id`; whether that is new.
    fn tell(&mut self, id: &str) -> bool {
        if self.told.iter().any(|told| told == id) {
            return false;
        }
        self.told.push_back(id.to_owned());
        if self.told.len() > MAX_TOLD {
            self.told.pop_front();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_asked_for_less_and_less_often_and_told_of_once() {
        let failures = Failures::default();
        let mut now = 0;
        let mut waits = Vec::new();
        for _ in 0..=MAX_ATTEMPTS {
            assert!(!failures.take_untold());
            let failing = failures.failed("m", now).unwrap();
            waits.push((failing.due - now) / 60);
            now = failing.due;
            if waits.len() == 8 {
                assert!(failures.take_untold());
            }
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);

        // Nor again when it recovers and fails anew.
        failures.answered("m");
        assert_eq!(failures.get("m"), None);
        failures.give_up("m", now).unwrap();
        assert!(!failures.take_untold());
        failures.give_up("n", now).unwrap();
        assert!(failures.take_untold());
    }

    #[test]
    fn only_so_many_messages_are_gone_on_without() {
        let failures = Failures::default();
        for n in 0..MAX_FAILING {
            assert!(failures.failed(&format!("m{n}"), 0).is_some());
        }
        assert_eq!(failures.failed("more", 0), None);
        assert_eq!(failures.failed("m0", 0).unwrap().attempts, 2);
        failures.answered("m0");
        assert!(failures.failed("more", 0).is_some());
    }

    #[test]
    fn checkpoints_are_merged_and_each_is_read_once() {
        let failures = Failures::default();
        let copy = |attempts, due| ("m", Failing { attempts, due });
        failures.recall("A", [copy(3, 50)]);
        failures.recall("B", [copy(2, 70)]);
        assert_eq!(
            failures.get("m"),
            Some(Failing {
                attempts: 3,
                due: 70
            })
        );
        failures.answered("m");
        failures.recall("A", [copy(3, 50)]);
        assert_eq!(failures.get("m"), None);
    }
}
