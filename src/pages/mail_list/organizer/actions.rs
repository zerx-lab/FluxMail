//! Explicit selection and revalidation for batch operations.

use super::{Center, Filter, Kind, Section, export, model, schedule, scope};
use crate::{
    mail_security::format_file_size,
    pages::mail_list::batch::{self as operations, Action},
    store::Message,
    ui,
};
use fluxmail_proto::{OrganizerItem, TaskStatus, UnsubscribeMethod};
use nsh_core::prelude::*;
use std::{collections::HashSet, rc::Rc};

impl Center {
    pub(super) fn start(self) {
        self.start_for(self.guard.selected.get_untracked());
    }

    pub(super) fn start_for(self, targets: scope::Targets) {
        batch(|| {
            self.guard.running.set(Some(targets));
            self.busy.set(true);
            self.stop.set(false);
            self.issue.set(None);
            self.summary.set(String::new());
        });
    }

    pub(super) fn stopped(self) -> bool {
        !self.owner.is_live() || self.stop.get_untracked() || !self.guard.valid(self.store)
    }

    /// A save picker or confirmation can outlive the selection it was
    /// opened from. Never silently export or change a replacement row.
    pub(super) async fn current(self, kind: Kind, rows: &[OrganizerItem]) -> Result<bool, Message> {
        self.current_with(kind, rows, model::same_record).await
    }

    pub(super) async fn current_with(
        self,
        kind: Kind,
        rows: &[OrganizerItem],
        matches: fn(&OrganizerItem, &OrganizerItem) -> bool,
    ) -> Result<bool, Message> {
        if self.stopped() {
            return Ok(false);
        }
        let latest = self
            .store
            .organizer_page(untracked(|| self.query()))
            .await?;
        if self.stopped() {
            return Ok(false);
        }
        if !rows
            .iter()
            .all(|shown| latest.items.iter().any(|row| matches(shown, row)))
        {
            self.refresh();
            return Err(Message::Label(match kind {
                Kind::Expense => "organizer.matches.changed",
                Kind::Task => "organizer.changed_selection",
            }));
        }
        Ok(true)
    }

    pub(super) fn finish(self, result: Result<bool, Message>) {
        if !self.owner.is_live() {
            if let Err(error) = result {
                self.store.report("organizer.title", error);
            }
            return;
        }
        let valid = self.guard.valid(self.store);
        batch(|| {
            self.guard.running.set(None);
            self.busy.set(false);
            if !valid {
                self.summary.set(String::new());
                self.issue.set(Some(scope::notice(self)));
                self.refresh();
                return;
            }
            match result {
                Ok(true) => {
                    self.chosen.set(HashSet::new());
                    self.refresh();
                }
                Ok(false) => {}
                Err(problem) => self.issue.set(Some(problem)),
            }
        });
    }
}

pub(super) fn clear_cache(state: Center) {
    if state.busy.get_untracked() {
        return;
    }
    let Some(expected) = untracked(|| state.cache_for_selection()).filter(|c| c.evictable > 0)
    else {
        return;
    };
    let account = state.account.get_untracked();
    let size = format_file_size(expected.evictable);
    let detail = if let Some(id) = account {
        let address = untracked(|| state.store.folder_account_address(id));
        if address.is_empty() {
            state.issue.set(Some(Message::NotFound));
            return;
        }
        nsh_core::t!("organizer.cache.scope.detail", address = address)
    } else {
        nsh_core::t!("organizer.cache.detail")
    };
    let ids = account.map_or_else(|| state.store.account_ids(), |id| vec![id]);
    state.start_for(scope::Targets::capture(state.store, ids));
    state.store.run_operation(async move {
        let result = async {
            if !ui::confirm_destructive_text(
                nsh_core::t!("organizer.cache.title", size = size),
                detail,
                "organizer.cache.confirm",
            )
            .await?
                || state.stopped()
                || state.account.get_untracked() != account
            {
                return Ok(false);
            }
            if let Err(error) = state.store.clear_attachment_cache(account, expected).await {
                if state.owner.is_live() {
                    state.cache.set(None);
                    state.refresh();
                }
                return Err(error);
            }
            if state.owner.is_live() {
                state.summary.set(nsh_core::t!("organizer.cache.done"));
            }
            Ok(true)
        }
        .await;
        state.finish(result);
    });
}

pub(super) fn run(state: Center) {
    let rows = untracked(|| state.selected());
    if rows.is_empty() || state.busy.get_untracked() {
        return;
    }
    state.start();
    match state.section.get_untracked() {
        Section::Storage => review_trash(state, rows),
        Section::Subscriptions if !untracked(|| state.grouped()) => {
            apply(state, rows, Action::Seen(true));
        }
        Section::Subscriptions => state.store.run_operation(async move {
            state.finish(unsubscribe(state, rows).await);
        }),
        Section::Tasks => {
            let filter = state.filter.get_untracked();
            state.store.run_operation(async move {
                state.finish(update_tasks(state, rows, filter).await);
            });
        }
        Section::Expenses => export_rows(state, Kind::Expense, rows),
    }
}

pub(super) fn export_tasks(state: Center) {
    if state.busy.get_untracked() || state.section.get_untracked() != Section::Tasks {
        return;
    }
    let rows = untracked(|| state.selected());
    if !rows.is_empty() {
        state.start();
        export_rows(state, Kind::Task, rows);
    }
}

fn export_rows(state: Center, kind: Kind, rows: Vec<OrganizerItem>) {
    state.store.run_operation(async move {
        let result = export::selected(state, kind, &rows).await;
        if matches!(result, Ok(true)) && state.owner.is_live() {
            state.summary.set(export::success(kind, rows.len()));
        }
        state.finish(result);
    });
}

fn apply(state: Center, rows: Vec<OrganizerItem>, action: Action) {
    let messages = rows
        .into_iter()
        .map(|r| Rc::new(r.message))
        .collect::<Vec<_>>();
    if matches!(action, Action::Seen(true)) && messages.iter().all(|m| m.flags.seen) {
        state.finish(Ok(true));
        return;
    }
    let sent = operations::act_then(
        state.store,
        state.list,
        state.prefs,
        state.owner,
        messages,
        action,
        move |ok| {
            if ok && state.owner.is_live() && matches!(action, Action::Delete) {
                // Move receipts and their Undo live in the main window.
                state.open.set(None);
                return;
            }
            if ok && state.owner.is_live() {
                state.summary.set(nsh_core::t!("organizer.changed"));
            }
            state.finish(if ok {
                Ok(true)
            } else {
                Err(Message::Label("organizer.partial"))
            });
        },
    );
    if !sent {
        state.finish(Err(Message::Label("organizer.unavailable")));
    }
}

fn review_trash(state: Center, rows: Vec<OrganizerItem>) {
    let query = untracked(|| state.query());
    let count = rows.len();
    let size = model::size(
        rows.iter().map(|row| row.bytes).sum(),
        rows.iter().map(|row| row.unknown_sizes).sum(),
    );
    let preview = rows
        .iter()
        .take(4)
        .map(|row| {
            model::title(row, false)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(72)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    state.store.run_operation(async move {
        let confirmed = ui::confirm_destructive_text(
            if count == 1 {
                nsh_core::t!("organizer.trash.title_one")
            } else {
                nsh_core::t!("organizer.trash.title", count = count)
            },
            nsh_core::t!("organizer.trash.detail", size = size, preview = preview),
            "organizer.trash.confirm",
        )
        .await;
        match confirmed {
            Ok(true) if !state.stopped() => {}
            other => {
                state.finish(other.map(|_| false));
                return;
            }
        }
        // Never let a changed folder, a new star, a note or a retained file
        // turn a reviewed set into a different (or permanent) operation.
        let latest = match state.store.organizer_page(query).await {
            Ok(page) => page,
            Err(error) => {
                state.finish(Err(error));
                return;
            }
        };
        if state.stopped() {
            state.finish(Ok(false));
            return;
        }
        if !rows
            .iter()
            .all(|shown| latest.items.iter().any(|current| shown == current))
        {
            state.refresh();
            state.finish(Err(Message::Label("organizer.changed_selection")));
            return;
        }
        apply(state, rows, Action::Delete);
    });
}

async fn update_tasks(
    state: Center,
    rows: Vec<OrganizerItem>,
    filter: Filter,
) -> Result<bool, Message> {
    let store = state.store;
    if filter == Filter::Deferred {
        let snoozed = rows
            .iter()
            .filter(|r| r.message.snoozed_until.is_some())
            .map(|r| r.message.id)
            .collect::<Vec<_>>();
        let aside = rows
            .iter()
            .filter(|r| r.message.set_aside)
            .map(|r| r.message.id)
            .collect::<Vec<_>>();
        if !snoozed.is_empty() && !state.stopped() {
            store.snooze(snoozed, None).await?;
        }
        if !aside.is_empty() && !state.stopped() {
            store.set_aside(aside, false).await?;
        }
        return Ok(true);
    }
    let status = if filter == Filter::Done {
        TaskStatus::Open
    } else {
        TaskStatus::Done
    };
    schedule::set_status(state, rows, status).await
}

async fn unsubscribe(state: Center, rows: Vec<OrganizerItem>) -> Result<bool, Message> {
    let total = rows.len();
    let accepted = ui::confirm_text(
        if total == 1 {
            nsh_core::t!("organizer.unsubscribe.title_one")
        } else {
            nsh_core::t!("organizer.unsubscribe.title", count = total)
        },
        nsh_core::t!("organizer.unsubscribe.detail"),
        "organizer.unsubscribe.confirm",
    )
    .await?;
    if !accepted || state.stopped() {
        return Ok(false);
    }
    // While the dialog is open, new mail may change the latest issue or a
    // request may arrive from another window. Never substitute a new issue
    // for a confirmed one or submit a request already on file.
    let current = state
        .store
        .organizer_page(untracked(|| state.query()))
        .await?;
    let mut submitted = HashSet::new();
    let mut skipped = 0;
    let mut failed = 0;
    let mut attempted = 0;
    for row in rows {
        if state.stopped() {
            break;
        }
        let id = row.message.id;
        if !current.items.iter().any(|item| {
            item.message.id == id
                && model::selectable(item, true)
                && model::list_key(item) == model::list_key(&row)
        }) {
            attempted += 1;
            skipped += 1;
            continue;
        }
        state.summary.set(nsh_core::t!(
            "organizer.checking",
            current = attempted + 1,
            total = total
        ));
        let verified = state.store.unsubscribe_method(id).await;
        if state.stopped() {
            break;
        }
        // Only a positive verification can authorize the POST. The engine
        // verifies the same method again at execution. Never follow a web
        // link, expose its token, or send mail on behalf of a batch.
        let outcome = match verified {
            Ok(UnsubscribeMethod::OneClick) => {
                state.store.unsubscribe_list_once(&row.message).await
            }
            Ok(_) => Ok(false),
            Err(problem) => Err(problem),
        };
        attempted += 1;
        let feedback = match outcome {
            Ok(true) => {
                submitted.insert(id);
                (nsh_core::t!("organizer.requested"), false)
            }
            Ok(false) => {
                skipped += 1;
                (nsh_core::t!("organizer.skipped"), false)
            }
            Err(error) => {
                failed += 1;
                (error.text().to_string(), true)
            }
        };
        if state.owner.is_live() {
            state.feedback.update(|map| {
                map.insert(id, feedback);
            });
        }
    }
    if state.owner.is_live() {
        state.summary.set(nsh_core::t!(
            "organizer.unsubscribe.result",
            sent = submitted.len(),
            skipped = skipped,
            failed = failed,
            left = total - attempted
        ));
        state
            .chosen
            .update(|ids| ids.retain(|id| !submitted.contains(id)));
        state.refresh();
    }
    Ok(false)
}
