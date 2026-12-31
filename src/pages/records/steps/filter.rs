//! Search only the checklist being edited. Results are positions in the
//! full draft so hidden actions retain their order, owners and completion.

use super::{TaskStep, Variant, tr, ui};
use nsh_core::{geometry::percentage, prelude::*};

const EXPAND_AT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    All,
    Open,
    Unassigned,
    Done,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::All => "office.action_filter.all",
            Self::Open => "office.action_filter.open",
            Self::Unassigned => "office.action_filter.unassigned",
            Self::Done => "office.action_filter.done",
        }
    }

    fn includes(self, item: &TaskStep) -> bool {
        match self {
            Self::All => true,
            Self::Open => !item.done,
            Self::Unassigned => !item.done && item.person.trim().is_empty(),
            Self::Done => item.done,
        }
    }
}

fn matching(rows: &[TaskStep], status: Status, term: &str) -> Vec<usize> {
    let terms = term.trim().to_lowercase();
    rows.iter()
        .enumerate()
        .filter(|(_, item)| status.includes(item))
        .filter(|(_, item)| {
            if terms.is_empty() {
                return true;
            }
            let title = item.title.to_lowercase();
            let owner = item.person.to_lowercase();
            terms
                .split_whitespace()
                .all(|word| title.contains(word) || owner.contains(word))
        })
        .map(|(index, _)| index)
        .collect()
}

#[derive(Clone, Copy)]
pub(super) struct Filters {
    term: Signal<String>,
    status: Signal<Status>,
    expanded: Signal<bool>,
}

impl Filters {
    pub(super) fn new() -> Self {
        Self {
            term: signal(String::new()),
            status: signal(Status::All),
            expanded: signal(false),
        }
    }

    pub(super) fn active(self) -> bool {
        self.status.get() != Status::All || self.term.with(|s| !s.trim().is_empty())
    }

    pub(super) fn clear(self) {
        batch(|| {
            self.term.set(String::new());
            self.status.set(Status::All);
        });
    }

    pub(super) fn visible(self, rows: Signal<Vec<TaskStep>>) -> Memo<Vec<usize>> {
        computed(move || {
            let status = self.status.get();
            self.term
                .with(|term| rows.with(|items| matching(items, status, term)))
        })
    }

    /// Reset a long scroll for a new query, but keep the reading position
    /// while checking items and when coming back from the editor.
    pub(super) fn track(self, list: ElementRef) {
        let mounted = stored(false);
        effect(move || {
            let _criteria = (self.term.get(), self.status.get());
            if mounted.replace(true) {
                list.scroll_to_index(0, percentage(0.0), px(0.0), false);
            }
        });
    }

    fn shown(self, count: usize) -> bool {
        count >= EXPAND_AT || self.expanded.get() || self.active()
    }

    pub(super) fn toggle(self, rows: Signal<Vec<TaskStep>>) -> impl IntoElement {
        dynamic(move || {
            let count = rows.with(Vec::len);
            if count >= EXPAND_AT || (count == 0 && !self.shown(count)) {
                return None;
            }
            let shown = self.shown(count);
            let button = if shown {
                ui::sized_primary_icon_button(
                    ui::ButtonSize::Md,
                    ui::Icon::Filter,
                    tr("office.action_filter.hide"),
                )
            } else {
                ui::icon_button(ui::Icon::Filter, "office.action_filter.show")
            };
            Some(button.expanded(move || Some(shown)).on_press(move || {
                batch(|| {
                    if shown {
                        self.clear();
                    }
                    self.expanded.set(!shown);
                });
            }))
        })
    }

    pub(super) fn controls(self, rows: Signal<Vec<TaskStep>>) -> impl IntoElement {
        when(
            move || self.shown(rows.with(Vec::len)),
            move || {
                let choices = [Status::All, Status::Open, Status::Unassigned, Status::Done];
                let status = ui::trailing_menu(ui::menu_button(
                    ui::ButtonSize::Sm,
                    move || nsh_core::t!(self.status.get().label()),
                    tr("office.action_filter.status"),
                ))
                .children(choices.into_iter().map(move |choice| {
                    ui::check_menu_item(
                        tr(choice.label()),
                        move || self.status.get() == choice,
                        move || self.status.set(choice),
                    )
                }));
                view()
                    .px_4()
                    .pb_2()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(view().flex_1().min_w(px(0.0)).child(ui::search_field(
                        "office.action_filter.search",
                        self.term,
                        move || self.term.with(|text| !text.is_empty()),
                        || {},
                        move || self.term.set(String::new()),
                    )))
                    .child(status)
            },
        )
    }

    pub(super) fn results(self, visible: Memo<Vec<usize>>) -> impl IntoElement {
        when(
            move || self.active(),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(ui::caption(move || {
                        nsh_core::t!("office.action_filter.shown", count = visible.with(Vec::len))
                    }))
                    .child(
                        ui::sized_button(
                            Variant::Ghost,
                            ui::ButtonSize::Sm,
                            tr("office.action_filter.reset"),
                        )
                        .on_press(move || self.clear()),
                    )
            },
        )
    }
}
