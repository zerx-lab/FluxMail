//! Sorting, selection and batch progress above the list.

use nsh_base::{ButtonElement, theme};
use nsh_core::element::after_answer;
use nsh_core::prelude::*;

use super::{
    ACTIONS, Action, Cursor, DATE, Filters, SIZE, Sort, Status, choices, muted, selection,
};
use crate::i18n::tr;
use crate::mail_security::format_file_size;
use crate::store::AttachmentBatch;
use crate::ui::button::column_button;
use crate::ui::tokens::{DISABLED_OPACITY, control_height};
use crate::ui::tooltip::tip;
use crate::ui::{
    ButtonSize, GUTTER, Icon, IconSize, Variant, cross_fade, icon, menu_item, menu_trigger,
    progress_bar, sized_button, sized_icon_label_button, trailing_menu,
};

fn sort_column(filters: Signal<Filters>, by_size: bool) -> ButtonElement {
    let (key, high, low, width) = if by_size {
        ("attachments.size", Sort::Largest, Sort::Smallest, SIZE)
    } else {
        ("attachments.time", Sort::Newest, Sort::Oldest, DATE)
    };
    let next = move || {
        if filters.with(|f| f.sort == high) {
            low
        } else {
            high
        }
    };
    let name = move || {
        tr(match next() {
            Sort::Largest => "attachments.largest",
            Sort::Smallest => "attachments.smallest",
            Sort::Newest => "attachments.newest",
            Sort::Oldest => "attachments.oldest",
        })()
    };
    let active = move || filters.with(|f| !f.recent && (f.sort == high || f.sort == low));
    column_button(tr(key), active)
        .disabled(move || filters.with(|f| f.recent))
        .test_id(if by_size {
            "attachment-sort-size"
        } else {
            "attachment-sort-date"
        })
        .w(width)
        // The label ends where the figures below it end; the arrow goes
        // before it.
        .flex_row_reverse()
        .justify_start()
        .accessibility_label(move || Some(SharedString::from(name())))
        .tooltip(tip(name, Placement::Bottom))
        .on_press(move || {
            let order = next();
            filters.update(|f| f.sort = order);
        })
        .child(when(active, move || {
            dynamic(move || {
                let glyph = if filters.with(|f| f.sort == high) {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronUp
                };
                icon(glyph, IconSize::Sm).text_color(move || theme().primary)
            })
        }))
}

/// What the header shows between the select-all box and the sort columns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Titles,
    Selection,
    Saving,
}

fn title(key: &'static str) -> Text {
    text(tr(key))
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

fn titles() -> View {
    view()
        .flex_row()
        .items_center()
        .child(title("attachments.filename").flex_1().ps_2())
        .child(title("attachments.person").w(percentage(0.19)))
        .child(title("attachments.subject").w(percentage(0.34)))
}

/// `select_all` is the checkbox beside the bar.
fn selection_bar(
    status: Status,
    act: impl Fn(Action) + Copy + 'static,
    select_all: ElementRef,
) -> View {
    let Status {
        selected,
        controls,
        busy,
        unready,
        holding,
        ..
    } = status;
    let (id, key) = if controls.picker {
        ("attachment-add-selected", "attachment_list.add")
    } else {
        ("attachment-send-selected", "attachment_list.compose")
    };
    // On desktop the button that keeps files offline is pressed beside its own
    // progress: a disabled control would lose the focus, so it stays enabled,
    // looks disabled and ignores the press.
    let desktop = is_desktop();
    let inert = move || desktop && busy.get();
    // Keep turns into Release once the files are kept: the focus goes along.
    let retain = element_ref();
    let held = stored(false);
    retain.on_focus_in(move || {
        held.replace(true);
    });
    retain.on_focus_out(move || {
        held.replace(false);
    });
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .ps_2()
        .child(
            text(move || nsh_core::t!("attachments.selected", count = selected.get()))
                .text_sm()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary),
        )
        .child(muted(move || format_file_size(controls.selected_bytes.get())).tabular_nums())
        .child(
            sized_button(Variant::Primary, ButtonSize::Sm, tr(key))
                .test_id(id)
                .disabled(move || selected.get() == 0 || busy.get())
                .on_press(move || act(Action::SendSelected)),
        )
        .child((!controls.picker).then(move || {
            dynamic(move || {
                let release = controls.retained.get();
                if held.get() {
                    after_answer(move || retain.focus());
                }
                let (id, key) = if release {
                    ("attachment-release-selected", "attachment_list.release")
                } else {
                    ("attachment-retain-selected", "attachment_list.retain")
                };
                sized_button(Variant::Outline, ButtonSize::Sm, tr(key))
                    .element_ref(&retain)
                    .test_id(id)
                    .disabled(move || selected.get() == 0 || (!desktop && busy.get()))
                    .busy(inert)
                    .opacity(move || if inert() { DISABLED_OPACITY } else { 1.0 })
                    .on_press(move || {
                        if untracked(inert) {
                            return;
                        }
                        act(if release {
                            Action::ReleaseSelected
                        } else {
                            Action::RetainSelected
                        })
                    })
            })
        }))
        .child(when(
            move || selected.get() > 0,
            move || {
                trailing_menu(menu_trigger(
                    ButtonSize::Sm,
                    Icon::More,
                    tr("attachments.organize"),
                ))
                .child(
                    menu_item(Some(Icon::Search), tr("attachments.find.open"), move || {
                        act(Action::FindInSelected)
                    })
                    .disabled(move || busy.get() || unready.get()),
                )
                .child(when(
                    move || selected.get() > 1,
                    move || {
                        menu_item(Some(Icon::Columns), tr("attachments.compare"), move || {
                            act(Action::CompareSelected)
                        })
                        .disabled(busy)
                    },
                ))
                .child(when(
                    move || !controls.picker && selected.get() == 2,
                    move || {
                        menu_item(
                            Some(Icon::FileText),
                            tr("attachments.versions.open"),
                            move || act(Action::CompareVersions),
                        )
                        .disabled(move || busy.get() || unready.get())
                    },
                ))
                .child(when(
                    move || !controls.picker && status.single_message.get(),
                    move || {
                        view()
                            .child(
                                menu_item(
                                    Some(Icon::CheckCircle),
                                    tr("organizer.task.edit"),
                                    move || act(Action::TrackTask),
                                )
                                .disabled(busy),
                            )
                            .child(
                                menu_item(
                                    Some(Icon::FileText),
                                    tr("organizer.expense.edit"),
                                    move || act(Action::TrackExpense),
                                )
                                .disabled(busy),
                            )
                    },
                ))
            },
        ))
        .child((is_desktop() && !controls.picker).then(|| {
            sized_icon_label_button(
                Variant::Outline,
                ButtonSize::Sm,
                Icon::Download,
                tr("attachments.save_selected"),
            )
            .test_id("attachment-save-selected")
            // A disabled control would lose focus if the folder dialog is cancelled.
            .disabled(move || unready.get() || holding.get())
            .on_press(move || act(Action::SaveSelected))
        }))
        .child(is_desktop().then(|| {
            sized_button(
                Variant::Ghost,
                ButtonSize::Sm,
                tr("attachments.clear_selection"),
            )
            .test_id("attachment-clear-selection")
            .disabled(move || selected.get() == 0)
            .on_press(move || {
                act(Action::ClearSelection);
                // The button goes quiet; the keyboard stays with the choosing.
                select_all.focus();
            })
        }))
}

fn batch_bar(
    batch: Memo<Option<AttachmentBatch>>,
    cancel: ElementRef,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let label = move || {
        batch.with(|batch| match batch {
            Some(batch) if batch.stopping => nsh_core::t!("attachments.stopping"),
            Some(batch) => nsh_core::t!(
                "attachments.saving",
                saved = batch.saved,
                total = batch.total
            ),
            None => String::new(),
        })
    };
    let percent = move || {
        batch.with(|batch| {
            let percent = batch.and_then(|b| b.finished.saturating_mul(100).checked_div(b.total));
            percent.map_or(0.0, |p| u8::try_from(p).map_or(100.0, f32::from))
        })
    };
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .ps_2()
        .child(
            text(label)
                .test_id("attachment-save-progress")
                .text_sm()
                .tabular_nums()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            view()
                .flex_1()
                .max_w(px(240.0))
                .child(progress_bar(label, percent)),
        )
        .child(
            sized_button(Variant::Ghost, ButtonSize::Sm, tr("common.cancel"))
                .element_ref(&cancel)
                .test_id("attachment-save-cancel")
                // It stays enabled, and so keeps the focus, once it is
                // pressed. The label says that the batch is stopping.
                .on_press(move || act(Action::CancelSave)),
        )
}

/// The line over the rows. It also stands alone, for as long as a batch
/// runs: its progress and Cancel do not depend on what the search finds.
pub(crate) fn columns(
    status: Status,
    filters: Signal<Filters>,
    cursor: Cursor,
    act: impl Fn(Action) + Copy + 'static,
) -> View {
    let Status {
        selected,
        all,
        batch,
        present,
        ..
    } = status;
    let head = view()
        .element_ref(&cursor.beside())
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .px(GUTTER)
        .border_b_1()
        .border_color(move || theme().border);
    let select = move || {
        selection(
            "attachment-select-all",
            tr("attachments.select_all"),
            move || all.get(),
            move || selected.get() > 0 && !all.get(),
            move || act(Action::SelectAll),
        )
        .disabled(move || !present.get())
    };
    if !is_desktop() {
        return head
            .min_h(control_height())
            .justify_between()
            .child(
                when(
                    move || status.controls.selecting.get(),
                    move || {
                        view()
                            .flex_1()
                            .flex_row()
                            .items_center()
                            .child(select())
                            .child(selection_bar(status, act, element_ref()).flex_1())
                    },
                )
                .otherwise(move || title("attachments.filename")),
            )
            .child(when(
                move || !filters.with(|f| f.recent),
                move || {
                    choices(
                        "attachments.sort",
                        &[
                            (Sort::Newest, "attachments.newest"),
                            (Sort::Oldest, "attachments.oldest"),
                            (Sort::Largest, "attachments.largest"),
                            (Sort::Smallest, "attachments.smallest"),
                        ],
                        move || filters.with(|f| f.sort),
                        move |v| filters.update(|f| f.sort = v),
                    )
                },
            ));
    }
    let head_kind = computed(move || {
        if batch.with(Option::is_some) {
            Head::Saving
        } else if status.controls.picker || selected.get() > 0 {
            Head::Selection
        } else {
            Head::Titles
        }
    });
    let (bar, select_all, cancel) = (element_ref(), element_ref(), element_ref());
    let within = stored(false);
    bar.on_focus_in(move || {
        within.replace(true);
    });
    bar.on_focus_out(move || {
        within.replace(false);
    });
    head.py_1()
        .child(select().element_ref(&select_all))
        .child(
            view()
                .element_ref(&bar)
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .child(dynamic(move || {
                    let head = head_kind.get();
                    // The control that had the focus goes with its bar. What
                    // the person needs next takes over, once it is built.
                    if within.get() {
                        let next = if head == Head::Saving {
                            cancel
                        } else {
                            select_all
                        };
                        after_answer(move || next.focus());
                    }
                    let content = match head {
                        Head::Titles => titles(),
                        Head::Selection => selection_bar(status, act, select_all),
                        Head::Saving => batch_bar(batch, cancel, act),
                    };
                    cross_fade(content).flex_1().min_w(px(0.0))
                })),
        )
        .child(sort_column(filters, true))
        .child(sort_column(filters, false))
        .child((!status.controls.picker).then(|| view().w(ACTIONS).flex_shrink_0()))
}
