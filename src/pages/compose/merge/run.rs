//! A merge that was handed to the engine, followed through the outbox.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{ComposeId, Failure, MergeRequest, OutboxId, OutboxItem, OutboxState};

use crate::store::{ComposeSender, outbox_failure, outbox_reason};

/// Where one message of a merge that ran stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Handed over, not seen in the outbox yet.
    Pending,
    Queued(OutboxId),
    Sending(OutboxId),
    Failed(OutboxId, &'static str, Failure),
    Sent,
    /// Sent, without the copy in the Sent folder.
    SentUnfiled(Failure),
    /// Delivery could not be verified. Never offer an automatic retry.
    Unsure,
    Canceled,
    /// The merge stopped before this row: it can be handed over again.
    NotQueued,
}

impl Outcome {
    fn of(item: &OutboxItem) -> Self {
        // The server has taken it: only its copy is still to be filed.
        if item.accepted && !item.partial {
            return match &item.state {
                OutboxState::Failed(error) => Self::SentUnfiled(error.clone()),
                OutboxState::Queued | OutboxState::Working | OutboxState::Returned => Self::Sent,
            };
        }
        match &item.state {
            OutboxState::Queued => Self::Queued(item.id),
            OutboxState::Working => Self::Sending(item.id),
            OutboxState::Returned => Self::Canceled,
            OutboxState::Failed(error) => {
                Self::Failed(item.id, outbox_failure(item), error.clone())
            }
        }
    }

    pub(super) fn text(&self) -> String {
        match self {
            Self::Pending => nsh_core::t!("compose.merge.state.pending"),
            Self::Queued(_) => nsh_core::t!("compose.merge.state.queued"),
            Self::Sending(_) => nsh_core::t!("compose.merge.state.sending"),
            Self::Failed(_, what, error) => {
                format!("{} {}", nsh_core::t!(*what), outbox_reason(error).text())
            }
            Self::Sent => nsh_core::t!("compose.merge.state.sent"),
            Self::SentUnfiled(error) => format!(
                "{} {}",
                nsh_core::t!("compose.merge.state.sent_unfiled"),
                outbox_reason(error).text()
            ),
            Self::Unsure => nsh_core::t!("compose.merge.state.unsure"),
            Self::Canceled => nsh_core::t!("compose.merge.state.canceled"),
            Self::NotQueued => nsh_core::t!("compose.merge.state.not_queued"),
        }
    }
}

/// A merge that was handed to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Run {
    /// What was asked for, with every row.
    request: Rc<MergeRequest>,
    pub(super) outcomes: Vec<Outcome>,
    /// The latest attempt may have skipped some unqueued rows after review.
    attempt: Vec<usize>,
    /// The row each message handed over is of.
    composes: HashMap<ComposeId, usize>,
    /// What the outbox held of others before the rows were handed over.
    others: HashSet<OutboxId>,
    /// The row of each entry seen in the outbox.
    entries: HashMap<OutboxId, usize>,
    /// Rows being taken back, unless the engine refused: leaving the outbox
    /// does not mean sent for them.
    canceling: HashSet<usize>,
}

impl Run {
    pub(super) fn new(request: MergeRequest) -> Self {
        Self {
            outcomes: vec![Outcome::NotQueued; request.rows.len()],
            attempt: Vec::new(),
            request: Rc::new(request),
            composes: HashMap::new(),
            others: HashSet::new(),
            entries: HashMap::new(),
            canceling: HashSet::new(),
        }
    }

    pub(super) fn address(&self, at: usize) -> Option<&str> {
        Some(&self.request.rows.get(at)?.to.address)
    }

    pub(super) fn uses_sender(&self, sender: &ComposeSender) -> bool {
        self.request.account == sender.account
            && self.request.identity == Some(sender.identity)
            && self.request.expected_sender.as_deref() == Some(sender.address.as_str())
    }

    /// Only rows not yet queued will use this choice.
    pub(super) fn change_sender(&mut self, sender: &ComposeSender) {
        let request = Rc::make_mut(&mut self.request);
        request.account = sender.account;
        request.identity = Some(sender.identity);
        request.expected_sender = Some(sender.address.to_string());
    }

    /// The rows the merge stopped before.
    pub(super) fn unqueued(&self) -> Vec<usize> {
        (0..)
            .zip(&self.outcomes)
            .filter(|(_, outcome)| **outcome == Outcome::NotQueued)
            .map(|(at, _)| at)
            .collect()
    }

    /// Whether nothing is left to happen to any row, or to do about one.
    pub(super) fn settled(&self) -> bool {
        self.outcomes
            .iter()
            .enumerate()
            .all(|(at, outcome)| match outcome {
                Outcome::Sent | Outcome::SentUnfiled(_) | Outcome::Canceled => true,
                // A failed attempt that disappeared from the outbox is final.
                // One we could never check may still be reported by the engine.
                Outcome::Unsure => self.entries.values().any(|entry| *entry == at),
                Outcome::Pending
                | Outcome::Queued(_)
                | Outcome::Sending(_)
                | Outcome::Failed(..)
                | Outcome::NotQueued => false,
            })
    }

    /// No submission means all pending rows can safely be retried. If the
    /// command did run, trust explicit events, but never infer success or a
    /// refusal from a failed outbox read. A later event can still resolve it.
    pub(super) fn finish(
        &mut self,
        refused: bool,
        outbox: Option<Result<&[OutboxItem], &crate::store::Message>>,
    ) {
        match outbox {
            None => self.settle(true),
            Some(Ok(items)) => {
                self.fill(items);
                self.settle(refused);
            }
            Some(Err(_)) => {
                for outcome in &mut self.outcomes {
                    if *outcome == Outcome::Pending {
                        *outcome = Outcome::Unsure;
                    }
                }
            }
        }
    }

    /// The request that hands over `rows` alone, numbered from `first`.
    pub(super) fn hand_over(&mut self, rows: &[usize], first: ComposeId) -> MergeRequest {
        self.attempt = rows.to_vec();
        for at in rows {
            if let Some(outcome) = self.outcomes.get_mut(*at) {
                *outcome = Outcome::Pending;
            }
        }
        MergeRequest {
            compose: first,
            rows: rows
                .iter()
                .filter_map(|at| self.request.rows.get(*at).cloned())
                .collect(),
            ..MergeRequest::clone(&self.request)
        }
    }

    /// Follows `rows` from now on, numbered from `first`. What `outbox` holds
    /// that is not of this merge never is.
    pub(super) fn follow(&mut self, rows: &[usize], first: ComposeId, outbox: &[OutboxItem]) {
        self.others.extend(
            outbox
                .iter()
                .filter(|item| !self.composes.contains_key(&item.compose))
                .map(|item| item.id),
        );
        self.composes
            .extend((first.0..).map(ComposeId).zip(rows.iter().copied()));
    }

    /// The entries of this merge among `items`, by row.
    fn take_entries<'a>(&mut self, items: &'a [OutboxItem]) -> HashMap<usize, &'a OutboxItem> {
        let found: HashMap<usize, &OutboxItem> = items
            .iter()
            .filter(|item| !self.others.contains(&item.id))
            .filter_map(|item| Some((*self.composes.get(&item.compose)?, item)))
            .collect();
        self.entries
            .extend(found.iter().map(|(at, item)| (item.id, *at)));
        found
    }

    /// The engine said what became of an entry that left the outbox.
    fn settle_entry(&mut self, id: OutboxId, outcome: Outcome) {
        if let Some(at) = self.entries.get(&id)
            && let Some(known) = self.outcomes.get_mut(*at)
        {
            *known = outcome;
        }
    }

    pub(super) fn sent(&mut self, id: OutboxId) {
        self.settle_entry(id, Outcome::Sent);
    }

    /// Nobody was sent the entry, and nobody will be.
    pub(super) fn canceled(&mut self, id: OutboxId) {
        self.settle_entry(id, Outcome::Canceled);
    }

    /// The entry of a row to take back, while it has not gone out and is not
    /// being taken back already.
    pub(super) fn cancelable(&self, at: usize) -> Option<OutboxId> {
        match self.outcomes.get(at)? {
            Outcome::Queued(id) | Outcome::Failed(id, ..) if !self.canceling.contains(&at) => {
                Some(*id)
            }
            _ => None,
        }
    }

    pub(super) fn cancel(&mut self, at: usize) {
        self.canceling.insert(at);
    }

    /// The engine would not take the entry back. If it is gone nonetheless,
    /// it went out first. An entry of a merge before this one is none of its
    /// rows.
    pub(super) fn cancel_refused(&mut self, id: OutboxId) {
        let Some(at) = self.entries.get(&id).copied() else {
            return;
        };
        self.canceling.remove(&at);
        if let Some(outcome) = self.outcomes.get_mut(at)
            && *outcome == Outcome::Unsure
        {
            *outcome = Outcome::Sent;
        }
    }

    /// Takes the outbox as it was when asked for. Events may have told of a
    /// later one since, so it speaks only for rows no event has named.
    fn fill(&mut self, items: &[OutboxItem]) {
        for (at, item) in self.take_entries(items) {
            if let Some(outcome) = self.outcomes.get_mut(at)
                && *outcome == Outcome::Pending
            {
                *outcome = Outcome::of(item);
            }
        }
    }

    /// Follows the outbox. An entry that was there and is gone was sent,
    /// unless it had failed or is being taken back: then it is unknown
    /// whether an attempt reached anyone until the engine says so.
    pub(super) fn observe(&mut self, items: &[OutboxItem]) {
        let mut entries = self.take_entries(items);
        for (at, outcome) in self.outcomes.iter_mut().enumerate() {
            *outcome = match (entries.remove(&at), &*outcome) {
                (Some(item), _) => Outcome::of(item),
                (None, Outcome::Failed(..)) => Outcome::Unsure,
                (None, Outcome::Queued(_) | Outcome::Sending(_)) => {
                    if self.canceling.contains(&at) {
                        Outcome::Unsure
                    } else {
                        Outcome::Sent
                    }
                }
                (None, Outcome::SentUnfiled(_)) => Outcome::Sent,
                (None, _) => continue,
            };
        }
    }

    /// Settles the rows never seen in the outbox once the engine answered.
    /// Rows are queued in order: when it `refused` one, those before the last
    /// one seen went out in between, and those after it were never queued.
    /// Only observations from rows in this attempt establish this boundary.
    fn settle(&mut self, refused: bool) {
        let queued = if refused {
            self.attempt
                .iter()
                .copied()
                .rev()
                .find(|at| {
                    self.outcomes
                        .get(*at)
                        .is_some_and(|value| *value != Outcome::Pending)
                })
                .map_or(0, |last| last + 1)
        } else {
            self.outcomes.len()
        };
        for (at, outcome) in self.outcomes.iter_mut().enumerate() {
            if *outcome == Outcome::Pending {
                *outcome = if at < queued {
                    Outcome::Sent
                } else {
                    Outcome::NotQueued
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use fluxmail_proto::{AccountId, Correspondent, FailureKind, MergeRow, OutboxKind, TemplateId};

    use super::*;

    fn item(compose: u64, state: OutboxState) -> OutboxItem {
        OutboxItem {
            id: OutboxId::new(compose.cast_signed()),
            compose: ComposeId(compose),
            account: AccountId::new(1),
            kind: OutboxKind::Send,
            subject: String::new(),
            to: Vec::new(),
            queued_at: 0,
            state,
            undo: None,
            scheduled: None,
            accepted: false,
            partial: false,
            invitation_reply: None,
            undelivered: Vec::new(),
        }
    }

    fn run(count: usize) -> Run {
        let row = MergeRow {
            to: Correspondent {
                name: None,
                address: "ada@example.org".to_owned(),
            },
            values: BTreeMap::new(),
        };
        let mut run = Run::new(MergeRequest {
            template: TemplateId::new(1),
            checked_attachments: Vec::new(),
            account: AccountId::new(1),
            identity: None,
            expected_sender: None,
            compose: ComposeId(0),
            rows: vec![row; count],
        });
        let rows: Vec<usize> = (0..count).collect();
        run.hand_over(&rows, ComposeId(10));
        run.follow(&rows, ComposeId(10), &[]);
        run
    }

    #[test]
    fn an_entry_from_before_the_merge_is_never_taken_for_one_of_it() {
        let mut run = run(0);
        run.outcomes = vec![Outcome::Pending; 2];
        let old = item(11, OutboxState::Queued);
        run.follow(&[0, 1], ComposeId(10), std::slice::from_ref(&old));
        run.observe(&[old]);
        run.settle(false);
        assert_eq!(run.outcomes, [Outcome::Sent, Outcome::Sent]);
        assert_eq!(run.cancelable(1), None);
    }

    #[test]
    fn only_the_rows_that_were_not_queued_are_handed_over_again() {
        let mut run = run(3);
        let mut sender = ComposeSender {
            account: AccountId::new(1),
            mailbox: 0,
            identity: fluxmail_proto::IdentityId::new(1),
            address: "ada@example.org".into(),
        };
        run.change_sender(&sender);
        run.observe(&[item(10, OutboxState::Queued)]);
        run.settle(true);
        let rows = run.unqueued();
        assert_eq!(rows, [1, 2]);
        sender.address = "work@example.org".into();
        assert!(!run.uses_sender(&sender));
        run.change_sender(&sender);
        assert!(run.uses_sender(&sender));
        let again = run.hand_over(&rows, ComposeId(50));
        assert_eq!((again.compose, again.rows.len()), (ComposeId(50), 2));
        assert_eq!(again.expected_sender.as_deref(), Some("work@example.org"));
        // The row queued before is still followed beside them.
        run.follow(&rows, ComposeId(50), &[item(10, OutboxState::Queued)]);
        run.observe(&[
            item(10, OutboxState::Working),
            item(50, OutboxState::Queued),
            item(51, OutboxState::Queued),
        ]);
        assert_eq!(
            run.outcomes,
            [
                Outcome::Sending(OutboxId::new(10)),
                Outcome::Queued(OutboxId::new(50)),
                Outcome::Queued(OutboxId::new(51)),
            ]
        );
    }

    #[test]
    fn preflight_failure_is_retryable_but_an_unreadable_outbox_is_not() {
        let mut before_command = run(2);
        before_command.finish(true, None);
        assert_eq!(before_command.unqueued(), [0, 1]);

        // An acknowledged command says the rows entered the queue, not
        // whether they were sent. A refused command can also queue a prefix.
        for refused in [false, true] {
            let mut submitted = run(2);
            submitted.finish(refused, Some(Err(&crate::store::Message::NotReady)));
            assert_eq!(submitted.outcomes, [Outcome::Unsure, Outcome::Unsure]);
            assert!(submitted.unqueued().is_empty());
            assert!(!submitted.settled());
            submitted.observe(&[item(10, OutboxState::Queued)]);
            assert_eq!(submitted.cancelable(0), Some(OutboxId::new(10)));
            assert_eq!(submitted.cancelable(1), None);
            submitted.cancel(0);
            submitted.observe(&[]);
            submitted.canceled(OutboxId::new(10));
            assert_eq!(submitted.outcomes, [Outcome::Canceled, Outcome::Unsure]);
            assert!(submitted.unqueued().is_empty());
            assert!(!submitted.settled());
            submitted.observe(&[item(11, OutboxState::Working)]);
            submitted.sent(OutboxId::new(11));
            assert_eq!(submitted.outcomes, [Outcome::Canceled, Outcome::Sent]);
            assert!(submitted.settled());
        }
    }

    #[test]
    fn losing_the_outbox_read_preserves_observed_and_intentionally_skipped_rows() {
        let mut run = run(5);
        run.finish(true, Some(Ok(&[item(10, OutboxState::Queued)])));
        assert_eq!(run.unqueued(), [1, 2, 3, 4]);
        run.hand_over(&[1, 2, 4], ComposeId(30));
        run.follow(&[1, 2, 4], ComposeId(30), &[item(10, OutboxState::Queued)]);
        run.observe(&[
            item(10, OutboxState::Working),
            item(30, OutboxState::Queued),
        ]);
        run.finish(true, Some(Err(&crate::store::Message::NotReady)));
        assert_eq!(
            run.outcomes,
            [
                Outcome::Sending(OutboxId::new(10)),
                Outcome::Queued(OutboxId::new(30)),
                Outcome::Unsure,
                Outcome::NotQueued,
                Outcome::Unsure,
            ]
        );
        assert_eq!(run.unqueued(), [3]);
    }

    #[test]
    fn skipped_and_previously_queued_rows_cannot_mark_a_refused_retry_as_sent() {
        let mut run = run(5);
        run.settle(true);
        run.hand_over(&[0, 2, 4], ComposeId(20));
        run.follow(&[0, 2, 4], ComposeId(20), &[]);
        run.observe(&[item(21, OutboxState::Queued)]);
        run.settle(true);
        assert_eq!(run.unqueued(), [1, 3, 4]);

        // A new refusal before row 1 must not be hidden by the queued row
        // 2 from last time, nor by row 4 held back after the latest review.
        run.hand_over(&[1, 3], ComposeId(30));
        run.follow(&[1, 3], ComposeId(30), &[item(21, OutboxState::Queued)]);
        run.observe(&[item(21, OutboxState::Queued)]);
        run.settle(true);
        assert_eq!(run.unqueued(), [1, 3, 4]);
        assert_eq!(run.cancelable(2), Some(OutboxId::new(21)));
    }

    #[test]
    fn a_refused_row_leaves_the_rows_after_it_unqueued() {
        let mut run = run(4);
        // Row 0 was sent before the outbox was read, row 1 still waits.
        run.observe(&[item(11, OutboxState::Queued), item(99, OutboxState::Queued)]);
        run.settle(true);
        assert_eq!(
            run.outcomes,
            [
                Outcome::Sent,
                Outcome::Queued(OutboxId::new(11)),
                Outcome::NotQueued,
                Outcome::NotQueued,
            ]
        );
    }

    #[test]
    fn leaving_the_outbox_means_sent_unless_it_failed_or_is_taken_back() {
        let mut run = run(3);
        let failed = OutboxState::Failed(Failure {
            kind: FailureKind::Unavailable,
            message: "offline".to_owned(),
            status: None,
        });
        run.observe(&[
            item(10, OutboxState::Working),
            item(11, OutboxState::Queued),
            item(12, failed),
        ]);
        run.cancel(1);
        run.observe(&[]);
        assert_eq!(
            run.outcomes,
            [Outcome::Sent, Outcome::Unsure, Outcome::Unsure]
        );
        // The engine refused after all: it had gone out.
        run.cancel_refused(OutboxId::new(11));
        assert_eq!(run.outcomes[1], Outcome::Sent);
        // The failed one was sent again from the outbox.
        run.sent(OutboxId::new(12));
        assert_eq!(run.outcomes[2], Outcome::Sent);
    }

    #[test]
    fn only_what_the_engine_took_back_reads_as_canceled() {
        let mut run = run(2);
        run.observe(&[item(10, OutboxState::Queued), item(11, OutboxState::Queued)]);
        run.cancel(0);
        run.cancel(1);
        run.observe(&[]);
        run.canceled(OutboxId::new(10));
        // An entry of somebody else's is none of its rows.
        run.canceled(OutboxId::new(99));
        assert_eq!(run.outcomes, [Outcome::Canceled, Outcome::Unsure]);
    }

    #[test]
    fn a_message_the_server_took_is_sent_and_cannot_be_canceled() {
        let failure = Failure {
            kind: FailureKind::Unavailable,
            message: "offline".to_owned(),
            status: None,
        };
        let taken = |compose, state| OutboxItem {
            accepted: true,
            ..item(compose, state)
        };
        let mut run = run(2);
        run.observe(&[
            taken(10, OutboxState::Failed(failure.clone())),
            taken(11, OutboxState::Queued),
        ]);
        assert_eq!(run.outcomes, [Outcome::SentUnfiled(failure), Outcome::Sent]);
        assert_eq!((run.cancelable(0), run.cancelable(1)), (None, None));
        run.observe(&[]);
        assert_eq!(run.outcomes, [Outcome::Sent, Outcome::Sent]);
    }

    #[test]
    fn an_outbox_read_earlier_does_not_undo_what_events_told_since() {
        let mut run = run(3);
        run.observe(&[item(10, OutboxState::Queued), item(11, OutboxState::Queued)]);
        run.cancel(0);
        assert_eq!(run.cancelable(0), None);
        run.observe(&[item(11, OutboxState::Queued)]);
        run.canceled(OutboxId::new(10));
        run.fill(&[
            item(10, OutboxState::Queued),
            item(11, OutboxState::Working),
            item(12, OutboxState::Queued),
        ]);
        assert_eq!(
            run.outcomes,
            [
                Outcome::Canceled,
                Outcome::Queued(OutboxId::new(11)),
                Outcome::Queued(OutboxId::new(12)),
            ]
        );
    }

    #[test]
    fn an_event_from_before_a_cancel_never_makes_it_read_as_sent() {
        let mut run = run(1);
        run.observe(&[item(10, OutboxState::Queued)]);
        run.cancel(0);
        // Told before the entry was taken back, heard after.
        run.observe(&[item(10, OutboxState::Working)]);
        run.observe(&[]);
        assert_eq!(run.outcomes, [Outcome::Unsure]);
        run.canceled(OutboxId::new(10));
        assert_eq!(run.outcomes, [Outcome::Canceled]);
    }
}
