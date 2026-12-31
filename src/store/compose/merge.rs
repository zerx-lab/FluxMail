//! A successful outbox read is only a snapshot. A worker may already
//! have delivered a prefix before the merge refused the next message.

use std::{
    cell::RefCell,
    collections::{HashSet, hash_map::RandomState},
    hash::BuildHasher,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use fluxmail_proto::{
    AccountId, Bytes, Command, ComposeId, ContactMergeSelection, Event, IdentityId, MergeRequest,
    OutboxId,
};
use nsh_core::prelude::timer;

use super::{Either, Message, Store, race};

/// Until the command actually starts, callers can safely retry every row.
/// Once started, only a receipt can establish a retryable suffix.
pub(crate) struct Submission {
    pub(crate) queued: Option<Vec<OutboxId>>,
    pub(crate) error: Option<Message>,
}

/// An opaque correlation id, never a message id, recipient or credential.
fn token() -> Bytes {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let random = || RandomState::new().hash_one(sequence).to_le_bytes();
    Bytes([random(), random()].concat())
}

struct Waiting {
    token: Bytes,
    account: AccountId,
    identity: Option<IdentityId>,
    first: ComposeId,
    rows: usize,
    report: Option<Vec<OutboxId>>,
    invalid: bool,
}

impl Waiting {
    fn new(request: &MergeRequest) -> Self {
        Self {
            token: token(),
            account: request.account,
            identity: request.identity,
            first: request.compose,
            rows: request.rows.len(),
            report: None,
            invalid: false,
        }
    }

    /// Ignore unrelated and repeated events. Contradictory reports for this
    /// attempt must never release extra recipients for a retry.
    fn receive(&mut self, event: &Event) -> bool {
        let Event::MergeQueued {
            receipt,
            account,
            identity,
            first,
            rows,
            queued,
        } = event
        else {
            return false;
        };
        if receipt != &self.token {
            return false;
        }
        let mut ids = HashSet::new();
        if receipt.0.len() != MergeRequest::RECEIPT_BYTES
            || *account != self.account
            || *identity != self.identity
            || *first != self.first
            || usize::try_from(*rows) != Ok(self.rows)
            || queued.len() > self.rows
            || queued.iter().any(|id| id.get() <= 0 || !ids.insert(*id))
            || self.report.as_ref().is_some_and(|prior| prior != queued)
        {
            self.invalid = true;
        } else if self.report.is_none() {
            self.report = Some(queued.clone());
        }
        true
    }

    fn finish(&mut self, failed: bool) -> Option<Vec<OutboxId>> {
        if self.invalid {
            return None;
        }
        self.report
            .take()
            .filter(|ids| failed || ids.len() == self.rows)
    }
}

impl Store {
    pub(super) async fn queue_merge(
        self,
        request: MergeRequest,
        selection: Option<ContactMergeSelection>,
    ) -> Submission {
        let waiting = Waiting::new(&request);
        let receipt = Some(waiting.token.clone());
        let waiting = Rc::new(RefCell::new(waiting));
        let receiver = Rc::clone(&waiting);
        let (ready, answer) = async_channel::bounded(1);
        let subscription = self.subscribe_events(move |event| {
            if receiver.borrow_mut().receive(event) {
                ready.try_send(()).ok();
            }
        });
        let result = match selection {
            Some(selection) => self
                .send(Command::SendContactMerge {
                    request,
                    selection: Box::new(selection),
                    receipt,
                })
                .await
                .map_err(|error| match error {
                    Message::Conflict | Message::NotFound => {
                        Message::Label("contacts.team.merge_changed")
                    }
                    other => other,
                }),
            None => self
                .send(Command::SendMerge { request, receipt })
                .await
                .map_err(|error| match error {
                    Message::Conflict | Message::NotFound => {
                        Message::Label("office.review.merge_changed")
                    }
                    other => other,
                }),
        };
        // Even a refusal can have committed a prefix. Wait on the same
        // ordered stream that applied its OutboxChanged and terminal events.
        // An older backend may not provide a receipt. Never resend to probe.
        let received = race(answer.recv(), timer(Duration::from_secs(5))).await;
        self.unsubscribe_event(subscription);
        let queued = match received {
            Either::First(Ok(())) => waiting.borrow_mut().finish(result.is_err()),
            _ => None,
        };
        Submission {
            queued,
            error: result.err(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting() -> Waiting {
        Waiting {
            token: token(),
            account: AccountId::new(1),
            identity: Some(IdentityId::new(2)),
            first: ComposeId(10),
            rows: 3,
            report: None,
            invalid: false,
        }
    }

    fn receipt(waiting: &Waiting, ids: &[i64]) -> Event {
        Event::MergeQueued {
            receipt: waiting.token.clone(),
            account: waiting.account,
            identity: waiting.identity,
            first: waiting.first,
            rows: u32::try_from(waiting.rows).unwrap(),
            queued: ids.iter().copied().map(OutboxId::new).collect(),
        }
    }

    #[test]
    fn merge_receipt_is_per_attempt_and_a_repeat_never_advances_it() {
        let mut one = waiting();
        let two = waiting();
        assert_eq!(one.token.0.len(), MergeRequest::RECEIPT_BYTES);
        assert_ne!(one.token, two.token);
        assert!(!one.receive(&receipt(&two, &[])));
        assert!(one.finish(true).is_none());
        let result = receipt(&one, &[12, 20]);
        assert!(one.receive(&result));
        assert!(one.receive(&result));
        assert_eq!(
            one.finish(true),
            Some(vec![OutboxId::new(12), OutboxId::new(20)])
        );
        assert!(one.finish(true).is_none());
    }

    #[test]
    fn merge_receipt_rejects_invalid_or_inconsistent_evidence() {
        for ids in [vec![1, 1], vec![1, 2, 3, 4], vec![0], vec![-1]] {
            let mut attempt = waiting();
            let event = receipt(&attempt, &ids);
            assert!(attempt.receive(&event));
            assert!(attempt.finish(true).is_none());
        }
        for field in 0..4 {
            let mut attempt = waiting();
            let mut event = receipt(&attempt, &[]);
            if let Event::MergeQueued {
                account,
                identity,
                first,
                rows,
                ..
            } = &mut event
            {
                match field {
                    0 => *account = AccountId::new(9),
                    1 => *identity = None,
                    2 => *first = ComposeId(99),
                    _ => *rows = 1,
                }
            }
            assert!(attempt.receive(&event));
            assert!(attempt.finish(true).is_none());
        }
        let mut inconsistent = waiting();
        inconsistent.receive(&receipt(&inconsistent, &[9]));
        inconsistent.receive(&receipt(&inconsistent, &[]));
        assert!(inconsistent.finish(true).is_none());
        let mut successful = waiting();
        successful.receive(&receipt(&successful, &[9]));
        assert!(successful.finish(false).is_none());
    }
}
