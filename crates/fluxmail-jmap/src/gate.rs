//! How many API requests and blob uploads an account has in flight at once.
//!
//! A server tells how many requests (`maxConcurrentRequests`) and uploads
//! (`maxConcurrentUpload`) one user may have running (RFC 8620 §2). Each
//! session is sequential, but an account has several: the worker's, the one
//! that sends mail, the ones that only check a password. A [`Gates`] is
//! shared by every session a connector opens for one account; a request
//! waits for a free place before it is sent.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Duration;

use fluxmail_engine::RemoteError;

use crate::http::interrupted;
use crate::session::Limits;

/// How often a request that waits looks whether it was interrupted.
const RECHECK: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct Counts {
    capacity: usize,
    used: usize,
}

/// A counter of places that are taken and given back.
#[derive(Debug)]
pub(crate) struct Gate {
    counts: Mutex<Counts>,
    freed: Condvar,
}

/// A place taken in a [`Gate`]; given back when dropped.
#[derive(Debug)]
pub(crate) struct Permit {
    gate: Arc<Gate>,
}

impl Gate {
    fn new(capacity: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            counts: Mutex::new(Counts {
                capacity: capacity.unwrap_or(usize::MAX),
                used: 0,
            }),
            freed: Condvar::new(),
        })
    }

    fn set_capacity(&self, capacity: Option<usize>) {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .capacity = capacity.unwrap_or(usize::MAX);
        self.freed.notify_all();
    }

    /// Takes a place, waiting for one when all are taken. Ends with the
    /// interruption error when `cancelled` says so while it waits.
    pub(crate) fn enter(
        self: &Arc<Self>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Permit, RemoteError> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if counts.used < counts.capacity {
                counts.used = counts.used.saturating_add(1);
                return Ok(Permit {
                    gate: Arc::clone(self),
                });
            }
            if cancelled() {
                return Err(interrupted());
            }
            counts = self
                .freed
                .wait_timeout(counts, RECHECK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        {
            let mut counts = self
                .gate
                .counts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            counts.used = counts.used.saturating_sub(1);
        }
        self.gate.freed.notify_one();
    }
}

/// The gates of one account.
#[derive(Debug)]
pub(crate) struct Gates {
    /// API requests (`maxConcurrentRequests`).
    pub(crate) requests: Arc<Gate>,
    /// Blob uploads (`maxConcurrentUpload`).
    pub(crate) uploads: Arc<Gate>,
}

impl Gates {
    /// Sets how many places the gates have to what `limits` allow.
    pub(crate) fn adopt(&self, limits: &Limits) {
        self.requests.set_capacity(limits.max_concurrent_requests);
        self.uploads.set_capacity(limits.max_concurrent_uploads);
    }
}

/// The [`Gates`] of the accounts a connector has opened sessions for.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    accounts: Mutex<HashMap<String, Weak<Gates>>>,
}

impl Registry {
    /// The gates of the account named by `key`, made when no open session
    /// has them, with the places `limits` allow.
    pub(crate) fn gates(&self, key: String, limits: &Limits) -> Arc<Gates> {
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        accounts.retain(|_, gates| gates.strong_count() > 0);
        if let Some(gates) = accounts.get(&key).and_then(Weak::upgrade) {
            gates.adopt(limits);
            return gates;
        }
        let gates = Arc::new(Gates {
            requests: Gate::new(limits.max_concurrent_requests),
            uploads: Gate::new(limits.max_concurrent_uploads),
        });
        accounts.insert(key, Arc::downgrade(&gates));
        gates
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    fn limits(requests: Option<usize>, uploads: Option<usize>) -> Limits {
        Limits {
            max_calls: 16,
            max_get: 500,
            server_max_get: 500,
            max_set: 500,
            max_upload: None,
            max_request: None,
            max_concurrent_requests: requests,
            max_concurrent_uploads: uploads,
        }
    }

    #[test]
    fn a_full_gate_refuses_a_cancelled_wait_and_a_free_one_does_not() {
        let gate = Gate::new(Some(1));
        let held = gate.enter(|| true).unwrap();
        assert!(gate.enter(|| true).is_err());
        drop(held);
        assert!(gate.enter(|| true).is_ok());
    }

    #[test]
    fn a_place_given_back_wakes_the_request_that_waits() {
        let gate = Gate::new(Some(2));
        let first = gate.enter(|| false).unwrap();
        let second = gate.enter(|| false).unwrap();
        let (entered, woken) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let third = gate.enter(|| false).unwrap();
                let used = gate.counts.lock().unwrap().used;
                entered.send(used).unwrap();
                drop(third);
            });
            drop(first);
            // Two places were in use when the third request got in: its own
            // and `second`.
            assert_eq!(woken.recv().unwrap(), 2);
        });
        drop(second);
        assert_eq!(gate.counts.lock().unwrap().used, 0);
    }

    #[test]
    fn no_limit_means_no_waiting() {
        let gate = Gate::new(None);
        let places: Vec<_> = (0..64).map(|_| gate.enter(|| true).unwrap()).collect();
        assert_eq!(places.len(), 64);
    }

    #[test]
    fn sessions_of_one_account_share_a_gate_and_the_newest_limits_win() {
        let registry = Registry::default();
        let one = registry.gates("a\nada".into(), &limits(Some(1), Some(1)));
        let same = registry.gates("a\nada".into(), &limits(Some(1), Some(1)));
        let other = registry.gates("a\nbob".into(), &limits(Some(1), Some(1)));
        assert!(Arc::ptr_eq(&one, &same));
        assert!(!Arc::ptr_eq(&one, &other));
        let _held = one.requests.enter(|| true).unwrap();
        assert!(same.requests.enter(|| true).is_err());
        assert!(other.requests.enter(|| true).is_ok());
        registry.gates("a\nada".into(), &limits(Some(2), None));
        assert!(same.requests.enter(|| true).is_ok());
        assert!(same.uploads.enter(|| true).is_ok());
    }

    #[test]
    fn gates_of_a_closed_account_are_made_anew() {
        let registry = Registry::default();
        let first = registry.gates("a".into(), &limits(Some(1), None));
        let weak = Arc::downgrade(&first);
        drop(first);
        assert!(weak.upgrade().is_none());
        let again = registry.gates("a".into(), &limits(Some(3), None));
        assert_eq!(again.requests.counts.lock().unwrap().capacity, 3);
    }
}
