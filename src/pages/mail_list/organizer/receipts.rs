//! Review the receipts selected on the current page. No conversion, OCR or
//! matching by amount alone. Similar references are a warning, never a merge.

use super::Center;
use crate::{
    i18n::tr,
    pages::records,
    store::Message,
    ui::{self, ButtonSize, Icon},
};
use fluxmail_proto::{Expense, ExpenseStatus, OrganizerItem};
use jiff::{Span, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;
use std::collections::{BTreeMap, HashSet};

/// Half-open local month. The lengths of its first and last days may vary.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Month {
    first: Date,
    pub(super) range: (i64, i64),
}

impl Month {
    fn from(date: Date, zone: &TimeZone) -> Option<Self> {
        let first = date.first_of_month();
        let last = first.checked_add(Span::new().months(1)).ok()?;
        let start = |day: Date| {
            let instant = day.at(0, 0, 0, 0).to_zoned_datetime(zone.clone()).ok()?;
            Some(instant.timestamp().as_second())
        };
        Some(Self {
            first,
            range: (start(first)?, start(last)?),
        })
    }

    fn shift(self, months: i32) -> Option<Self> {
        Self::from(
            self.first.checked_add(Span::new().months(months)).ok()?,
            &ui::local_zone(),
        )
    }

    fn label(self) -> String {
        self.first
            .strftime(&nsh_core::t!("calendar.format.month_year"))
            .to_string()
    }
}

pub(super) fn period(state: Center) -> impl IntoElement {
    let current =
        ui::now(ui::local_zone()).and_then(|now| Month::from(now.date(), &ui::local_zone()));
    let choose = move |month| {
        if !state.busy.get_untracked() {
            batch(|| {
                state.month.set(month);
                state.search();
            });
        }
    };
    let adjacent = move |delta| {
        state
            .month
            .get()
            .or(current)
            .and_then(|month| month.shift(delta))
    };
    let step = move |delta, icon, key| {
        ui::icon_button(icon, key)
            .disabled(move || state.busy.get() || adjacent(delta).is_none())
            .on_press(move || {
                if let Some(month) = untracked(|| adjacent(delta)) {
                    choose(Some(month));
                }
            })
    };
    let menu = ui::menu(
        ui::menu_button(
            ButtonSize::Sm,
            move || {
                state
                    .month
                    .get()
                    .map_or_else(|| nsh_core::t!("organizer.all_months"), Month::label)
            },
            tr("organizer.month"),
        ),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("organizer.all_months"),
            move || state.month.get().is_none(),
            move || choose(None),
        )
        .disabled(state.busy),
    )
    .children((0..12).filter_map(move |offset| {
        let month = current?.shift(-offset)?;
        Some(
            ui::check_menu_item(
                move || month.label(),
                move || state.month.get() == Some(month),
                move || choose(Some(month)),
            )
            .disabled(state.busy),
        )
    }));
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(step(-1, Icon::ChevronLeft, "organizer.earlier_month"))
        .child(view().flex_1().min_w(px(0.0)).child(menu))
        .child(step(1, Icon::ChevronRight, "organizer.later_month"))
}

#[derive(Default)]
pub(super) struct Review {
    totals: BTreeMap<String, u64>,
    missing: usize,
    repeats: usize,
}

impl Review {
    pub(super) fn of(rows: &[OrganizerItem]) -> Self {
        Self::summarize(rows.iter().map(|row| row.record.expense.as_ref()))
    }

    fn summarize<'a>(expenses: impl IntoIterator<Item = Option<&'a Expense>>) -> Self {
        let mut held = HashSet::new();
        let mut review = Self::default();
        for expense in expenses {
            let Some(expense) = expense else {
                review.missing += 1;
                continue;
            };
            if let Some(amount) = expense.hundredths {
                // Each of at most PAGE records holds at most 14 decimal digits.
                *review.totals.entry(expense.currency.clone()).or_default() += amount;
            } else {
                review.missing += 1;
            }
            let reference = expense.number.trim();
            if !reference.is_empty() && !held.insert(reference.to_ascii_uppercase()) {
                review.repeats += 1;
            }
        }
        review
    }

    pub(super) fn repeated(&self) -> bool {
        self.repeats > 0
    }

    pub(super) fn text(&self) -> String {
        let mut fields = Vec::new();
        if self.repeated() {
            fields.push(nsh_core::t!("organizer.duplicate", count = self.repeats));
        }
        if self.missing > 0 {
            fields.push(nsh_core::t!("organizer.no_amount", count = self.missing));
        }
        fields.extend(
            self.totals
                .iter()
                .map(|(currency, amount)| format!("{currency} {}", records::amount_text(*amount))),
        );
        fields.join(" · ")
    }
}

pub(super) fn summary(state: Center) -> impl IntoElement {
    let review = computed(move || Review::of(&state.selected()).text());
    ui::caption(move || review.get()).truncate()
}

pub(super) fn status_menu(
    state: Center,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    ui::trailing_menu(ui::menu_trigger(
        ButtonSize::Sm,
        Icon::More,
        tr("organizer.status_menu"),
    ))
    .children(
        [
            ExpenseStatus::Pending,
            ExpenseStatus::Submitted,
            ExpenseStatus::Reimbursed,
            ExpenseStatus::Ignored,
        ]
        .into_iter()
        .map(move |status| {
            ui::menu_item(None, tr(records::expense_label(status)), move || {
                if disabled() {
                    return;
                }
                let rows = untracked(|| state.selected());
                if rows.is_empty() {
                    return;
                }
                state.start();
                state.store.run_operation(async move {
                    state.finish(change(state, rows, status).await);
                });
            })
            .disabled(disabled)
        }),
    )
}

async fn change(
    state: Center,
    rows: Vec<OrganizerItem>,
    status: ExpenseStatus,
) -> Result<bool, Message> {
    let review = Review::of(&rows);
    let title = nsh_core::t!(
        "organizer.set_status",
        count = rows.len(),
        status = nsh_core::t!(records::expense_label(status))
    );
    let detail = format!(
        "{}\n\n{}",
        review.text(),
        nsh_core::t!("organizer.set_hint")
    );
    if !ui::confirm_text(title, detail, "organizer.apply").await? || state.stopped() {
        return Ok(false);
    }
    let mut updated = 0;
    let mut error = None;
    for row in rows {
        if state.stopped() {
            break;
        }
        let mut next = row.record.clone();
        next.expense
            .get_or_insert_with(|| Expense {
                status,
                number: String::new(),
                hundredths: None,
                currency: String::new(),
                note: String::new(),
            })
            .status = status;
        match state
            .store
            .save_record(row.message.id, row.record, next)
            .await
        {
            Ok(()) => updated += 1,
            Err(problem) => error = Some(problem),
        }
    }
    if state.owner.is_live() {
        state
            .summary
            .set(nsh_core::t!("organizer.set_done", count = updated));
    }
    error.map_or(Ok(true), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_use_local_boundaries_across_the_spring_clock_change() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let march = Month::from(Date::constant(2026, 3, 25), &zone).unwrap();
        assert_eq!(march.first, Date::constant(2026, 3, 1));
        let april = Month::from(Date::constant(2026, 4, 1), &zone).unwrap();
        assert_eq!(march.range.1, april.range.0);
        assert_eq!(march.range.1 - march.range.0, (31 * 24 - 1) * 3600);
    }

    #[test]
    fn selected_receipts_keep_currencies_separate_and_count_repeated_references() {
        let expense = |currency: &str, number: &str, amount| Expense {
            status: ExpenseStatus::Pending,
            hundredths: amount,
            currency: currency.to_owned(),
            number: number.to_owned(),
            note: String::new(),
        };
        let rows = [
            expense("USD", "AB-01", Some(22)),
            expense("USD", " ab-01 ", Some(11)),
            expense("CNY", "", Some(450)),
            expense("", "", None),
        ];
        let summary = Review::summarize(rows.iter().map(Some).chain([None]));
        assert_eq!(summary.repeats, 1);
        assert_eq!(summary.missing, 2);
        assert_eq!(summary.totals.get("USD"), Some(&33));
        assert_eq!(summary.totals.get("CNY"), Some(&450));
    }
}
