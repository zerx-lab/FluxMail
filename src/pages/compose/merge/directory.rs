//! A directory supplies a table, not a second delivery mechanism. Keep
//! its approval alongside that table through preview and outbox retries.

mod book;
mod picker;
mod retry;

use std::rc::Rc;

use fluxmail_proto::{
    ContactId, ContactMergeSelection, ContactMergeSource, ContactScope, Template,
};
use nsh_core::prelude::*;

use super::{MAX_ROWS, Merge, Run, Step};
use crate::{i18n::tr, store::Message};
use book::{Book, Chosen};

#[derive(PartialEq, Eq)]
struct Reviewed {
    book: Rc<Book>,
    /// The row order is fixed even if a filter or the display order changes.
    ids: Vec<ContactId>,
}

#[derive(Clone, Copy)]
pub(super) struct Directory {
    book: Signal<Option<Rc<Book>>>,
    chosen: Signal<Chosen>,
    reviewed: Signal<Option<Rc<Reviewed>>>,
    retry: Signal<Option<Rc<retry::Retry>>>,
}

impl Directory {
    pub fn new() -> Self {
        Self {
            book: signal(None),
            chosen: signal(Chosen::default()),
            reviewed: signal(None),
            retry: signal(None),
        }
    }

    pub fn reset(self) {
        self.book.set(None);
        self.chosen.set(Chosen::default());
        self.reviewed.set(None);
        self.retry.set(None);
    }

    pub fn active(self) -> bool {
        self.reviewed.with_untracked(Option::is_some)
    }

    pub fn previous(self) -> Step {
        if self
            .book
            .with_untracked(|book| book.as_ref().is_some_and(|book| book.is_group()))
        {
            Step::Groups
        } else {
            Step::Team
        }
    }

    pub fn origin(self) -> Option<String> {
        let reviewed = self.reviewed.get()?;
        Some(nsh_core::t!(
            "contacts.team.merge_origin",
            source = reviewed.book.label.clone(),
            count = reviewed.ids.len(),
        ))
    }
}

impl Merge {
    fn load_book(self, scope: ContactScope, label: String) {
        if self.busy.get_untracked() {
            return;
        }
        let sender = self.sender.get_untracked();
        let source = ContactMergeSource {
            account: sender.account,
            identity: sender.identity,
            sender: sender.address.to_string(),
            scope,
        };
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let result = self.store.contact_merge_review(source.clone()).await;
            self.busy.set(false);
            if self.sender.get_untracked() != sender {
                self.directory_problem(Message::Conflict);
                return;
            }
            match result {
                Ok(review) => self.show_book(Book::new(source, label, review), false),
                Err(error) => self.directory_problem(error),
            }
        });
    }

    pub(super) fn directory_problem(self, error: Message) {
        let message = match error {
            Message::Invalid(_) => nsh_core::t!("contacts.team.merge_limit", limit = MAX_ROWS),
            Message::Conflict | Message::NotFound => tr("contacts.team.merge_changed")(),
            other => other.text(),
        };
        self.issue.set(Some(message.into()));
    }

    fn show_book(self, book: Book, changed: bool) {
        batch(|| {
            self.directory.reset();
            self.directory.book.set(Some(Rc::new(book)));
            self.go(Step::People);
            if changed {
                self.directory_problem(Message::Conflict);
            }
        });
    }

    /// Reload explicitly, without silently carrying selections to a different
    /// address or book. A later change is checked again by the engine.
    fn verify_book(self, book: Rc<Book>, ready: impl FnOnce() + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        if !book.uses(&self.sender.get_untracked()) {
            self.issue
                .set(Some(tr("contacts.team.merge_sender")().into()));
            return;
        }
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let current = self.store.contact_merge_review(book.source.clone()).await;
            self.busy.set(false);
            if !book.uses(&self.sender.get_untracked()) {
                self.issue
                    .set(Some(tr("contacts.team.merge_sender")().into()));
                return;
            }
            match current {
                Ok(review) if review.version == book.version => ready(),
                Ok(review) if self.step.get_untracked() != Step::Results => {
                    self.show_book(
                        Book::new(book.source.clone(), book.label.clone(), review),
                        true,
                    );
                }
                Ok(_) => self.directory_problem(Message::Conflict),
                Err(error) => self.directory_problem(error),
            }
        });
    }

    fn use_people(self) {
        let Some(book) = self.directory.book.get_untracked() else {
            return;
        };
        self.verify_book(book.clone(), move || {
            let Some((table, mapping, ids)) = self
                .directory
                .chosen
                .with_untracked(|selected| book.table(selected, self.names()))
            else {
                self.directory_problem(Message::Conflict);
                return;
            };
            batch(|| {
                self.directory
                    .reviewed
                    .set(Some(Rc::new(Reviewed { book, ids })));
                self.source.set(None);
                self.pasted.set(String::new());
                self.mapping.set(mapping);
                self.table.set(Some(Rc::new(table)));
                self.go(Step::Columns);
            });
        });
    }

    pub(super) fn review_before_files(self, run: Run) {
        let Some(reviewed) = self.directory.reviewed.get_untracked() else {
            self.check_files(run);
            return;
        };
        self.verify_book(reviewed.book.clone(), move || self.check_files(run));
    }

    /// A directory attempt must never fall back to an ordinary CSV send.
    pub(super) fn merge_selection(
        self,
        rows: &[usize],
        checked: Option<&Template>,
    ) -> Result<Option<ContactMergeSelection>, Message> {
        let Some(reviewed) = self.directory.reviewed.get_untracked() else {
            if self.step.get_untracked() == Step::RetryPeople {
                return Err(Message::Conflict);
            }
            return Ok(None);
        };
        let template = checked.ok_or(Message::Conflict)?;
        if !reviewed.book.uses(&self.sender.get_untracked())
            || !self
                .template
                .with_untracked(|original| original.as_ref() == Some(template))
        {
            return Err(Message::Conflict);
        }
        let mut selection = self
            .mapping
            .with_untracked(|mapping| {
                reviewed
                    .book
                    .selection(&reviewed.ids, rows, mapping, template)
            })
            .ok_or(Message::Conflict)?;
        if self.step.get_untracked() == Step::RetryPeople {
            let retry = self
                .directory
                .retry
                .get_untracked()
                .filter(|retry| retry.eligible == rows)
                .ok_or(Message::Conflict)?;
            selection.expected = retry.expected.clone();
        }
        Ok(Some(selection))
    }
}
