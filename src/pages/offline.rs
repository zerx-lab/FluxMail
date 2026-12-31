//! Keep full, already-synced messages available for a trip. Previewing a
//! selection or a folder is local. Only a press starts a network download.

use super::message_actions::Targets;
use crate::{
    i18n::tr,
    mail_security::format_file_size,
    store::{Message, Store, use_store},
    ui::{self, Icon, Variant},
};
use fluxmail_proto::{
    AccountId, MAX_ORIGINALS, MailOriginal, MailboxId, ORIGINALS_PER_FOLDER, OriginalScope,
};
use nsh_core::prelude::*;
use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

#[derive(Clone, Copy)]
pub(super) struct Offline(Signal<Option<OriginalScope>>);

impl Offline {
    pub(super) fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let state = Self(signal(None));
            provide_context(state);
            state
        })
    }

    pub(super) fn folder(self, folder: MailboxId) {
        self.0.set(Some(OriginalScope::Folder(folder)));
    }
}

pub(crate) fn provide_offline() {
    Offline::ensure();
}

pub(super) fn selection_item(targets: Targets) -> impl IntoElement {
    let dialog = Offline::ensure();
    ui::menu_item(Some(Icon::Download), tr("mail.offline.open"), move || {
        let mut seen = HashSet::new();
        let ids = targets()
            .into_iter()
            .map(|row| row.id)
            .filter(|id| seen.insert(*id))
            .collect();
        dialog.0.set(Some(OriginalScope::Selection(ids)));
    })
}

pub(super) fn folder_item(
    folder: impl Fn() -> Option<MailboxId> + Copy + 'static,
    busy: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    let dialog = Offline::ensure();
    let store = use_store();
    ui::menu_item(Some(Icon::Download), tr("mail.offline.open"), move || {
        if let Some(id) = folder() {
            dialog.folder(id);
        }
    })
    .disabled(move || busy() || folder().is_none_or(|id| !store.folder_selectable(id)))
}

pub(crate) fn offline_dialog() -> impl IntoElement {
    let dialog = Offline::ensure();
    let store = use_store();
    dynamic(move || {
        let scope = dialog.0.get()?;
        Some(untracked(|| preview(dialog, store, scope).into_element()))
    })
}

async fn check(store: Store, scope: OriginalScope) -> Result<Rc<Vec<MailOriginal>>, Message> {
    let expected = match &scope {
        OriginalScope::Selection(ids) if ids.len() > MAX_ORIGINALS => {
            return Err(Message::Label("mail.offline.limit"));
        }
        OriginalScope::Selection(ids) => Some(ids.len()),
        OriginalScope::Folder(_) | OriginalScope::FolderUpTo { .. } => None,
    };
    let rows = store.mail_originals(scope).await.map_err(original_error)?;
    if expected.is_some_and(|len| len == 0 || len != rows.len()) {
        return Err(Message::Label("mail.offline.changed"));
    }
    Ok(Rc::new(rows))
}

fn preview(dialog: Offline, store: Store, scope: OriginalScope) -> impl IntoElement {
    ui::defer_form_sync();
    let folder = match &scope {
        OriginalScope::Folder(id) | OriginalScope::FolderUpTo { mailbox: id, .. } => Some(*id),
        OriginalScope::Selection(_) => None,
    };
    let small = signal(matches!(scope, OriginalScope::FolderUpTo { .. }));
    let scope = signal(scope);
    let loaded = signal(None);
    let reload = move || {
        loaded.set(None);
        // Only the user's next explicit check can expand a folder batch.
        // A retry always targets exactly the displayed messages.
        let scope = match folder {
            Some(mailbox) if small.get_untracked() => OriginalScope::FolderUpTo {
                mailbox,
                max_bytes: SMALL_MAX,
            },
            Some(mailbox) => OriginalScope::Folder(mailbox),
            None => scope.get_untracked(),
        };
        store.run_operation(async move {
            loaded.try_set(Some(check(store, scope).await));
        });
    };
    reload();
    let close = move || {
        dialog.0.try_set(None);
    };
    let content = view()
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(dynamic(move || {
            // Only a checked batch has Done in its footer.
            // These states fill the panel as a checked batch does, which
            // keeps the spinner in the middle of a phone's screen.
            let state = || {
                view()
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .child(ui::dialog_header(tr("mail.offline.title"), close))
            };
            Some(match loaded.get() {
                None => state()
                    .child(ui::loading_state("mail.loading"))
                    .into_element(),
                Some(Err(error)) => state()
                    .child(
                        ui::dialog_body()
                            .gap_2()
                            .child(ui::inline_error(move || error.text()))
                            .child(
                                ui::button(Variant::Outline, tr("common.retry")).on_press(reload),
                            ),
                    )
                    .into_element(),
                Some(Ok(rows)) => untracked(|| {
                    let batch = Batch {
                        store,
                        owner: Owner::current(),
                        rows: signal(rows),
                        small,
                        progress: signal(Progress::default()),
                    };
                    batch.view(folder, close, reload).into_element()
                }),
            })
        }));
    ui::modal(
        tr("mail.offline.title"),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

const SMALL_MAX: u32 = 10 * 1024 * 1024;

fn include(original: &MailOriginal, small: bool) -> bool {
    !original.local && (!small || (1..=SMALL_MAX).contains(&original.size))
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Estimate {
    ready: usize,
    pending: usize,
    excluded: usize,
    bytes: u64,
    unknown: usize,
}

impl Estimate {
    fn for_rows(rows: &[MailOriginal], small: bool) -> Self {
        let mut estimate = Self::default();
        for row in rows {
            if row.local {
                estimate.ready += 1;
            } else if include(row, small) {
                estimate.pending += 1;
                estimate.bytes += u64::from(row.size);
                estimate.unknown += usize::from(row.size == 0);
            } else {
                estimate.excluded += 1;
            }
        }
        estimate
    }

    fn description(self) -> String {
        let mut lines = vec![nsh_core::t!("mail.offline.local", ready = self.ready)];
        if self.pending > 0 {
            lines.push(nsh_core::t!("mail.offline.pending", count = self.pending));
            if self.bytes > 0 {
                lines.push(nsh_core::t!(
                    "mail.offline.estimate",
                    size = format_file_size(self.bytes)
                ));
            }
            if self.unknown > 0 {
                lines.push(nsh_core::t!("mail.offline.unknown", count = self.unknown));
            }
        }
        if self.excluded > 0 {
            lines.push(nsh_core::t!("mail.offline.excluded", count = self.excluded));
        }
        lines.join("\n")
    }
}

#[derive(Default, Clone, PartialEq)]
struct Progress {
    running: bool,
    stop: bool,
    goal: usize,
    checked: usize,
    saved: usize,
    bytes: u64,
    failures: BTreeMap<AccountId, Missed>,
}

#[derive(Clone, PartialEq)]
struct Missed {
    count: usize,
    reason: Message,
}

fn original_error(error: Message) -> Message {
    match error {
        Message::NotFound => Message::Label("mail.offline.unavailable"),
        Message::Conflict => Message::Label("mail.offline.busy"),
        other => other,
    }
}

impl Progress {
    fn failed(&mut self, account: AccountId, error: Message) {
        let error = original_error(error);
        let missed = self.failures.entry(account).or_insert_with(|| Missed {
            count: 0,
            reason: error.clone(),
        });
        missed.count += 1;
        if pause_account(&error) {
            missed.reason = error;
        }
    }

    fn paused(&self, account: AccountId) -> bool {
        self.failures
            .get(&account)
            .is_some_and(|missed| pause_account(&missed.reason))
    }

    fn skip(&mut self, account: AccountId) {
        if let Some(missed) = self.failures.get_mut(&account) {
            self.checked += 1;
            missed.count += 1;
        }
    }

    fn label(&self) -> String {
        if self.running {
            nsh_core::t!(
                "mail.offline.progress",
                count = self.checked,
                total = self.goal
            )
        } else {
            let key = if self.stop && self.checked < self.goal {
                "mail.offline.stopped"
            } else if self.saved == 1 {
                "mail.offline.finished_one"
            } else {
                "mail.offline.finished"
            };
            nsh_core::t!(key, count = self.saved, size = format_file_size(self.bytes))
        }
    }
}

#[derive(Clone, Copy)]
struct Batch {
    store: Store,
    owner: Owner,
    rows: Signal<Rc<Vec<MailOriginal>>>,
    small: Signal<bool>,
    progress: Signal<Progress>,
}

fn pause_account(error: &Message) -> bool {
    matches!(
        error,
        Message::Unavailable(_)
            | Message::Unauthenticated
            | Message::Certificate(_)
            | Message::RateLimited
            | Message::NotReady
            | Message::OverQuota(_)
    )
}

impl Batch {
    fn start(self) {
        if self.progress.with_untracked(|p| p.running) {
            return;
        }
        let rows = self.rows.get_untracked();
        let small = self.small.get_untracked();
        let goal = Estimate::for_rows(&rows, small).pending;
        if goal == 0 {
            return;
        }
        self.progress.set(Progress {
            running: true,
            goal,
            ..Progress::default()
        });
        self.store.run_operation(async move {
            let mut saved = HashSet::new();
            for row in rows.iter().filter(|row| include(row, small)) {
                // The current fetch may finish after close. Never start a
                // second one for a dismissed dialog, even after reopening.
                if !self.owner.is_live() || self.progress.with_untracked(|p| p.stop) {
                    break;
                }
                if self.progress.with_untracked(|p| p.paused(row.account)) {
                    self.progress.update(|p| p.skip(row.account));
                    continue;
                }
                let result = self.store.download_original(row).await;
                if !self.owner.is_live() {
                    return;
                }
                self.progress.update(|p| {
                    p.checked += 1;
                    match result {
                        Ok(len) => {
                            saved.insert(row.message);
                            p.saved += 1;
                            p.bytes = p.bytes.saturating_add(len);
                        }
                        Err(error) => p.failed(row.account, error),
                    }
                });
            }
            if !self.owner.is_live() {
                return;
            }
            drop(rows);
            // Hold the original batch across retries. A folder retry must
            // never silently extend to the next 50 while offline or metered.
            batch(|| {
                self.rows.update(|rows| {
                    for row in Rc::make_mut(rows) {
                        row.local |= saved.contains(&row.message);
                    }
                });
                self.progress.update(|p| p.running = false);
            });
        });
    }
}

impl Batch {
    fn subject(self, folder: Option<MailboxId>) -> String {
        if let Some(id) = folder {
            return self.store.managed_folder(id).map_or_else(
                || nsh_core::t!("mail.offline.changed"),
                |folder| {
                    nsh_core::t!(
                        "mail.offline.folder",
                        name = crate::nav::folder_display_name(&folder),
                        account = self.store.folder_account_address(folder.account)
                    )
                },
            );
        }
        self.rows.with(|rows| {
            let accounts: HashSet<_> = rows.iter().map(|row| row.account).collect();
            let key = if accounts.len() == 1 {
                "mail.offline.selection_one"
            } else {
                "mail.offline.selection"
            };
            nsh_core::t!(key, count = rows.len(), accounts = accounts.len())
        })
    }

    fn view(
        self,
        folder: Option<MailboxId>,
        close: impl Fn() + Copy + 'static,
        reload: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let estimate = computed(move || {
            self.rows
                .with(|rows| Estimate::for_rows(rows, self.small.get()))
        });
        let busy = computed(move || self.progress.with(|p| p.running));
        let empty = self.rows.with_untracked(|rows| rows.is_empty());
        let may_have_more = folder.is_some()
            && self
                .rows
                .with_untracked(|rows| u32::try_from(rows.len()) == Ok(ORIGINALS_PER_FOLDER));
        let complete = move || estimate.with(|e| e.excluded == 0 && e.pending == 0);
        let filtered = folder.is_some() && self.small.get_untracked();
        let next = move || may_have_more && estimate.with(|e| e.pending == 0);
        let can_filter = !filtered
            && (may_have_more
                || self.rows.with_untracked(|rows| {
                    rows.iter().any(|row| !row.local && !include(row, true))
                }));
        let ready = move || {
            let key = if filtered && !may_have_more {
                "mail.offline.small_ready"
            } else if empty {
                "mail.offline.folder_ready"
            } else if may_have_more {
                "mail.offline.batch_ready"
            } else {
                "mail.offline.ready"
            };
            nsh_core::t!(key)
        };
        let summary = ui::dialog_body()
            .gap_3()
            .child(ui::caption(move || self.subject(folder)))
            .child(folder.is_some().then(|| {
                ui::note(move || {
                    let key = if filtered {
                        "mail.offline.filtered"
                    } else {
                        "mail.offline.folder_hint"
                    };
                    nsh_core::t!(key, count = ORIGINALS_PER_FOLDER)
                })
            }))
            .child(filtered.then(|| {
                ui::button(Variant::Outline, tr("mail.offline.all_sizes"))
                    .disabled(busy)
                    .on_press(move || {
                        self.small.set(false);
                        reload();
                    })
            }))
            .child((!empty).then(|| ui::caption(move || estimate.get().description())))
            .child(when(complete, move || ui::note(ready)))
            .child(when(
                move || !complete(),
                move || {
                    view()
                        .gap_2()
                        .child(ui::note(tr("mail.offline.hint")))
                        .child(can_filter.then(|| {
                            ui::switch_row(
                                "mail.offline.small",
                                Some("mail.offline.small_hint"),
                                move || self.small.get(),
                                move |value| self.small.set(value),
                            )
                            .disabled(busy)
                        }))
                },
            ))
            .child(when(
                move || self.progress.with(|p| p.goal > 0),
                move || self.status(),
            ))
            .child(when(
                move || busy.get(),
                || ui::note(tr("mail.offline.close_hint")),
            ));
        let actions = view()
            .flex_row()
            .items_center()
            .flex_wrap()
            .flex_1()
            .gap_2()
            .child(when(
                move || !busy.get() && (self.progress.with(|p| !p.failures.is_empty()) || next()),
                move || {
                    ui::button(Variant::Outline, move || {
                        if next() && self.small.get() {
                            nsh_core::t!("mail.offline.next_small")
                        } else if next() {
                            nsh_core::t!("mail.offline.next")
                        } else {
                            nsh_core::t!("mail.offline.check")
                        }
                    })
                    .on_press(reload)
                },
            ))
            .child(view().flex_1())
            .child(when(
                move || !busy.get(),
                move || ui::button(Variant::Outline, tr("mail.offline.done")).on_press(close),
            ))
            .child(when(
                move || busy.get(),
                move || {
                    ui::button(Variant::Outline, move || {
                        if self.progress.with(|p| p.stop) {
                            nsh_core::t!("mail.offline.stopping")
                        } else {
                            nsh_core::t!("mail.offline.stop")
                        }
                    })
                    .disabled(move || self.progress.with(|p| p.stop))
                    .on_press(move || self.progress.update(|p| p.stop = true))
                },
            ))
            .child(when(
                move || !busy.get() && estimate.with(|e| e.pending > 0),
                move || {
                    ui::button(Variant::Primary, move || {
                        let key = self.progress.with(|p| {
                            if p.stop {
                                "mail.offline.resume"
                            } else if !p.failures.is_empty() {
                                "mail.offline.retry"
                            } else {
                                "mail.offline.download"
                            }
                        });
                        nsh_core::t!(key, count = estimate.get().pending)
                    })
                    .on_press(move || self.start())
                },
            ));
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(ui::dialog_title_when(
                tr("mail.offline.title"),
                // While it downloads, the footer only stops it.
                move || !busy.get(),
                close,
            ))
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .style_when(|| !ui::is_compact(), |s| s.max_h(px(440.0)))
                    .child(summary),
            )
            .child(ui::dialog_footer(actions))
    }

    fn status(self) -> impl IntoElement {
        let label = move || self.progress.with(Progress::label);
        view()
            .gap_2()
            .child(ui::caption(label))
            .child(when(
                move || self.progress.with(|p| p.running),
                move || {
                    ui::progress_bar(label, move || {
                        self.progress.with(|p| {
                            let count = |n| f32::from(u16::try_from(n).unwrap_or(u16::MAX));
                            count(p.checked) * 100.0 / count(p.goal.max(1))
                        })
                    })
                },
            ))
            .child(when(
                move || self.progress.with(|p| !p.failures.is_empty()),
                move || {
                    ui::inline_error(move || {
                        self.progress.with(|p| {
                            p.failures
                                .iter()
                                .map(|(id, missed)| {
                                    let address = self.store.folder_account_address(*id);
                                    let account = if address.is_empty() {
                                        nsh_core::t!("mail.offline.removed")
                                    } else {
                                        address
                                    };
                                    let detail = nsh_core::t!(
                                        "mail.offline.missed",
                                        count = missed.count,
                                        reason = missed.reason.text()
                                    );
                                    nsh_core::t!(
                                        "mail.offline.failure",
                                        account = account,
                                        detail = detail
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    })
                },
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::MessageId;

    fn original(id: i64, size: u32, local: bool) -> MailOriginal {
        MailOriginal {
            message: MessageId::new(id),
            mailbox: MailboxId::new(1),
            account: AccountId::new(2),
            generation: 3,
            size,
            local,
        }
    }

    #[test]
    fn a_limited_connection_excludes_unknown_and_large_only_among_missing_originals() {
        let rows = [
            original(1, 0, true),
            original(2, 0, false),
            original(3, SMALL_MAX, false),
            original(4, SMALL_MAX + 1, false),
            original(5, u32::MAX, true),
        ];
        let all = Estimate::for_rows(&rows, false);
        assert_eq!(
            (all.ready, all.pending, all.excluded, all.unknown),
            (2, 3, 0, 1)
        );
        assert_eq!(all.bytes, 2 * u64::from(SMALL_MAX) + 1);
        let small = Estimate::for_rows(&rows, true);
        assert_eq!(
            (small.ready, small.pending, small.excluded, small.unknown),
            (2, 1, 2, 0)
        );
        assert_eq!(small.bytes, u64::from(SMALL_MAX));
    }

    #[test]
    fn failures_that_affect_an_entire_account_pause_it_for_this_attempt_only() {
        assert!(pause_account(&Message::RateLimited));
        assert!(pause_account(&Message::Unauthenticated));
        assert!(pause_account(&Message::Unavailable(String::new())));
        assert!(!pause_account(&Message::NotFound));
        assert!(!pause_account(&Message::Conflict));
    }

    #[test]
    fn one_original_changing_does_not_pause_the_account_or_hide_other_accounts() {
        let mut progress = Progress::default();
        let a = AccountId::new(3);
        let b = AccountId::new(4);
        progress.failed(a, Message::NotFound);
        assert!(!progress.paused(a));
        assert_eq!(
            progress.failures.get(&a).map(|item| &item.reason),
            Some(&Message::Label("mail.offline.unavailable"))
        );
        progress.failed(b, Message::Conflict);
        assert_eq!(
            progress.failures.get(&b).map(|item| &item.reason),
            Some(&Message::Label("mail.offline.busy"))
        );
        progress.failed(a, Message::RateLimited);
        assert!(progress.paused(a));
        assert!(!progress.paused(b));
        progress.skip(a);
        assert_eq!(
            progress.failures.get(&a).map(|m| (m.count, &m.reason)),
            Some((3, &Message::RateLimited))
        );
    }
}
