//! Keep the original group of recipients fixed even if the address book
//! changed after part of the merge had reached the outbox.

use std::{
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

use fluxmail_proto::{Bytes, ContactId};
use nsh_core::prelude::*;

use super::{Book, Merge, Reviewed, Run, Step};
use crate::{
    i18n::tr,
    recipient::mailbox_key,
    store::Message,
    ui::{self, ButtonSize, Variant},
};

#[derive(PartialEq, Eq)]
struct Entry {
    name: String,
    address: String,
    skipped: Option<&'static str>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Retry {
    pending: Vec<usize>,
    pub(super) eligible: Vec<usize>,
    pub(super) expected: Bytes,
    sender: String,
    source: String,
    changed: bool,
    entries: Vec<Entry>,
}

/// Keep the exact owners of a shared address. A previously reviewed choice
/// does not apply if somebody else now shares the same destination.
fn owners(book: &Book) -> HashMap<String, BTreeSet<ContactId>> {
    let mut result = HashMap::<_, BTreeSet<_>>::new();
    for person in &book.people {
        for mailbox in &person.mailboxes {
            if mailbox.shared
                && let Some(key) = mailbox_key(&mailbox.address)
            {
                result.entry(key).or_default().insert(person.card.id);
            }
        }
    }
    result
}

impl Retry {
    fn new(reviewed: &Reviewed, current: Book, run: &Run) -> Option<Self> {
        let contacts = |book: &Book| {
            book.people
                .iter()
                .enumerate()
                .map(|(at, person)| (person.card.id, at))
                .collect::<HashMap<_, _>>()
        };
        let original = contacts(&reviewed.book);
        let present = contacts(&current);
        let old_owners = owners(&reviewed.book);
        let new_owners = owners(&current);
        let pending = run.unqueued();
        let mut eligible = Vec::new();
        let mut entries = Vec::new();
        for &at in &pending {
            let id = reviewed.ids.get(at)?;
            let old = reviewed.book.people.get(*original.get(id)?)?;
            let address = run.address(at)?;
            let key = mailbox_key(address)?;
            let skipped = match present.get(id).and_then(|at| current.people.get(*at)) {
                None => Some("contacts.team.merge_retry_missing"),
                Some(person)
                    if !person.card.same_recipient(&old.card)
                        || !person
                            .mailboxes
                            .iter()
                            .any(|mailbox| mailbox.address == address) =>
                {
                    Some("contacts.team.merge_retry_updated")
                }
                Some(_) if old_owners.get(&key) != new_owners.get(&key) => {
                    Some("contacts.team.merge_retry_shared")
                }
                Some(_) => {
                    eligible.push(at);
                    None
                }
            };
            entries.push(Entry {
                name: old.card.name.clone(),
                address: address.to_owned(),
                skipped,
            });
        }
        Some(Self {
            pending,
            eligible,
            changed: current.version != reviewed.book.version,
            expected: current.version,
            source: current.label,
            sender: current.source.sender,
            entries,
        })
    }
}

impl Merge {
    /// Opening a retry never sends. A second click checks the same snapshot
    /// before the usual attachment and external recipient reviews.
    pub(in crate::pages::compose::merge) fn review_retry(self) {
        if self.busy.get_untracked() {
            return;
        }
        let Some(reviewed) = self.directory.reviewed.get_untracked() else {
            return;
        };
        let confirming = self.step.get_untracked() == Step::RetryPeople;
        let book = reviewed.book.clone();
        if !book.uses(&self.sender.get_untracked()) {
            self.issue
                .set(Some(tr("contacts.team.merge_sender")().into()));
            return;
        }
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let result = self.store.contact_merge_review(book.source.clone()).await;
            self.busy.set(false);
            let Some(run) = self.run.get_untracked() else {
                return;
            };
            let sender = self.sender.get_untracked();
            if !book.uses(&sender) || !run.uses_sender(&sender) {
                self.issue
                    .set(Some(tr("contacts.team.merge_sender")().into()));
                return;
            }
            let current = match result {
                Ok(review) => Book::new(book.source.clone(), book.label.clone(), review),
                Err(error) => {
                    self.directory_problem(error);
                    return;
                }
            };
            let Some(retry) = Retry::new(&reviewed, current, &run) else {
                self.directory_problem(Message::Conflict);
                return;
            };
            if confirming
                && !retry.eligible.is_empty()
                && self
                    .directory
                    .retry
                    .with_untracked(|prior| prior.as_deref() == Some(&retry))
            {
                self.check_files(run);
                return;
            }
            batch(|| {
                self.directory.retry.set(Some(Rc::new(retry)));
                self.go(Step::RetryPeople);
                if confirming {
                    self.directory_problem(Message::Conflict);
                }
            });
        });
    }

    pub(in crate::pages::compose::merge) fn attempt_rows(self, run: &Run) -> Vec<usize> {
        let pending = run.unqueued();
        if self.step.get_untracked() != Step::RetryPeople {
            return pending;
        }
        self.directory.retry.with_untracked(|retry| {
            retry
                .as_ref()
                .filter(|retry| retry.pending == pending)
                .map(|retry| retry.eligible.clone())
                .unwrap_or_default()
        })
    }

    pub(in crate::pages::compose::merge) fn retry_people_step(self, fill: bool) -> AnyElement {
        self.store.notifications().defer_sync();
        self.store.notifications().defer_outbox();
        view()
            .min_h(px(0.0))
            .when(fill, |body| body.flex_1())
            .when(!fill, |body| {
                body.h(move || px((window().height.0 * 0.60).clamp(202.0, 490.0)))
            })
            .child(dynamic(move || {
                self.directory
                    .retry
                    .get()
                    .map(|retry| self.retry_people(retry))
            }))
            .into_element()
    }

    fn retry_people(self, retry: Rc<Retry>) -> AnyElement {
        let pending = retry.entries.len();
        let ready = retry.eligible.len();
        let changed = retry.changed;
        let retry = stored(retry);
        ui::dialog_body()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(ui::caption(move || {
                retry.with(|retry| {
                    nsh_core::t!(
                        "contacts.team.merge_people",
                        source = retry.source.clone(),
                        sender = retry.sender.clone()
                    )
                })
            }))
            .child(ui::note(move || {
                nsh_core::t!(
                    "contacts.team.merge_retry_summary",
                    pending = pending,
                    ready = ready,
                    held = pending.saturating_sub(ready)
                )
            }))
            .child(changed.then(|| ui::note(tr("contacts.team.merge_retry_changed"))))
            .child(
                self.draft_is_encrypted()
                    .then(|| ui::inline_error(tr("compose.merge.confirm.not_encrypted"))),
            )
            .child(
                nsh_core::element::list(
                    move || pending,
                    move |at| {
                        dynamic(move || {
                            let retry = retry.get();
                            let entry = retry.entries.get(at.index())?;
                            let recipient = nsh_core::t!(
                                "contacts.team.merge_retry_recipient",
                                name = entry.name.clone(),
                                address = entry.address.clone()
                            );
                            let status =
                                tr(entry.skipped.unwrap_or("contacts.team.merge_retry_ready"));
                            Some(
                                view()
                                    .py_1p5()
                                    .gap_0p5()
                                    .child(ui::caption(recipient))
                                    .child(ui::note(status)),
                            )
                        })
                    },
                )
                .estimated_item_size(px(56.0))
                .flex_1()
                .min_h(px(0.0)),
            )
            .into_element()
    }

    pub(in crate::pages::compose::merge) fn retry_people_button(self) -> AnyElement {
        let count = move || {
            self.directory
                .retry
                .with(|retry| retry.as_ref().map_or(0, |retry| retry.eligible.len()))
        };
        let key = if self.draft_is_encrypted() {
            "compose.merge.confirm.send_unencrypted"
        } else {
            "contacts.team.merge_retry_send"
        };
        ui::sized_button(Variant::Primary, ButtonSize::Md, move || {
            nsh_core::t!(key, count = count())
        })
        .busy(self.busy)
        .disabled(move || self.busy.get() || count() == 0)
        .on_press(move || self.review_retry())
        .into_element()
    }
}
