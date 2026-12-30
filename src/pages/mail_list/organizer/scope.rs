//! The account number can outlive a delegated mailbox. Keep the actual
//! targets of a selection through page reloads, native pickers and writes.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use fluxmail_proto::AccountId;
use nsh_core::prelude::*;

use super::{Center, Section, team};
use crate::store::{Message, Store, task_views::MailboxKey};

pub(super) fn notice(state: Center) -> Message {
    if state.section.get_untracked() == Section::Tasks {
        team::CHANGED
    } else {
        Message::Label("organizer.scope_changed")
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Targets(HashMap<AccountId, Option<MailboxKey>>);

impl Targets {
    pub(super) fn capture(store: Store, ids: impl IntoIterator<Item = AccountId>) -> Self {
        let mut keys = HashMap::new();
        for id in ids {
            keys.entry(id).or_insert_with(|| store.task_scope(id));
        }
        Self(keys)
    }

    fn current(&self, store: Store) -> bool {
        self.0.iter().all(|(id, expected)| {
            expected.is_some() && store.task_scope(*id).as_ref() == expected.as_ref()
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Guard {
    pub(super) selected: Signal<Targets>,
    pub(super) running: Signal<Option<Targets>>,
    pub(super) undo: Signal<Targets>,
}

impl Guard {
    pub(super) fn new() -> Self {
        Self {
            selected: signal(Targets::default()),
            running: signal(None),
            undo: signal(Targets::default()),
        }
    }

    pub(super) fn valid(self, store: Store) -> bool {
        self.running
            .with_untracked(|scope| scope.as_ref().is_some_and(|keys| keys.current(store)))
    }
}

pub(super) fn watch(state: Center) {
    let store = state.store;
    let guard = state.guard;
    let selected = computed(move || {
        state.chosen.with(|ids| {
            state.page.with(|page| {
                page.items
                    .iter()
                    .filter(|row| ids.contains(&row.message.id))
                    .map(|row| row.message.account)
                    .collect::<HashSet<_>>()
            })
        })
    });
    // Bind on selection, never in reaction to an AccountUpdated event.
    // While a dialog is open its original rows can disappear from the list.
    effect(move || {
        if state.busy.get()
            || state.handoff.with(Option::is_some)
            || state.scheduling.with(Option::is_some)
            || state.editing_team.with(Option::is_some)
        {
            return;
        }
        let accounts = selected.get();
        guard
            .selected
            .set(untracked(|| Targets::capture(store, accounts)));
    });
    effect(move || {
        if !guard.selected.with(|keys| keys.current(store)) {
            batch(|| {
                guard.selected.set(Targets::default());
                state.handoff.set(None);
                state.scheduling.set(None);
                state.reset_rows();
                state.refresh();
                state.issue.set(Some(notice(state)));
            });
        }
    });
    // Invalidation is one way. Switching back while a native confirmation
    // is still open must not authorize the old operation again.
    effect(move || {
        if guard
            .running
            .with(|active| active.as_ref().is_some_and(|keys| !keys.current(store)))
        {
            guard.running.set(None);
        }
    });
    effect(move || {
        if !guard.undo.with(|keys| keys.current(store)) {
            batch(|| {
                state.task_undo.set(Rc::new(Vec::new()));
                guard.undo.set(Targets::default());
            });
        }
    });
}
