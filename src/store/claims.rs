//! Device-only reimbursement register. Each batch is opt-in and tied to
//! the reviewed mailbox. No body, blind recipient, private note or copy
//! of an attachment is written to preferences.
mod history;

use fluxmail_proto::{
    AccountId, ComposeId, Draft, Event, Expense, ExpenseStatus, FailureKind, MessageId, OutboxId,
    OutboxItem, OutboxKind, OutboxState,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use super::{ComposeSender, Message, Store, mailbox_scope::MailboxKey};

const FAILURE: Message = Message::Label("finance.history.error");
const CHANGED: Message = Message::Label("finance.history.changed");

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Payment {
    pub amount: u64,
    pub date: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Line {
    pub message: MessageId,
    pub date: i64,
    pub receipt: Expense,
    pub invoice_count: usize,
    pub returned: bool,
    pub payments: Vec<Payment>,
}

impl Line {
    pub fn paid(&self) -> u64 {
        self.payments
            .iter()
            .fold(0_u64, |sum, p| sum.saturating_add(p.amount))
    }
    pub fn outstanding(&self) -> u64 {
        self.receipt
            .hundredths
            .unwrap_or_default()
            .saturating_sub(self.paid())
    }
    pub fn completed(&self) -> bool {
        // Earlier versions accepted zero-value receipts. A cleared
        // balance on those needs no invented payment or supplement.
        self.receipt.hundredths == Some(0) || !self.payments.is_empty() && self.outstanding() == 0
    }
    pub fn needs_supplement(&self) -> bool {
        self.returned && !self.completed()
    }
    pub fn pay(&mut self, amount: u64, date: i64) -> Result<(), Message> {
        if amount == 0 || amount > self.outstanding() || self.payments.len() >= 100 {
            return Err(Message::Label("finance.history.invalid"));
        }
        self.payments.push(Payment { amount, date });
        if self.completed() {
            self.returned = false;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Stage {
    Queued,
    Accepted,
    Partial,
    Unconfirmed,
    Failed,
    Returned,
    Sent,
    Canceled,
}
impl Stage {
    fn active(self) -> bool {
        !matches!(self, Self::Sent | Self::Canceled | Self::Returned)
    }
    fn of(item: &OutboxItem) -> Self {
        if item.partial {
            Self::Partial
        } else if item.accepted {
            Self::Accepted
        } else if item.state == OutboxState::Returned {
            Self::Returned
        } else if let OutboxState::Failed(failure) = &item.state {
            if failure.kind == FailureKind::Unconfirmed {
                Self::Unconfirmed
            } else {
                Self::Failed
            }
        } else {
            Self::Queued
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Delivery {
    pub outbox: OutboxId,
    pub queued: i64,
    pub from: String,
    pub subject: String,
    pub files: Vec<String>,
    pub stage: Stage,
    pub supplement: bool,
    /// Position in the immutable original receipt list. A supplement
    /// records exactly which lines it was prepared for.
    pub invoices: Vec<usize>,
    signature: Vec<u8>,
}

/// A ComposeId is session-local. Outbox IDs can also be reused after
/// restoring a different database. Only resume an exact queued item.
fn signature(item: &OutboxItem) -> Vec<u8> {
    let mut digest = Sha256::new();
    digest.update(item.compose.0.to_be_bytes());
    digest.update(item.queued_at.to_be_bytes());
    digest.update(item.subject.as_bytes());
    for recipient in &item.to {
        digest.update([0]);
        digest.update(recipient.address.as_bytes());
    }
    digest.finalize().to_vec()
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Batch {
    pub id: String,
    pub account: AccountId,
    scope: MailboxKey,
    pub created: i64,
    pub lines: Vec<Line>,
    pub deliveries: Vec<Delivery>,
}

impl Batch {
    pub fn track(&self, supplement: bool) -> Tracking {
        Tracking {
            id: self.id.clone(),
            supplement,
            invoices: self
                .lines
                .iter()
                .enumerate()
                .filter_map(|(i, line)| (!supplement || line.needs_supplement()).then_some(i))
                .collect(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Tracking {
    id: String,
    supplement: bool,
    invoices: Vec<usize>,
}

struct Attempt {
    track: Tracking,
    sender: ComposeSender,
    subject: String,
    names: Vec<String>,
    existing: HashSet<OutboxId>,
}

struct Verified {
    batch: String,
    signature: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Monitor {
    attempts: HashMap<ComposeId, Attempt>,
    // Only items verified during this app session may receive a
    // terminal event. An absent queue row is never proof of sending.
    verified: HashMap<(AccountId, OutboxId), Verified>,
}

/// Keep the committed book as the comparison point for partial writes.
/// An unsaved delivery update is still needed to match later events. It
/// shares untouched batches with the committed book.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Register {
    saved: OnceCell<Option<Book>>,
    pending: Option<Book>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Book {
    batches: Vec<Rc<Batch>>,
    files: Rc<HashMap<String, history::Part>>,
}

impl Book {
    fn current(register: &Register) -> Option<&Self> {
        register
            .pending
            .as_ref()
            .or_else(|| register.saved.get_or_init(Self::load).as_ref())
    }

    /// User edits take effect only after the device accepts them.
    fn save(self, store: Store) -> Result<(), Message> {
        self.try_save(store).map_err(|(issue, _)| issue)
    }

    fn try_save(mut self, store: Store) -> Result<(), (Message, Self)> {
        let result = store.claims.with_untracked(|register| {
            let old = register
                .saved
                .get_or_init(Self::load)
                .as_ref()
                .ok_or(FAILURE)?;
            self.persist(old)
                .map(|files| (files, register.pending.is_some()))
        });
        let (files, recovered) = match result {
            Ok(saved) => saved,
            Err(issue) => return Err((issue, self)),
        };
        self.files = Rc::new(files);
        store.claims.set(Register {
            saved: OnceCell::from(Some(self)),
            pending: None,
        });
        if recovered {
            store.notifications.clear_claim_history_error();
        }
        Ok(())
    }

    fn record(
        book: &mut Cow<'_, Self>,
        item: &OutboxItem,
        scope: &MailboxKey,
        watch: &mut Monitor,
        epoch: u64,
    ) {
        let key = (item.account, item.id);
        // A different row, including a saved draft, can reuse an outbox id.
        // Revoke the prior association before considering this snapshot.
        watch.verified.remove(&key);
        if item.kind != OutboxKind::Send {
            return;
        }
        let signature = signature(item);
        let stage = Stage::of(item);
        let attempt = watch.attempts.get(&item.compose).filter(|a| {
            a.sender.account == item.account
                && a.sender.mailbox == epoch
                && !a.existing.contains(&item.id)
                && a.subject == item.subject
        });
        if let Some(attempt) = attempt
            && let Some(batch) = book.to_mut().batches.iter_mut().find(|b| {
                b.id == attempt.track.id && &b.scope == scope && b.account == item.account
            })
        {
            let batch = Rc::make_mut(batch);
            batch.deliveries.push(Delivery {
                outbox: item.id,
                queued: item.queued_at,
                from: attempt.sender.address.to_string(),
                subject: item.subject.clone(),
                files: attempt.names.clone(),
                stage,
                supplement: attempt.track.supplement,
                invoices: attempt.track.invoices.clone(),
                signature: signature.clone(),
            });
            if stage.active() {
                watch.verified.insert(
                    key,
                    Verified {
                        batch: batch.id.clone(),
                        signature,
                    },
                );
            }
            watch.attempts.remove(&item.compose);
            return;
        }
        for (i, batch) in book
            .batches
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, b)| b.account == item.account && &b.scope == scope)
        {
            let Some((j, row)) =
                batch.deliveries.iter().enumerate().rev().find(|(_, d)| {
                    d.outbox == item.id && d.stage.active() && d.signature == signature
                })
            else {
                continue;
            };
            if stage.active() {
                watch.verified.insert(
                    key,
                    Verified {
                        batch: batch.id.clone(),
                        signature,
                    },
                );
            }
            // A later attempt for the same queue row cannot prove that
            // the first attempt was refused. Keep the warning until a
            // positive acknowledgement or an explicit terminal event.
            if row.stage == Stage::Unconfirmed && matches!(stage, Stage::Queued | Stage::Failed) {
                return;
            }
            if stage != row.stage
                && let Some(line) = book
                    .to_mut()
                    .batches
                    .get_mut(i)
                    .and_then(|batch| Rc::make_mut(batch).deliveries.get_mut(j))
            {
                line.stage = stage;
            }
            return;
        }
    }
}

impl Store {
    fn claim_book(self) -> Option<Book> {
        self.claims
            .with_untracked(|entry| Book::current(entry).cloned())
    }

    pub(crate) fn claim_batches(self, account: AccountId) -> Result<Vec<Rc<Batch>>, Message> {
        let scope = self.task_scope(account).ok_or(CHANGED)?;
        self.claims.with(|book| {
            let book = Book::current(book).ok_or(FAILURE)?;
            Ok(book
                .batches
                .iter()
                .rev()
                .filter(|b| b.account == account && b.scope == scope)
                .cloned()
                .collect())
        })
    }

    pub(crate) fn create_claim(
        self,
        account: AccountId,
        created: i64,
        lines: Vec<Line>,
    ) -> Result<Tracking, Message> {
        let scope = self.task_scope(account).ok_or(CHANGED)?;
        if lines.is_empty()
            || lines.iter().any(|line| {
                !line.receipt.note.is_empty()
                    || !line.receipt.additional.is_empty()
                    || line.receipt.status != ExpenseStatus::Pending
                    || line.receipt.hundredths.is_none_or(|amount| amount == 0)
            })
        {
            return Err(CHANGED);
        }
        let mut book = self.claim_book().ok_or(FAILURE)?;
        let batch = Batch {
            id: uuid::Uuid::new_v4().to_string(),
            account,
            scope,
            created,
            lines,
            deliveries: Vec::new(),
        };
        let track = batch.track(false);
        book.batches.push(Rc::new(batch));
        book.save(self)?;
        Ok(track)
    }

    pub(crate) fn revise_claim(
        self,
        prior: &Batch,
        change: impl FnOnce(&mut Vec<Line>) -> Result<(), Message>,
    ) -> Result<(), Message> {
        let mut book = self.claim_book().ok_or(FAILURE)?;
        if self.task_scope(prior.account).as_ref() != Some(&prior.scope) {
            return Err(CHANGED);
        }
        let latest = book
            .batches
            .iter_mut()
            .find(|b| b.id == prior.id && b.scope == prior.scope && b.lines == prior.lines)
            .ok_or(CHANGED)?;
        change(&mut Rc::make_mut(latest).lines)?;
        book.save(self)
    }

    pub(crate) fn remove_claim(self, prior: &Batch) -> Result<(), Message> {
        let mut book = self.claim_book().ok_or(FAILURE)?;
        if self.task_scope(prior.account).as_ref() != Some(&prior.scope) {
            return Err(CHANGED);
        }
        let Some(index) = book.batches.iter().position(|b| b.as_ref() == prior) else {
            return Err(CHANGED);
        };
        book.batches.remove(index);
        book.save(self)?;
        self.claim_monitor.with(|watch| {
            watch.verified.retain(|_, item| item.batch != prior.id);
            watch
                .attempts
                .retain(|_, attempt| attempt.track.id != prior.id);
        });
        Ok(())
    }

    pub(crate) fn start_claim_delivery(
        self,
        track: Tracking,
        draft: &Draft,
        sender: &ComposeSender,
    ) {
        if !self.sender_current(sender) || draft.account != sender.account {
            return;
        }
        let existing = self
            .outbox
            .with_untracked(|rows| rows.iter().map(|r| r.id).collect());
        self.claim_monitor.with(|watch| {
            watch.attempts.insert(
                draft.compose,
                Attempt {
                    track,
                    sender: sender.clone(),
                    subject: draft.subject.clone(),
                    names: draft
                        .attachments
                        .iter()
                        .filter(|f| f.content_id.is_none())
                        .map(|f| f.name.clone())
                        .collect(),
                    existing,
                },
            );
        });
    }

    pub(crate) fn abort_claim_delivery(self, compose: ComposeId) {
        self.claim_monitor.with(|monitor| {
            monitor.attempts.remove(&compose);
        });
    }

    pub(super) fn retire_claims(self, account: AccountId) {
        self.claim_monitor.with(|watch| {
            watch.attempts.retain(|_, a| a.sender.account != account);
            watch.verified.retain(|(owner, _), _| *owner != account);
        });
    }

    pub(super) fn observe_claims(self, event: &Event) {
        match event {
            Event::AccountRemoved { id } => {
                self.retire_claims(*id);
                if let Some(mut book) = self.claim_book() {
                    let before = book.batches.len();
                    book.batches.retain(|b| b.account != *id);
                    if before != book.batches.len() {
                        self.save_observation(book);
                    }
                }
            }
            Event::MessageSent { id, account } | Event::OutgoingCanceled { id, account } => {
                let Some(verified) = self
                    .claim_monitor
                    .with(|watch| watch.verified.remove(&(*account, *id)))
                else {
                    return;
                };
                let Some(mut book) = self.claim_book() else {
                    return;
                };
                let Some(row) = book
                    .batches
                    .iter_mut()
                    .find(|b| {
                        b.account == *account
                            && b.id == verified.batch
                            && self.task_scope(*account).as_ref() == Some(&b.scope)
                    })
                    .and_then(|b| {
                        Rc::make_mut(b).deliveries.iter_mut().rev().find(|d| {
                            d.outbox == *id && d.stage.active() && d.signature == verified.signature
                        })
                    })
                else {
                    return;
                };
                row.stage = if matches!(event, Event::MessageSent { .. }) {
                    Stage::Sent
                } else {
                    Stage::Canceled
                };
                self.save_observation(book);
            }
            _ => {}
        }
    }

    pub(super) fn observe_claim_queue<'a>(self, items: impl IntoIterator<Item = &'a OutboxItem>) {
        let mut items = items.into_iter().peekable();
        if items.peek().is_none() {
            // A terminal event can be followed only by an empty queue.
            drop(self.retry_claim_history());
            return;
        }
        let mut relevant = false;
        let changed = self.claims.with_untracked(|book| {
            let source = Book::current(book).filter(|b| !b.batches.is_empty())?;
            // A long claim register may contain thousands of invoices.
            // Unrelated jobs and unchanged progress must not copy or save it.
            let pending: HashSet<_> = source
                .batches
                .iter()
                .flat_map(|batch| {
                    batch
                        .deliveries
                        .iter()
                        .filter(|d| d.stage.active())
                        .map(move |d| (batch.account, d.outbox))
                })
                .collect();
            let mut next = Cow::Borrowed(source);
            self.claim_monitor.with(|watch| {
                for item in items {
                    if (pending.contains(&(item.account, item.id))
                        || watch.attempts.contains_key(&item.compose))
                        && let Some(scope) = self.task_scope(item.account)
                    {
                        relevant = true;
                        Book::record(
                            &mut next,
                            item,
                            &scope,
                            watch,
                            self.sender_epoch(item.account),
                        );
                    }
                }
            });
            match next {
                Cow::Owned(book) => Some(book),
                Cow::Borrowed(_) => None,
            }
        });
        if let Some(book) = changed {
            self.save_observation(book);
        } else if relevant {
            // Even an identical snapshot can arrive after space is freed.
            drop(self.retry_claim_history());
        }
    }

    pub(crate) fn claim_history_unsaved(self) -> bool {
        self.claims.with(|register| register.pending.is_some())
    }

    pub(crate) fn retry_claim_history(self) -> Result<(), Message> {
        if let Some(book) = self.claims.with_untracked(|r| r.pending.clone()) {
            book.save(self)?;
        }
        Ok(())
    }

    fn save_observation(self, book: Book) {
        if let Err((_, book)) = book.try_save(self) {
            let first = self.claims.with_untracked(|r| r.pending.is_none());
            self.claims.update(|register| register.pending = Some(book));
            if first {
                self.notifications.push(
                    "finance.history.title",
                    None,
                    Message::Label("finance.history.unsaved"),
                );
            }
        }
    }
}
