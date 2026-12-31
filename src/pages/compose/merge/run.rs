//! A merge that was handed to the engine, followed through the outbox.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{
    AccountId, ComposeId, Failure, MergeRequest, OutboxId, OutboxItem, OutboxKind, OutboxState,
};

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

/// The receipt is the only link between a row and an outbox id. During
/// submission we may already hear the worker finish, so retain its evidence
/// temporarily until the receipt identifies which entries are ours.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Attempt {
    first: ComposeId,
    rows: Vec<usize>,
    existing: HashSet<OutboxId>,
    observed: HashMap<OutboxId, (ComposeId, Outcome)>,
    terminal: HashMap<OutboxId, Outcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    account: AccountId,
    compose: ComposeId,
    at: usize,
}

/// A merge that was handed to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Run {
    request: Rc<MergeRequest>,
    mailbox: u64,
    pub(super) outcomes: Vec<Outcome>,
    attempt: Option<Attempt>,
    entries: HashMap<OutboxId, Entry>,
    canceling: HashSet<usize>,
}

impl Run {
    pub(super) fn new(request: MergeRequest, mailbox: u64) -> Self {
        Self {
            outcomes: vec![Outcome::NotQueued; request.rows.len()],
            mailbox,
            attempt: None,
            request: Rc::new(request),
            entries: HashMap::new(),
            canceling: HashSet::new(),
        }
    }

    pub(super) fn address(&self, at: usize) -> Option<&str> {
        Some(&self.request.rows.get(at)?.to.address)
    }

    pub(super) fn uses_sender(&self, sender: &ComposeSender) -> bool {
        self.mailbox == sender.mailbox
            && self.request.account == sender.account
            && self.request.identity == Some(sender.identity)
            && self.request.expected_sender.as_deref() == Some(sender.address.as_str())
    }

    /// Only rows not yet queued will use this choice.
    pub(super) fn change_sender(&mut self, sender: &ComposeSender) {
        self.mailbox = sender.mailbox;
        let request = Rc::make_mut(&mut self.request);
        request.account = sender.account;
        request.identity = Some(sender.identity);
        request.expected_sender = Some(sender.address.to_string());
    }

    /// Whether every row has a value for each of `names`. The table was
    /// matched to the placeholders the template had then.
    pub(super) fn fills(&self, names: &BTreeSet<String>) -> bool {
        self.request
            .rows
            .iter()
            .all(|row| names.iter().all(|name| row.values.contains_key(name)))
    }

    /// The rows the merge stopped before.
    pub(super) fn unqueued(&self) -> Vec<usize> {
        self.outcomes
            .iter()
            .enumerate()
            .filter_map(|(at, outcome)| (*outcome == Outcome::NotQueued).then_some(at))
            .collect()
    }

    /// Do not silently start over if a delivery could not be verified.
    pub(super) fn settled(&self) -> bool {
        self.outcomes.iter().all(|outcome| {
            matches!(
                outcome,
                Outcome::Sent | Outcome::SentUnfiled(_) | Outcome::Canceled
            )
        })
    }

    /// The request that hands over `rows` alone, numbered from `first`.
    pub(super) fn hand_over(&mut self, rows: &[usize], first: ComposeId) -> MergeRequest {
        self.attempt = Some(Attempt {
            first,
            rows: rows.to_vec(),
            existing: HashSet::new(),
            observed: HashMap::new(),
            terminal: HashMap::new(),
        });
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

    pub(super) fn follow(&mut self, outbox: &[OutboxItem]) {
        if let Some(attempt) = &mut self.attempt {
            attempt.existing.extend(outbox.iter().map(|item| item.id));
        }
    }

    /// A missing result, unlike an explicit refusal before the first row,
    /// never makes an unseen message safe to retry. The receipt is ordered
    /// by this attempt's (possibly sparse) row list, not the original table.
    pub(super) fn finish(
        &mut self,
        first: ComposeId,
        queued: Option<&[OutboxId]>,
        outbox: Option<&[OutboxItem]>,
    ) {
        if self
            .attempt
            .as_ref()
            .is_none_or(|attempt| attempt.first != first)
        {
            return;
        }
        let Some(mut attempt) = self.attempt.take() else {
            return;
        };
        let queued = queued.filter(|ids| {
            let mut seen = HashSet::new();
            ids.len() <= attempt.rows.len()
                && ids.iter().all(|id| {
                    id.get() > 0
                        && !attempt.existing.contains(id)
                        && !self.entries.contains_key(id)
                        && seen.insert(*id)
                })
        });
        for (offset, &at) in attempt.rows.iter().enumerate() {
            let Some(outcome) = self.outcomes.get_mut(at) else {
                continue;
            };
            let Some(ids) = queued else {
                *outcome = Outcome::Unsure;
                continue;
            };
            let Some(&id) = ids.get(offset) else {
                *outcome = Outcome::NotQueued;
                continue;
            };
            let compose = ComposeId(
                first
                    .0
                    .saturating_add(u64::try_from(offset).unwrap_or(u64::MAX)),
            );
            self.entries.insert(
                id,
                Entry {
                    account: self.request.account,
                    compose,
                    at,
                },
            );
            *outcome = attempt
                .terminal
                .remove(&id)
                .or_else(|| {
                    attempt
                        .observed
                        .remove(&id)
                        .and_then(|(known, state)| (compose == known).then_some(state))
                })
                .unwrap_or(Outcome::Pending);
        }
        if let Some(items) = outbox {
            self.fill(items);
        }
        for at in attempt.rows {
            if let Some(outcome) = self.outcomes.get_mut(at)
                && *outcome == Outcome::Pending
            {
                *outcome = Outcome::Unsure;
            }
        }
    }

    /// Before a receipt arrives no entry is actionable. In particular another
    /// sender or another process may have chosen the same compose id.
    fn row(&self, item: &OutboxItem) -> Option<usize> {
        let entry = self.entries.get(&item.id)?;
        (item.account == entry.account
            && item.compose == entry.compose
            && item.kind == OutboxKind::Send)
            .then_some(entry.at)
    }

    fn take_entries<'a>(&self, items: &'a [OutboxItem]) -> HashMap<usize, &'a OutboxItem> {
        items
            .iter()
            .filter_map(|item| Some((self.row(item)?, item)))
            .collect()
    }

    fn settle_entry(&mut self, account: AccountId, id: OutboxId, outcome: Outcome) {
        if let Some(entry) = self.entries.get(&id) {
            if entry.account == account
                && let Some(known) = self.outcomes.get_mut(entry.at)
            {
                *known = outcome;
            }
        } else if let Some(attempt) = &mut self.attempt
            && account == self.request.account
            && !attempt.existing.contains(&id)
            && attempt.terminal.len() < super::MAX_ROWS
        {
            attempt.terminal.insert(id, outcome);
        }
    }

    pub(super) fn sent(&mut self, account: AccountId, id: OutboxId) {
        self.settle_entry(account, id, Outcome::Sent);
    }

    pub(super) fn canceled(&mut self, account: AccountId, id: OutboxId) {
        self.settle_entry(account, id, Outcome::Canceled);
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
        let Some(at) = self.entries.get(&id).map(|entry| entry.at) else {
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

    /// An entry can be claimed before we get its receipt. Keep only possible
    /// candidates until the receipt confirms the exact id.
    fn observe_candidate(&mut self, item: &OutboxItem) {
        if let Some(attempt) = &mut self.attempt
            && item.account == self.request.account
            && item.kind == OutboxKind::Send
            && !attempt.existing.contains(&item.id)
            && item
                .compose
                .0
                .checked_sub(attempt.first.0)
                .and_then(|offset| usize::try_from(offset).ok())
                .is_some_and(|offset| offset < attempt.rows.len())
            && (attempt.observed.len() < super::MAX_ROWS || attempt.observed.contains_key(&item.id))
        {
            attempt
                .observed
                .insert(item.id, (item.compose, Outcome::of(item)));
        }
    }

    pub(super) fn upsert(&mut self, item: &OutboxItem) {
        if let Some(at) = self.row(item)
            && let Some(outcome) = self.outcomes.get_mut(at)
        {
            *outcome = Outcome::of(item);
        } else {
            self.observe_candidate(item);
        }
    }

    /// A removal alone cannot distinguish a delivery from a cancellation.
    pub(super) fn removed(&mut self, id: OutboxId) {
        if let Some(attempt) = &mut self.attempt {
            attempt.observed.remove(&id);
        }
        if let Some(entry) = self.entries.get(&id)
            && let Some(outcome) = self.outcomes.get_mut(entry.at)
        {
            *outcome = match outcome {
                Outcome::SentUnfiled(_) => Outcome::Sent,
                Outcome::Sending(_) | Outcome::Queued(_) | Outcome::Failed(..) => Outcome::Unsure,
                _ => return,
            };
        }
    }

    /// Follows the outbox. An entry that was there and is gone was sent,
    /// unless it had failed or is being taken back: then it is unknown
    /// whether an attempt reached anyone until the engine says so.
    pub(super) fn observe(&mut self, items: &[OutboxItem]) {
        if let Some(attempt) = &mut self.attempt {
            attempt.observed.clear();
            for item in items {
                self.observe_candidate(item);
            }
        }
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
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use fluxmail_proto::{Correspondent, FailureKind, MergeRow, TemplateId};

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
        let mut run = Run::new(
            MergeRequest {
                template: TemplateId::new(1),
                checked_attachments: Vec::new(),
                account: AccountId::new(1),
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                compose: ComposeId(0),
                rows: vec![row; count],
            },
            0,
        );
        let rows: Vec<usize> = (0..count).collect();
        run.hand_over(&rows, ComposeId(10));
        run.follow(&[]);
        run
    }

    #[test]
    fn individual_changes_preserve_other_rows_before_and_after_the_receipt() {
        let mut run = run(3);
        let [a, b, c] = [10, 11, 12].map(OutboxId::new);
        run.observe(&[item(10, OutboxState::Queued), item(11, OutboxState::Queued)]);
        run.upsert(&item(11, OutboxState::Working));
        run.upsert(&item(12, OutboxState::Working));
        run.removed(c);
        run.sent(AccountId::new(1), c);
        run.finish(ComposeId(10), Some(&[a, b, c]), None);
        assert_eq!(
            run.outcomes,
            [Outcome::Queued(a), Outcome::Sending(b), Outcome::Sent]
        );

        let mut other = item(10, OutboxState::Working);
        other.account = AccountId::new(2);
        run.upsert(&other);
        assert_eq!(run.cancelable(0), Some(a));
        run.upsert(&item(
            11,
            OutboxState::Failed(Failure::new(FailureKind::Conflict, "refused")),
        ));
        assert_eq!(run.cancelable(1), Some(b));
        run.removed(b);
        assert_eq!(
            run.outcomes,
            [Outcome::Queued(a), Outcome::Unsure, Outcome::Sent]
        );
        run.canceled(AccountId::new(1), b);
        assert_eq!(
            run.outcomes,
            [Outcome::Queued(a), Outcome::Canceled, Outcome::Sent]
        );
    }

    #[test]
    fn an_entry_from_before_the_merge_is_never_taken_for_one_of_it() {
        let mut run = run(2);
        let old = item(11, OutboxState::Queued);
        run.follow(std::slice::from_ref(&old));
        run.observe(&[old]);
        run.sent(AccountId::new(1), OutboxId::new(40));
        run.sent(AccountId::new(1), OutboxId::new(41));
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(40), OutboxId::new(41)]),
            Some(&[]),
        );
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
        run.finish(ComposeId(10), Some(&[OutboxId::new(10)]), Some(&[]));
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
        run.follow(&[item(10, OutboxState::Queued)]);
        run.observe(&[
            item(10, OutboxState::Working),
            item(50, OutboxState::Queued),
            item(51, OutboxState::Queued),
        ]);
        run.finish(
            ComposeId(50),
            Some(&[OutboxId::new(50), OutboxId::new(51)]),
            None,
        );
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
        before_command.finish(ComposeId(10), Some(&[]), None);
        assert_eq!(before_command.unqueued(), [0, 1]);

        // An acknowledged command says the rows entered the queue, not
        // whether they were sent. A refused command can also queue a prefix.
        for snapshot in [None, Some(&[][..])] {
            let mut submitted = run(2);
            submitted.finish(
                ComposeId(10),
                Some(&[OutboxId::new(10), OutboxId::new(11)]),
                snapshot,
            );
            assert_eq!(submitted.outcomes, [Outcome::Unsure, Outcome::Unsure]);
            assert!(submitted.unqueued().is_empty());
            assert!(!submitted.settled());
            submitted.observe(&[item(10, OutboxState::Queued)]);
            assert_eq!(submitted.cancelable(0), Some(OutboxId::new(10)));
            assert_eq!(submitted.cancelable(1), None);
            submitted.cancel(0);
            submitted.observe(&[]);
            submitted.canceled(AccountId::new(1), OutboxId::new(10));
            assert_eq!(submitted.outcomes, [Outcome::Canceled, Outcome::Unsure]);
            assert!(submitted.unqueued().is_empty());
            assert!(!submitted.settled());
            submitted.observe(&[item(11, OutboxState::Working)]);
            submitted.sent(AccountId::new(1), OutboxId::new(11));
            assert_eq!(submitted.outcomes, [Outcome::Canceled, Outcome::Sent]);
            assert!(submitted.settled());
        }
    }

    #[test]
    fn losing_the_outbox_read_preserves_observed_and_intentionally_skipped_rows() {
        let mut run = run(5);
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10)]),
            Some(&[item(10, OutboxState::Queued)]),
        );
        assert_eq!(run.unqueued(), [1, 2, 3, 4]);
        run.hand_over(&[1, 2, 4], ComposeId(30));
        run.follow(&[item(10, OutboxState::Queued)]);
        run.observe(&[
            item(10, OutboxState::Working),
            item(30, OutboxState::Queued),
        ]);
        run.finish(
            ComposeId(30),
            Some(&[OutboxId::new(30), OutboxId::new(31), OutboxId::new(32)]),
            None,
        );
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
        run.finish(ComposeId(10), Some(&[]), Some(&[]));
        run.hand_over(&[0, 2, 4], ComposeId(20));
        run.follow(&[]);
        run.observe(&[item(21, OutboxState::Queued)]);
        run.finish(
            ComposeId(20),
            Some(&[OutboxId::new(20), OutboxId::new(21)]),
            Some(&[]),
        );
        assert_eq!(run.unqueued(), [1, 3, 4]);

        // A new refusal before row 1 must not be hidden by the queued row
        // 2 from last time, nor by row 4 held back after the latest review.
        run.hand_over(&[1, 3], ComposeId(30));
        run.follow(&[item(21, OutboxState::Queued)]);
        run.observe(&[item(21, OutboxState::Queued)]);
        run.finish(ComposeId(30), Some(&[]), Some(&[]));
        assert_eq!(run.unqueued(), [1, 3, 4]);
        assert_eq!(run.cancelable(2), Some(OutboxId::new(21)));
    }

    #[test]
    fn a_refused_row_leaves_the_rows_after_it_unqueued() {
        let mut run = run(4);
        // Row 0 was sent before the outbox was read, row 1 still waits.
        run.observe(&[item(11, OutboxState::Queued), item(99, OutboxState::Queued)]);
        run.sent(AccountId::new(1), OutboxId::new(10));
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10), OutboxId::new(11)]),
            Some(&[]),
        );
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
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10), OutboxId::new(11), OutboxId::new(12)]),
            None,
        );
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
        run.sent(AccountId::new(1), OutboxId::new(12));
        assert_eq!(run.outcomes[2], Outcome::Sent);
    }

    #[test]
    fn only_what_the_engine_took_back_reads_as_canceled() {
        let mut run = run(2);
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10), OutboxId::new(11)]),
            None,
        );
        run.observe(&[item(10, OutboxState::Queued), item(11, OutboxState::Queued)]);
        run.cancel(0);
        run.cancel(1);
        run.observe(&[]);
        run.canceled(AccountId::new(1), OutboxId::new(10));
        // An entry of somebody else's is none of its rows.
        run.canceled(AccountId::new(1), OutboxId::new(99));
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
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10), OutboxId::new(11)]),
            None,
        );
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
        // No cancellation from this page before its receipt establishes
        // ownership. Another window already took that message back.
        assert_eq!(run.cancelable(0), None);
        run.observe(&[item(11, OutboxState::Queued)]);
        run.canceled(AccountId::new(1), OutboxId::new(10));
        run.finish(
            ComposeId(10),
            Some(&[OutboxId::new(10), OutboxId::new(11), OutboxId::new(12)]),
            Some(&[
                item(10, OutboxState::Queued),
                item(11, OutboxState::Working),
                item(12, OutboxState::Queued),
            ]),
        );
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
    fn merge_receipt_alone_releases_a_suffix_after_a_partial_delivery_and_cancellation() {
        let mut run = run(4);
        let delivered = OutboxId::new(42);
        let canceled = OutboxId::new(51);
        let account = AccountId::new(1);
        // Both rows already left the outbox. The canceled event is early
        // and the delivery event comes after even the successful readback.
        run.canceled(account, canceled);
        run.finish(ComposeId(10), Some(&[delivered, canceled]), Some(&[]));
        assert_eq!(run.unqueued(), [2, 3]);
        run.finish(ComposeId(10), Some(&[]), Some(&[]));
        assert_eq!(run.unqueued(), [2, 3]);
        assert_eq!(
            run.outcomes,
            [
                Outcome::Unsure,
                Outcome::Canceled,
                Outcome::NotQueued,
                Outcome::NotQueued
            ]
        );
        let retry = run.hand_over(&[3], ComposeId(20));
        assert_eq!(retry.rows.len(), 1);
        run.sent(account, delivered);
        // A duplicate from the old attempt must not finish this one.
        run.finish(ComposeId(10), Some(&[]), Some(&[]));
        run.finish(ComposeId(20), Some(&[OutboxId::new(72)]), None);
        assert_eq!(
            run.outcomes,
            [
                Outcome::Sent,
                Outcome::Canceled,
                Outcome::NotQueued,
                Outcome::Unsure
            ]
        );
        assert_eq!(run.unqueued(), [2]);
    }

    #[test]
    fn missing_or_impossible_merge_receipts_do_not_prove_an_empty_queue() {
        let old = item(44, OutboxState::Queued);
        for ids in [None, Some(vec![old.id]), Some(vec![OutboxId::new(8); 2])] {
            let mut run = run(2);
            run.follow(std::slice::from_ref(&old));
            run.finish(ComposeId(10), ids.as_deref(), Some(&[]));
            assert!(run.unqueued().is_empty());
            assert_eq!(run.outcomes, [Outcome::Unsure, Outcome::Unsure]);
            assert!(!run.settled());
        }
    }

    #[test]
    fn same_compose_id_cannot_give_a_merge_control_of_another_message() {
        let mut run = run(2);
        let ours = item(10, OutboxState::Queued);
        let foreign = OutboxItem {
            account: AccountId::new(2),
            id: OutboxId::new(77),
            ..ours.clone()
        };
        let draft = OutboxItem {
            kind: OutboxKind::SaveDraft,
            ..ours.clone()
        };
        run.observe(&[foreign.clone(), draft.clone()]);
        run.canceled(foreign.account, ours.id);
        run.finish(
            ComposeId(10),
            Some(&[ours.id]),
            Some(&[foreign.clone(), draft]),
        );
        assert_eq!(run.outcomes, [Outcome::Unsure, Outcome::NotQueued]);
        assert_eq!(run.cancelable(0), None);
        run.observe(&[ours.clone(), foreign.clone()]);
        assert_eq!(run.cancelable(0), Some(ours.id));
        run.canceled(foreign.account, ours.id);
        run.sent(ours.account, foreign.id);
        assert_eq!(run.cancelable(0), Some(ours.id));
    }

    #[test]
    fn the_same_sending_address_after_a_mailbox_switch_needs_fresh_review() {
        let mut run = run(1);
        let mut sender = ComposeSender {
            account: AccountId::new(1),
            identity: fluxmail_proto::IdentityId::new(1),
            address: "ada@example.org".into(),
            mailbox: 1,
        };
        run.change_sender(&sender);
        assert!(run.uses_sender(&sender));
        sender.mailbox = 3;
        assert!(!run.uses_sender(&sender));
    }

    #[test]
    fn an_event_from_before_a_cancel_never_makes_it_read_as_sent() {
        let mut run = run(1);
        run.finish(ComposeId(10), Some(&[OutboxId::new(10)]), None);
        run.observe(&[item(10, OutboxState::Queued)]);
        run.cancel(0);
        // Told before the entry was taken back, heard after.
        run.observe(&[item(10, OutboxState::Working)]);
        run.observe(&[]);
        assert_eq!(run.outcomes, [Outcome::Unsure]);
        run.canceled(AccountId::new(1), OutboxId::new(10));
        assert_eq!(run.outcomes, [Outcome::Canceled]);
    }
}
