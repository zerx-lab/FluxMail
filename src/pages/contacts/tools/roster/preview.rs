//! Resolve row numbers against the immutable table, including when a filter
//! leaves nonconsecutive rows visible.

use fluxmail_proto::{ContactRosterAction as Action, ContactRosterReview, ContactRosterRow};
use nsh_core::prelude::*;

use crate::{i18n::tr, ui};

use super::table::Sheet;

#[derive(PartialEq, Eq)]
pub(super) struct Preview {
    pub rows: Vec<ContactRosterRow>,
    pub review: ContactRosterReview,
    lines: Vec<usize>,
    additions: usize,
    updates: usize,
}

fn existing(action: Action) -> bool {
    matches!(action, Action::Fill | Action::SaveHistory)
}

fn saving(action: Action, fill: bool) -> bool {
    action == Action::Add || fill && existing(action)
}

fn reason(action: Action, fill: bool) -> &'static str {
    match action {
        Action::Add => "contacts.team.roster_add",
        Action::Fill if fill => "contacts.team.roster_update",
        Action::Fill => "contacts.team.roster_held",
        Action::SaveHistory if fill => "contacts.team.roster_save_history",
        Action::SaveHistory => "contacts.team.roster_history",
        Action::Unchanged => "contacts.team.roster_same",
        Action::Repeated => "contacts.team.roster_repeat",
        Action::Ambiguous => "contacts.team.roster_ambiguous",
        Action::Mismatch => "contacts.team.roster_mismatch",
        Action::Remote => "contacts.team.roster_remote",
        Action::Invalid => "contacts.team.roster_invalid",
        Action::Forgotten => "contacts.team.roster_forgotten",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Save,
    Skip,
}

impl Preview {
    pub fn new(sheet: &Sheet, rows: Vec<ContactRosterRow>, review: ContactRosterReview) -> Self {
        let additions = review
            .outcomes
            .iter()
            .filter(|action| **action == Action::Add)
            .count();
        let updates = review
            .outcomes
            .iter()
            .filter(|action| existing(**action))
            .count();
        Self {
            rows,
            review,
            lines: sheet.table.rows.iter().map(|row| row.line).collect(),
            additions,
            updates,
        }
    }

    pub fn count(&self, fill: bool) -> usize {
        self.additions + if fill { self.updates } else { 0 }
    }

    fn summary(&self, fill: bool) -> String {
        nsh_core::t!(
            "contacts.team.roster_summary",
            added = self.additions,
            updated = if fill { self.updates } else { 0 },
            skipped = self.rows.len().saturating_sub(self.count(fill))
        )
    }

    fn indexes(&self, filter: Filter, fill: bool) -> Vec<usize> {
        self.review
            .outcomes
            .iter()
            .enumerate()
            .filter_map(|(index, action)| {
                let show = match filter {
                    Filter::All => true,
                    Filter::Save => saving(*action, fill),
                    Filter::Skip => !saving(*action, fill),
                };
                show.then_some(index)
            })
            .collect()
    }

    fn row(&self, index: usize, fill: bool) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let action = *self.review.outcomes.get(index)?;
        let line = *self.lines.get(index)?;
        let label = nsh_core::t!(
            "contacts.team.roster_line",
            line = line,
            action = tr(reason(action, fill))()
        );
        let person = display([&row.name, &row.address]);
        let work = display([&row.organization, &row.department, &row.title]);
        Some(
            view()
                .gap_0p5()
                .py_2()
                .child(ui::caption(label))
                .child((!person.is_empty()).then(|| ui::group_heading(person)))
                .child((!work.is_empty()).then(|| ui::note(work)))
                .into_element(),
        )
    }
}

// Keep malformed spreadsheet cells from filling an entire screen or
// changing the direction of the line number and the import decision.
fn display<const N: usize>(values: [&String; N]) -> String {
    values
        .into_iter()
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .chars()
                .take(512)
                .map(|ch| {
                    if ch.is_control()
                        || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    {
                        ' '
                    } else {
                        ch
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn body(
    review: std::rc::Rc<Preview>,
    fill: Signal<bool>,
    busy: Signal<bool>,
) -> impl IntoElement {
    let updates = review.updates;
    let review = stored(review);
    let filter = signal(Filter::All);
    let shown = computed(move || review.with(|review| review.indexes(filter.get(), fill.get())));
    let list_ref = element_ref();
    effect(move || {
        if !shown.with(Vec::is_empty) {
            list_ref.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
        }
    });
    ui::dialog_body()
        .flex_1()
        .min_h(px(0.0))
        .gap_2()
        .child(ui::group_heading(move || {
            review.with(|preview| preview.summary(fill.get()))
        }))
        .child((updates > 0).then(|| {
            ui::switch_row(
                "contacts.team.roster_fill",
                Some("contacts.team.roster_fill_hint"),
                move || fill.get(),
                move |on| fill.set(on),
            )
            .disabled(busy)
        }))
        .child(
            ui::choice(
                "contacts.team.roster_filter",
                vec![
                    ui::option(Filter::All, "contacts.team.roster_all"),
                    ui::option(Filter::Save, "contacts.team.roster_saving"),
                    ui::option(Filter::Skip, "contacts.team.roster_skipping"),
                ],
                move || filter.get(),
                move |value| filter.set(value),
            )
            .disabled(move || busy.get()),
        )
        .child(when(
            move || shown.with(Vec::is_empty),
            || ui::note(tr("contacts.team.roster_none")),
        ))
        .child(
            nsh_core::element::list(
                move || shown.with(Vec::len),
                move |at| {
                    dynamic(move || {
                        let index = shown.with(|shown| shown.get(at.index()).copied())?;
                        review.with(|preview| preview.row(index, fill.get()))
                    })
                },
            )
            .keys(move || shown.get())
            .element_ref(&list_ref)
            .estimated_item_size(px(88.0))
            .flex_1()
            .min_h(px(0.0)),
        )
}
