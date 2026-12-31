//! Review the receipts selected on the current page. No conversion, OCR or
//! matching by amount alone. Similar references are a warning, never a merge.

use super::{Center, Kind};
use crate::{
    i18n::tr,
    pages::records,
    store::Message,
    ui::{self, ButtonSize, Icon},
};
use fluxmail_proto::{AccountId, Expense, ExpenseStatus, OrganizerItem};
use jiff::{Span, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;
use std::collections::{BTreeMap, HashMap, hash_map::Entry};

/// Half-open local month. The lengths of its first and last days may vary.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Month {
    first: Date,
    pub(super) range: (i64, i64),
}

impl Month {
    pub(super) fn current() -> Option<Self> {
        Self::from(ui::local_today()?, &ui::local_zone())
    }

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

    pub(super) fn label(self) -> String {
        self.first
            .strftime(&nsh_core::t!("calendar.format.month_year"))
            .to_string()
    }
}

pub(super) fn period(state: Center) -> impl IntoElement {
    // Rebuild the rolling menu only when its month or UTC bounds change.
    // Explicit selections and already open reviews own their date range.
    let current = computed(Month::current);
    dynamic(move || {
        let month = current.get();
        untracked(|| month_controls(state, month).into_element())
    })
}

fn month_controls(state: Center, current: Option<Month>) -> impl IntoElement {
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
                move || {
                    state
                        .month
                        .get()
                        .is_some_and(|chosen| chosen.first == month.first)
                },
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
        // Wide enough for every month, so the chevrons stay put.
        .child(view().min_w(px(128.0)).child(menu))
        .child(step(1, Icon::ChevronRight, "organizer.later_month"))
        .child(super::monthly::button(state))
        .child(super::history::button(state))
}

#[derive(Default)]
pub(super) struct Review {
    totals: BTreeMap<String, u64>,
    missing: usize,
    repeats: usize,
    outside: u64,
}

impl Review {
    pub(super) fn of(rows: &[OrganizerItem]) -> Self {
        Self::for_status(rows, None)
    }

    pub(super) fn totals<'a>(rows: impl Iterator<Item = &'a OrganizerItem>) -> String {
        Self::summarize(
            None,
            rows.map(|row| {
                (
                    row.message.account,
                    row.record.expense.as_ref(),
                    row.expense_matches,
                )
            }),
        )
        .amounts()
    }

    fn for_status(rows: &[OrganizerItem], status: Option<ExpenseStatus>) -> Self {
        Self::summarize(
            status,
            rows.iter().map(|row| {
                (
                    row.message.account,
                    row.record.expense.as_ref(),
                    row.expense_matches,
                )
            }),
        )
    }

    fn summarize<'a>(
        status: Option<ExpenseStatus>,
        expenses: impl IntoIterator<Item = (AccountId, Option<&'a Expense>, u32)>,
    ) -> Self {
        let restoring = status.is_some_and(|s| s != ExpenseStatus::Ignored);
        let mut held = HashMap::new();
        let mut review = Self::default();
        for (account, expense, others) in expenses {
            let Some(expense) = expense else {
                review.missing += 1;
                continue;
            };
            if let Some(amount) = expense.hundredths {
                // Each of at most 10,000 reviewed records holds at most 14 decimal digits.
                *review.totals.entry(expense.currency.clone()).or_default() += amount;
            } else {
                review.missing += 1;
            }
            let reference = Expense::number_key(&expense.number);
            let active = expense.status != ExpenseStatus::Ignored;
            if !reference.is_empty() && (active || restoring) {
                // Outside matches are active receipts only. A second row
                // being restored is a repeat, but was never in that count.
                match held.entry((account, reference)) {
                    Entry::Vacant(slot) => {
                        slot.insert(others);
                    }
                    Entry::Occupied(mut slot) => {
                        review.repeats += 1;
                        if active {
                            let rest = slot.get().saturating_sub(1);
                            slot.insert(rest);
                        }
                    }
                }
            }
        }
        review.outside = held.into_values().map(u64::from).sum();
        review
    }

    pub(super) fn warning(&self) -> Option<&'static str> {
        if self.repeats > 0 {
            Some("organizer.duplicate.title")
        } else if self.outside > 0 {
            Some("organizer.matches.export_title")
        } else {
            None
        }
    }

    pub(super) fn numbers(&self) -> String {
        let mut fields = Vec::new();
        if self.repeats > 0 {
            fields.push(nsh_core::t!("organizer.duplicate", count = self.repeats));
        }
        if self.outside > 0 {
            fields.push(nsh_core::t!(
                "organizer.matches.outside",
                count = self.outside
            ));
        }
        fields.join(" · ")
    }

    pub(super) fn amounts(&self) -> String {
        let mut fields = self
            .totals
            .iter()
            .map(|(currency, amount)| format!("{currency} {}", records::amount_text(*amount)))
            .collect::<Vec<_>>();
        if self.missing > 0 {
            fields.push(nsh_core::t!("organizer.no_amount", count = self.missing));
        }
        fields.join(" · ")
    }

    pub(super) fn text(&self) -> String {
        [self.numbers(), self.amounts()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

pub(super) fn summary(state: Center) -> impl IntoElement {
    let lines = computed(move || {
        let selected = state.selected();
        let invoices = super::invoices::rows(&selected, &state.query().view);
        let review = Review::of(&invoices);
        if ui::is_compact() && review.warning().is_some() {
            (review.amounts(), review.numbers())
        } else {
            (review.text(), String::new())
        }
    });
    view()
        .child(ui::caption(move || lines.get().0).truncate())
        .child(when(
            move || lines.with(|(_, warning)| !warning.is_empty()),
            move || ui::caption(move || lines.get().1).truncate(),
        ))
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
                if super::invoices::multiple(&rows) {
                    state
                        .issue
                        .set(Some(Message::Label("finance.invoice.single_status")));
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
    let review = Review::for_status(&rows, Some(status));
    let key = if rows.len() == 1 {
        "organizer.set_status_one"
    } else {
        "organizer.set_status"
    };
    let title = nsh_core::t!(
        key,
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
    if !state.current(Kind::Expense, &rows).await? {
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
                ..Expense::default()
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
            ..Expense::default()
        };
        let rows = [
            expense("USD", "AB-01", Some(22)),
            expense("USD", " ab-01 ", Some(11)),
            expense("CNY", "", Some(450)),
            expense("", "", None),
        ];
        let account = AccountId::new(1);
        let summary = Review::summarize(
            None,
            rows.iter()
                .map(|row| (account, Some(row), 0))
                .chain([(account, None, 0)]),
        );
        assert_eq!(summary.repeats, 1);
        assert_eq!(summary.missing, 2);
        assert_eq!(summary.totals.get("USD"), Some(&33));
        assert_eq!(summary.totals.get("CNY"), Some(&450));
    }

    #[test]
    fn outside_receipts_count_once_per_number_and_never_change_selected_amounts() {
        let first = AccountId::new(1);
        let second = AccountId::new(2);
        let row = Expense {
            status: ExpenseStatus::Submitted,
            number: "AB 12".to_owned(),
            currency: "USD".to_owned(),
            hundredths: Some(100),
            note: String::new(),
            ..Expense::default()
        };
        let ignored = Expense {
            status: ExpenseStatus::Ignored,
            ..row.clone()
        };
        let summary = Review::summarize(
            None,
            [
                (first, Some(&row), 3),
                (first, Some(&row), 3),
                (second, Some(&row), 0),
                (first, Some(&ignored), 0),
            ],
        );
        assert_eq!((summary.repeats, summary.outside), (1, 2));
        assert_eq!(summary.totals.get("USD"), Some(&400));
        let unrelated = Review::summarize(None, [(first, Some(&row), 0), (second, Some(&row), 0)]);
        assert!(unrelated.warning().is_none());
    }

    #[test]
    fn restoring_ignored_receipts_counts_repeats_without_hiding_active_peers() {
        let first = AccountId::new(1);
        let second = AccountId::new(2);
        let ignored = Expense {
            status: ExpenseStatus::Ignored,
            number: "Tx 12".to_owned(),
            currency: "USD".to_owned(),
            hundredths: Some(100),
            note: String::new(),
            ..Expense::default()
        };
        let rows = [
            (first, Some(&ignored), 2),
            (first, Some(&ignored), 2),
            (second, Some(&ignored), 0),
        ];
        assert!(Review::summarize(None, rows).warning().is_none());
        assert!(
            Review::summarize(Some(ExpenseStatus::Ignored), rows)
                .warning()
                .is_none()
        );
        for status in [
            ExpenseStatus::Pending,
            ExpenseStatus::Submitted,
            ExpenseStatus::Reimbursed,
        ] {
            let review = Review::summarize(Some(status), rows);
            assert_eq!((review.repeats, review.outside), (1, 2));
            assert_eq!(review.totals.get("USD"), Some(&300));
        }
    }
}
