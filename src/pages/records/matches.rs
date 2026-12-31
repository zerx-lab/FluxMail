//! Read-only comparison in the receipt form. Keep the person's draft in
//! its own fields and look up one other current receipt at a time.

use fluxmail_proto::{
    AccountId, Expense, ExpenseFilter, ExpenseStatus, MessageId, OrganizerItem, OrganizerQuery,
    OrganizerView,
};
use nsh_core::prelude::*;

use super::{Fields, amount_text, date_text, expense_label, step_back};
use crate::{
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) fn review(
    store: Store,
    account: AccountId,
    message: MessageId,
    fields: Fields,
    busy: Signal<bool>,
) -> impl IntoElement {
    let number = computed(move || {
        if fields.expense.get() == ExpenseStatus::Ignored {
            return None;
        }
        fields.number.with(|text| {
            if text.trim().chars().count() > 128 {
                return None;
            }
            let key = Expense::number_key(text);
            (!key.is_empty()).then_some(key)
        })
    });
    // Replacing a lookup for a new number immediately hides the old
    // result, cancels its debounce and starts over at the first receipt.
    dynamic(move || {
        let key = number.get()?;
        Some(untracked(|| {
            lookup(store, account, message, key, busy).into_element()
        }))
    })
}

fn lookup(
    store: Store,
    account: AccountId,
    message: MessageId,
    number: String,
    busy: Signal<bool>,
) -> impl IntoElement {
    let selected_number = stored(number.clone());
    let expanded = signal(false);
    let cursors = signal(Vec::new());
    let reader = resource(
        move || {
            Some((
                store.mail_revision(),
                cursors.with(|stack| stack.last().copied()),
            ))
        },
        move |(_, after), _| {
            let request = OrganizerQuery {
                view: OrganizerView::Expenses(ExpenseFilter::SameNumber { except: message }),
                account: Some(account),
                text: number.clone(),
                dated: None,
                after,
                limit: 1,
            };
            async move {
                if after.is_none() {
                    timer(ui::TYPING_PAUSE).await;
                }
                let page = store.organizer_page(request).await?;
                step_back(cursors, &page, 1);
                Ok::<_, Message>(page)
            }
        },
    );
    // The database cursor advances by message. Visit all its matching
    // invoices before changing pages, and land on the last one on Back.
    let invoice = signal(Some(0_usize));
    let positions = computed(move || {
        reader.with(|page| {
            let Some(bundle) = page
                .and_then(|p| p.items.first())
                .and_then(|row| row.record.expense.as_ref())
            else {
                return Vec::new();
            };
            selected_number.with(|number| {
                bundle
                    .lines()
                    .enumerate()
                    .filter_map(|(i, line)| {
                        (line.status != ExpenseStatus::Ignored
                            && Expense::number_key(&line.number) == *number)
                            .then_some(i)
                    })
                    .collect()
            })
        })
    });
    let index = move || {
        let last = positions.with(Vec::len).saturating_sub(1);
        invoice.get().map_or(last, |i| i.min(last))
    };
    let messages = move || reader.with(|page| page.map_or(0, |page| page.rows));
    let count =
        move || reader.with(|page| page.map_or(0, |page| page.matching_receipts.max(page.rows)));
    let locked = move || busy.get() || reader.loading();
    let next = move || reader.with(|page| page.and_then(|v| v.next));
    let previous = move || {
        let i = untracked(index);
        if i > 0 {
            invoice.set(Some(i - 1));
        } else if !cursors.with_untracked(Vec::is_empty) {
            batch(|| {
                invoice.set(None);
                cursors.update(|stack| {
                    stack.pop();
                });
            });
        }
    };
    let advance = move || {
        let i = untracked(index) + 1;
        if i < positions.with_untracked(Vec::len) {
            invoice.set(Some(i));
        } else if let Some(cursor) = untracked(next) {
            batch(|| {
                invoice.set(Some(0));
                cursors.update(|stack| stack.push(cursor));
            });
        }
    };
    dynamic(move || {
        if reader.error().is_some() {
            return Some(
                ui::retry_state("organizer.matches.failed", move || reader.refetch())
                    .into_element(),
            );
        }
        if count() == 0 {
            return None;
        }
        Some(
            view()
                .gap_2()
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                        if expanded.get() {
                            nsh_core::t!("organizer.matches.hide")
                        } else {
                            nsh_core::t!("organizer.matches.review", count = count())
                        }
                    })
                    .disabled(locked)
                    .on_press(move || expanded.update(|open| *open = !*open)),
                )
                .child(when(
                    move || expanded.get(),
                    move || {
                        view()
                            .test_id("matching-receipts")
                            .gap_1()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .child(view().flex_1().min_w(px(0.0)).child(ui::group_heading(
                                        move || {
                                            let current = cursors.with(Vec::len) + 1;
                                            if count() == messages()
                                                && positions.with(Vec::len) <= 1
                                            {
                                                nsh_core::t!(
                                                    "organizer.matches.position",
                                                    current = current,
                                                    count = messages()
                                                )
                                            } else {
                                                nsh_core::t!(
                                                    "organizer.matches.invoices",
                                                    current = current,
                                                    messages = messages(),
                                                    invoice = index() + 1,
                                                    count = positions.with(Vec::len)
                                                )
                                            }
                                        },
                                    )))
                                    .child(when(
                                        move || count() > 1 || positions.with(Vec::len) > 1,
                                        move || {
                                            view()
                                                .flex_row()
                                                .gap_1()
                                                .child(
                                                    ui::icon_button(
                                                        Icon::ChevronLeft,
                                                        "organizer.matches.previous",
                                                    )
                                                    .disabled(move || {
                                                        locked()
                                                            || index() == 0
                                                                && cursors.with(Vec::is_empty)
                                                    })
                                                    .on_press(previous),
                                                )
                                                .child(
                                                    ui::icon_button(
                                                        Icon::ChevronRight,
                                                        "organizer.matches.next",
                                                    )
                                                    .disabled(move || {
                                                        locked()
                                                            || index() + 1
                                                                >= positions.with(Vec::len)
                                                                && next().is_none()
                                                    })
                                                    .on_press(advance),
                                                )
                                        },
                                    )),
                            )
                            .child(ui::note(move || {
                                if reader.loading() {
                                    return nsh_core::t!("mail.loading");
                                }
                                let line = positions.with(|v| v.get(index()).copied());
                                reader.with(|page| {
                                    page.and_then(|page| page.items.first())
                                        .and_then(|row| {
                                            let receipt =
                                                row.record.expense.as_ref()?.line(line?)?;
                                            Some(details(row, receipt))
                                        })
                                        .unwrap_or_default()
                                })
                            }))
                    },
                ))
                .into_element(),
        )
    })
}

fn details(row: &OrganizerItem, receipt: &Expense) -> String {
    let mut parts = vec![nsh_core::t!(expense_label(receipt.status))];
    if let Some(value) = receipt.hundredths {
        parts.push(format!("{} {}", receipt.currency, amount_text(value)));
    }
    parts.push(nsh_core::t!(
        "organizer.copies.number",
        number = &receipt.number
    ));
    let mut lines = vec![parts.join(" · "), date_text(row.message.date)];
    if let Some(sender) = &row.message.from {
        lines.push(sender.address.clone());
    }
    lines.push(if row.message.subject.trim().is_empty() {
        nsh_core::t!("mail.no_subject")
    } else {
        row.message.subject.clone()
    });
    if !receipt.note.is_empty() {
        lines.push(receipt.note.clone());
    }
    lines.join("\n")
}
