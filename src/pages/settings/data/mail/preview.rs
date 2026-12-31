//! A reviewed archive is a local, cancellable operation until explicit
//! confirmation. The file picker and final import share the same target.
use fluxmail_proto::ImportDestination;
use nsh_core::prelude::*;
use std::{collections::HashSet, sync::Arc};

use super::{Period, PickedFile, Picker, Store, Target, day, folder_label};
use crate::{
    i18n::tr,
    mail_security::{clean_invisible_text, format_file_size},
    store::{
        Message,
        import_preview::{self, Archive, Row},
    },
    ui::{self, ButtonSize, Variant},
};

#[derive(Clone, PartialEq)]
struct Review {
    target: Target,
    destination: ImportDestination,
    epoch: u64,
    archive: Arc<Archive>,
    label: String,
}

fn label(store: Store, destination: &ImportDestination) -> Option<String> {
    let folder = store.managed_folder(destination.mailbox)?;
    let parts = [
        super::super::portable_mailbox(&destination.target),
        folder_label(&folder),
    ];
    Some(clean_invisible_text(&parts.join(" · ")).replace(char::is_control, " "))
}

impl Review {
    fn current(&self, store: Store, target: Memo<Option<Target>>) -> bool {
        target.get().as_ref() == Some(&self.target)
            && store.sender_epoch(self.destination.account) == self.epoch
            && store
                .review_destination(self.destination.mailbox, &self.destination.target)
                .as_ref()
                == Some(&self.destination)
    }

    fn uploads(&self) -> &'static str {
        if self.destination.uploads {
            "data.preview.upload"
        } else {
            "data.preview.local"
        }
    }
}

pub(super) fn controls(
    store: Store,
    picker: Picker,
    target: Memo<Option<Target>>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> (ui::Setting, impl IntoElement) {
    let review = signal(None::<Review>);
    let open = move || {
        let Some(selected @ Target::Folder { id, .. }) = target.get_untracked() else {
            return;
        };
        let Some(account) = store.managed_folder(id).map(|f| f.account) else {
            picker
                .issue
                .set(Some(Message::Label("data.preview.not_configured")));
            return;
        };
        let epoch = store.sender_epoch(account);
        picker.run(async move {
            let resolved = store.transfer_mailbox(account).await?;
            let destination = store
                .review_destination(id, &resolved)
                .ok_or(Message::Label("data.preview.not_configured"))?;
            if store.sender_epoch(account) != epoch || destination.account != account {
                return Err(Message::Label("data.mail.selection.changed"));
            }
            if review.try_get().is_none() {
                return Ok(());
            }
            selected.check(store, target)?;
            let paths = file_dialog()
                .title(nsh_core::t!("data.preview.open"))
                .button_label(nsh_core::t!("data.preview.browse"))
                .open_files()
                .await
                .map_err(Message::Unavailable)?;
            if paths.is_empty() {
                return Ok(());
            }
            let files = PickedFile::all(paths);
            selected.check(store, target)?;
            let archive = import_preview::scan(files).await?;
            if review.try_get().is_none() {
                return Ok(());
            }
            let label =
                label(store, &destination).ok_or(Message::Label("data.mail.selection.changed"))?;
            let data = Review {
                target: selected,
                destination,
                epoch,
                archive,
                label,
            };
            if !data.current(store, target) {
                return Err(Message::Label("data.mail.selection.changed"));
            }
            review.set(Some(data));
            Ok(())
        });
    };
    let control = ui::setting(tr("data.preview.open"))
        .hint(tr("data.preview.hint"))
        .control(
            ui::button(Variant::Outline, tr("data.preview.browse"))
                .disabled(move || picker.blocked() || disabled())
                .on_press(open),
        );
    // Unrelated account refreshes must not rebuild the picker or lose
    // selections. React only if this review actually became stale.
    let current = computed(move || {
        review.with(|v| v.as_ref().is_some_and(|held| held.current(store, target)))
    });
    let dialog = dynamic(move || {
        let held = review.get()?;
        let valid = current.get();
        let close = move || review.set(None);
        if !valid {
            return Some(
                ui::modal(
                    tr("data.preview.open"),
                    ui::DIALOG_WIDTH,
                    ui::ModalPlacement::Adaptive,
                    close,
                    view()
                        .child(ui::dialog_header(tr("data.preview.open"), close))
                        .child(
                            ui::dialog_body()
                                .child(ui::inline_error(tr("data.mail.selection.changed"))),
                        ),
                )
                .into_element(),
            );
        }
        Some(untracked(|| {
            panel(store, target, held, review).into_element()
        }))
    });
    (control, dialog)
}

#[derive(Clone, Copy)]
struct Filters {
    text: Signal<String>,
    period: Signal<Period>,
    first: Signal<Option<i64>>,
    last: Signal<Option<i64>>,
}
impl Filters {
    fn controls(self) -> impl IntoElement {
        let date = move || self.period.get() == Period::Custom;
        ui::form()
            .row(ui::text_field("data.preview.person", self.text))
            .row(
                ui::setting(tr("data.export.period")).field(ui::select(
                    "data.export.period",
                    Period::ALL
                        .into_iter()
                        .map(|p| ui::option(p, p.label()))
                        .collect(),
                    move || self.period.get(),
                    move |v| self.period.set(v),
                )),
            )
            .row_when(date, move || {
                ui::date_time_field(
                    "data.export.period.first",
                    self.first,
                    "data.export.period.pick",
                )
                .past()
                .clearable()
                .date_only(|| true)
                .inline()
            })
            .row_when(date, move || {
                ui::date_time_field(
                    "data.export.period.last",
                    self.last,
                    "data.export.period.pick",
                )
                .past()
                .clearable()
                .after(move || self.first.get())
                .date_only(|| true)
                .inline()
            })
    }

    fn positions(self, rows: &[Row]) -> Result<Vec<usize>, Message> {
        let picked = (
            self.first.get().and_then(day),
            self.last.get().and_then(day),
        );
        let (start, end) = ui::now_seconds()
            .and_then(day)
            .and_then(|today| self.period.get().bounds(picked, today, &ui::local_zone()))
            .ok_or(Message::Label("data.export.period.invalid"))?;
        if start.zip(end).is_some_and(|(s, e)| s >= e) {
            return Err(Message::Label("data.export.period.order"));
        }
        let term = self.text.with(|s| s.trim().to_lowercase());
        Ok(rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let dated = start.is_none() && end.is_none()
                    || row
                        .date
                        .is_some_and(|d| start.is_none_or(|s| s <= d) && end.is_none_or(|e| d < e));
                (dated && (term.is_empty() || row.participants.to_lowercase().contains(&term)))
                    .then_some(index)
            })
            .collect())
    }
}

fn panel(
    store: Store,
    target: Memo<Option<Target>>,
    data: Review,
    review: Signal<Option<Review>>,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let busy = signal(false);
    let error = signal(None::<Message>);
    let held = stored(data);
    let archive = stored(held.get().archive);
    let filters = Filters {
        text: signal(String::new()),
        period: signal(Period::All),
        first: signal(None),
        last: signal(None),
    };
    let selected = signal(HashSet::<usize>::new());
    let matches = computed(move || filters.positions(&archive.get().rows));
    let visible = computed(move || matches.get().unwrap_or_default());
    let hidden = computed(move || {
        selected.with(|ids| {
            visible.with(|rows| {
                ids.len()
                    .saturating_sub(rows.iter().filter(|i| ids.contains(i)).count())
            })
        })
    });
    let counts = computed(move || {
        selected.with(|selected| {
            let bytes = archive.with(|a| a.size(selected));
            (selected.len(), bytes, bytes > archive.get().cap)
        })
    });
    let checked = computed(move || {
        visible.with(|rows| {
            !rows.is_empty() && selected.with(|ids| rows.iter().all(|n| ids.contains(n)))
        })
    });
    let toggle = move || {
        let all = checked.get_untracked();
        visible.with_untracked(|rows| {
            selected.update(|ids| {
                if all {
                    for n in rows {
                        ids.remove(n);
                    }
                } else {
                    ids.extend(rows.iter().copied());
                }
            })
        });
    };
    let blocked = move || busy.get() || store.transferring();
    let close = move || {
        if !busy.get_untracked() {
            review.set(None)
        }
    };
    let submit = move || {
        if untracked(blocked) {
            return;
        }
        let data = held.get();
        let ids = selected.get_untracked();
        if ids.is_empty() || data.archive.size(&ids) > data.archive.cap {
            return;
        }
        let detail = format!(
            "{}\n{}\n\n{}",
            data.label,
            nsh_core::t!(data.uploads()),
            nsh_core::t!(
                "data.preview.confirm_hint",
                count = ids.len(),
                hidden = hidden.get_untracked(),
                size = format_file_size(u64::try_from(data.archive.size(&ids)).unwrap_or(u64::MAX))
            )
        );
        busy.set(true);
        store.run_operation(async move {
            let answer = ui::confirm_text(
                nsh_core::t!("data.preview.confirm"),
                detail,
                "data.preview.import",
            )
            .await;
            if busy.try_get() != Some(true) {
                return;
            }
            busy.set(false);
            match answer {
                Ok(true) if data.current(store, target) && !store.transferring() => {
                    let Target::Folder { name, .. } = data.target else {
                        return;
                    };
                    review.set(None);
                    store.import_review(data.archive, ids, data.destination, data.epoch, name);
                }
                Ok(true) => error.set(Some(Message::Label("data.mail.selection.changed"))),
                Ok(false) => {}
                Err(e) => error.set(Some(e)),
            }
        });
    };
    let list = nsh_core::element::list(
        move || visible.with(Vec::len),
        move |at| {
            let index = move || visible.with(|ids| ids.get(at.index()).copied());
            let title = move || {
                archive.with(|a| {
                    index()
                        .and_then(|i| a.rows.get(i))
                        .map(|r| r.subject.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| nsh_core::t!("mail.no_subject"))
                })
            };
            let people = move || {
                archive.with(|a| {
                    index()
                        .and_then(|i| a.rows.get(i))
                        .map(|r| r.participants.clone())
                        .unwrap_or_default()
                })
            };
            let detail = move || {
                archive.with(|a| {
                    index()
                        .and_then(|i| a.rows.get(i))
                        .map(|r| {
                            let date = r
                                .date
                                .and_then(day)
                                .map(|d| d.to_string())
                                .unwrap_or_else(|| nsh_core::t!("data.preview.undated"));
                            let size =
                                format_file_size(u64::try_from(r.size()).unwrap_or(u64::MAX));
                            nsh_core::t!(
                                "data.preview.where",
                                date = date,
                                file = r.file + 1,
                                size = size
                            )
                        })
                        .unwrap_or_default()
                })
            };
            let marked = move || index().is_some_and(|i| selected.with(|v| v.contains(&i)));
            let change = move || {
                if let Some(i) = untracked(index) {
                    selected.update(|v| {
                        if !v.remove(&i) {
                            v.insert(i);
                        }
                    });
                }
            };
            view()
                .items_center()
                .flex_row()
                .gap_2()
                .px_4()
                .child(
                    ui::selection_box(
                        "preview-mail-select",
                        move || {
                            nsh_core::t!(
                                "data.preview.choose",
                                index = index().unwrap_or_default() + 1,
                                subject = title()
                            )
                        },
                        marked,
                        || false,
                        change,
                    )
                    .disabled(blocked),
                )
                .child(
                    ui::organizer_row(title, people, detail, marked, || false)
                        .disabled(blocked)
                        .on_press(change),
                )
        },
    )
    .keys(move || visible.get())
    .estimated_item_size(px(76.0))
    .flex_1()
    .min_h(px(0.0))
    .test_id("preview-mail-list");
    let content = view()
        .test_id("preview-mail-dialog")
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 780.0))),
        )
        .child(ui::dialog_header(tr("data.preview.open"), close))
        .child(
            scroll()
                .min_h(px(0.0))
                .max_h(percentage(46.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .test_id("preview-mail-filters")
                .child(
                    ui::dialog_body()
                        .gap_1()
                        .child(ui::caption(held.get().label))
                        .child(ui::note(tr(held.get().uploads())))
                        .child(filters.controls()),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_4()
                .py_1()
                .child(
                    ui::selection_box(
                        "preview-mail-all",
                        tr("data.preview.all"),
                        move || checked.get(),
                        || false,
                        toggle,
                    )
                    .disabled(move || blocked() || visible.with(Vec::is_empty)),
                )
                .child(
                    ui::caption(move || {
                        nsh_core::t!(
                            "data.preview.matches",
                            count = visible.with(Vec::len),
                            total = archive.get().rows.len()
                        )
                    })
                    .truncate()
                    .flex_1(),
                )
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("data.preview.clear"))
                        .disabled(move || blocked() || selected.with(HashSet::is_empty))
                        .on_press(move || selected.set(HashSet::new())),
                ),
        )
        .child(list)
        .child(dynamic(move || {
            let (count, size, large) = counts.get();
            if let Some(problem) = error
                .get()
                .or_else(|| matches.get().err())
                .or_else(|| large.then_some(Message::Label("data.preview.selection_limit")))
            {
                return view()
                    .px_4()
                    .child(ui::inline_error(problem.text()))
                    .into_element();
            }
            let size = format_file_size(u64::try_from(size).unwrap_or(u64::MAX));
            view()
                .px_4()
                .child(ui::caption(nsh_core::t!(
                    "data.preview.total",
                    count = count,
                    hidden = hidden.get(),
                    size = size
                )))
                .into_element()
        }))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .gap_2()
                .justify_end()
                .flex_wrap()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr("data.preview.import"))
                        .disabled(move || {
                            blocked()
                                || counts.get().0 == 0
                                || counts.get().2
                                || matches.with(Result::is_err)
                        })
                        .on_press(submit),
                ),
        ));
    ui::modal(
        tr("data.preview.open"),
        px(680.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
