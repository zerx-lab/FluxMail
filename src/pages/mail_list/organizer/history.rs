//! Inspect a saved invoice list, record real payments and prepare a
//! supplement. These local entries are independent of delivery status.
mod line;
mod supplement;

use fluxmail_proto::AccountId;
use nsh_core::prelude::*;
use std::{collections::BTreeMap, rc::Rc};

use super::Center;
use crate::{
    i18n::tr,
    pages::records,
    store::{
        Message,
        claims::{Batch, Line, Stage},
    },
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) fn button(state: Center) -> impl IntoElement {
    ui::icon_button(Icon::Clock, "finance.history.title")
        .disabled(state.busy)
        .on_press(move || {
            let account = state.account.get_untracked().or_else(|| {
                match state.store.account_ids().as_slice() {
                    [id] => Some(*id),
                    _ => None,
                }
            });
            if let Some(id) = account {
                state.issue.set(None);
                state.history.set(Some((id, state.store.sender_epoch(id))));
            } else {
                state
                    .issue
                    .set(Some(Message::Label("finance.history.account")));
            }
        })
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    List,
    Line(usize),
    Deliveries,
    Supplement,
}

#[derive(Clone, Copy)]
struct Panel {
    state: Center,
    account: AccountId,
    epoch: u64,
    page: Signal<Page>,
    batch: Signal<usize>,
    search: Signal<String>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    dynamic(move || {
        let (account, epoch) = state.history.get()?;
        let panel = Panel {
            state,
            account,
            epoch,
            page: signal(Page::List),
            batch: signal(0),
            search: signal(String::new()),
            busy: signal(false),
            error: signal(None),
        };
        Some(untracked(|| panel.dialog().into_element()))
    })
}

fn money(line: &Line, amount: u64) -> String {
    format!("{} {}", line.receipt.currency, records::amount_text(amount))
}
fn number(line: &Line) -> String {
    let key = super::handoff::line(&line.receipt.number);
    if key.is_empty() {
        nsh_core::t!("office.claim.no_number")
    } else {
        key
    }
}
fn label(line: &Line) -> String {
    if line.receipt.hundredths == Some(0) {
        return nsh_core::t!("finance.history.zero");
    }
    let status = if line.completed() {
        "finance.history.paid"
    } else if line.returned {
        "finance.history.returned"
    } else {
        "finance.history.open"
    };
    nsh_core::t!(
        "finance.history.balance",
        status = nsh_core::t!(status),
        paid = money(line, line.paid()),
        due = money(line, line.outstanding())
    )
}

fn totals(lines: &[Line]) -> String {
    let mut currencies = BTreeMap::<String, (u64, u64)>::new();
    for line in lines {
        let amounts = currencies.entry(line.receipt.currency.clone()).or_default();
        amounts.0 = amounts.0.saturating_add(line.paid());
        amounts.1 = amounts.1.saturating_add(line.outstanding());
    }
    currencies
        .into_iter()
        .map(|(currency, (paid, due))| {
            nsh_core::t!(
                "finance.history.totals",
                currency = currency,
                paid = records::amount_text(paid),
                due = records::amount_text(due)
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

impl Panel {
    fn current(self) -> bool {
        let store = self.state.store;
        store.sender_epoch(self.account) == self.epoch && store.task_scope(self.account).is_some()
    }
    fn back(self) {
        if self.busy.get_untracked() {
            return;
        }
        if self.page.get_untracked() == Page::List {
            self.state.history.set(None);
        } else {
            self.page.set(Page::List);
            self.error.set(None);
        }
    }
    fn dialog(self) -> impl IntoElement {
        ui::defer_form_sync();
        let close = move || self.back();
        let store = self.state.store;
        let title = move || {
            nsh_core::t!(match self.page.get() {
                Page::List => "finance.history.title",
                Page::Line(_) => "finance.history.invoice",
                Page::Supplement => "finance.history.supplement",
                Page::Deliveries => "finance.history.deliveries",
            })
        };
        let rows = computed(move || {
            if self.current() {
                store.claim_batches(self.account).map(|batches| {
                    let total = batches.len();
                    let index = self.batch.get().min(total.saturating_sub(1));
                    let mut current = batches.get(index).cloned();
                    // A send update must not erase a typed payment or
                    // silently replace the selected sending identity.
                    if matches!(self.page.get(), Page::Line(_) | Page::Supplement)
                        && let Some(batch) = &mut current
                        && !batch.deliveries.is_empty()
                    {
                        Rc::make_mut(batch).deliveries.clear();
                    }
                    (current, index, total)
                })
            } else {
                Err(Message::Label("finance.history.changed"))
            }
        });
        let content =
            view()
                .min_h(px(0.0))
                .style_when(ui::is_compact, |s| s.flex_1())
                .style_when(
                    || !ui::is_compact(),
                    |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 700.0))),
                )
                .child(ui::dialog_header(title, close))
                .child(view().px_5().child(
                    ui::caption(move || store.folder_account_address(self.account)).truncate(),
                ))
                .child(dynamic(move || {
                    store.claim_history_unsaved().then(|| {
                        view()
                            .px_5()
                            .gap_2()
                            .child(ui::inline_error(tr("finance.history.unsaved")))
                            .child(
                                ui::sized_button(
                                    Variant::Outline,
                                    ButtonSize::Sm,
                                    tr("finance.history.retry"),
                                )
                                .disabled(self.busy)
                                .on_press(move || {
                                    if let Err(issue) = store.retry_claim_history() {
                                        store.report("finance.history.title", issue);
                                    }
                                }),
                            )
                    })
                }))
                .child(dynamic(move || {
                    self.error
                        .get()
                        .map(|e| view().px_5().child(ui::inline_error(move || e.text())))
                }))
                .child(dynamic(move || {
                    let (current, index, total) = match rows.get() {
                        Ok(rows) => rows,
                        Err(error) => {
                            return ui::dialog_body()
                                .child(ui::inline_error(error.text()))
                                .into_element();
                        }
                    };
                    let Some(current) = current else {
                        return ui::dialog_body()
                            .child(ui::note(tr("finance.history.empty")))
                            .into_element();
                    };
                    let page = self.page.get();
                    untracked(|| {
                        let held = stored(current);
                        match page {
                            Page::List => self.list(held, index, total).into_element(),
                            Page::Line(i) => self.detail(held, i).into_element(),
                            Page::Deliveries => self.delivery(held).into_element(),
                            Page::Supplement => self.supplement(held).into_element(),
                        }
                    })
                }));
        ui::modal(
            title,
            px(640.0),
            ui::ModalPlacement::Adaptive,
            close,
            content,
        )
    }
    fn list(self, held: Stored<Rc<Batch>>, index: usize, total: usize) -> impl IntoElement {
        let data = held.get();
        let date = records::date_text(data.created);
        let stats = totals(&data.lines);
        let returned = data.lines.iter().filter(|r| r.needs_supplement()).count();
        let count = data.lines.len();
        let log_count = data.deliveries.len();
        let go = move |next| {
            batch(|| {
                self.search.set(String::new());
                self.batch.set(next);
                self.error.set(None);
            });
        };
        let remove = move || {
            let prior = held.get();
            self.busy.set(true);
            self.state.store.run_operation(async move {
                let answer = ui::confirm_destructive(
                    nsh_core::t!("finance.history.remove"),
                    "finance.history.delete",
                    "finance.history.remove",
                )
                .await;
                if self.busy.try_get() != Some(true) {
                    return;
                }
                self.busy.set(false);
                match answer {
                    Ok(true) if self.current() => {
                        if let Err(e) = self.state.store.remove_claim(&prior) {
                            self.error.set(Some(e));
                        } else {
                            go(0);
                        }
                    }
                    Err(e) => self.error.set(Some(e)),
                    _ => {}
                }
            });
        };
        let header = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                ui::caption(nsh_core::t!(
                    "finance.history.head",
                    at = index + 1,
                    total = total,
                    date = date,
                    count = count
                ))
                .flex_1(),
            )
            .child(
                ui::icon_button(Icon::ChevronLeft, "finance.history.newer")
                    .disabled(move || self.busy.get() || index == 0)
                    .on_press(move || go(index.saturating_sub(1))),
            )
            .child(
                ui::icon_button(Icon::ChevronRight, "finance.history.older")
                    .disabled(move || self.busy.get() || index + 1 >= total)
                    .on_press(move || go(index + 1)),
            )
            .child(
                ui::icon_button(Icon::Trash, "finance.history.remove")
                    .disabled(self.busy)
                    .on_press(remove),
            );
        let entries = computed(move || {
            let key = self.search.with(|s| s.trim().to_lowercase());
            held.get()
                .lines
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    (key.is_empty() || number(item).to_lowercase().contains(&key)).then_some(i)
                })
                .collect::<Vec<_>>()
        });
        let list = nsh_core::element::list(
            move || entries.with(Vec::len),
            move |at| {
                let index = move || entries.with(|ids| ids.get(at.index()).copied());
                let row = move || held.get().lines.get(index()?).cloned();
                let title = move || row().map(|r| number(&r)).unwrap_or_default();
                let amount = move || {
                    row()
                        .map(|r| money(&r, r.receipt.hundredths.unwrap_or_default()))
                        .unwrap_or_default()
                };
                let state = move || row().map(|r| label(&r)).unwrap_or_default();
                ui::organizer_row(
                    title,
                    amount,
                    state,
                    || false,
                    move || row().is_some_and(|r| r.needs_supplement()),
                )
                .disabled(self.busy)
                .on_press(move || {
                    if let Some(i) = untracked(index) {
                        self.page.set(Page::Line(i));
                    }
                })
            },
        )
        .keys(move || entries.get())
        .estimated_item_size(px(74.0))
        .flex_1()
        .min_h(px(0.0))
        .test_id("claim-history-lines");
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                ui::dialog_body()
                    .gap_1()
                    .child(header)
                    .child(ui::caption(stats).truncate())
                    .child(ui::text_field("finance.history.find", self.search)),
            )
            .child(list)
            .child(when(
                move || entries.with(Vec::is_empty),
                || ui::dialog_body().child(ui::note(tr("finance.history.no_match"))),
            ))
            .child(ui::dialog_footer(
                view()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                            nsh_core::t!("finance.history.log", count = log_count)
                        })
                        .disabled(self.busy)
                        .on_press(move || self.page.set(Page::Deliveries)),
                    )
                    .child(view().flex_1())
                    .child(
                        ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                            nsh_core::t!("finance.history.prepare", count = returned)
                        })
                        .disabled(move || self.busy.get() || returned == 0)
                        .on_press(move || self.page.set(Page::Supplement)),
                    ),
            ))
    }

    fn delivery(self, held: Stored<Rc<Batch>>) -> impl IntoElement {
        let total = held.get().deliveries.len();
        let position = signal(0_usize);
        let body = dynamic(move || {
            let at = position.get();
            let batch = held.get();
            let Some(log) = batch.deliveries.iter().rev().nth(at) else {
                return ui::note(tr("finance.history.no_sent")).into_element();
            };
            let stage = nsh_core::t!(match log.stage {
                Stage::Queued => "finance.history.queued",
                Stage::Accepted => "finance.history.accepted",
                Stage::Partial => "finance.history.partial",
                Stage::Unconfirmed => "finance.history.unconfirmed",
                Stage::Failed => "finance.history.failed",
                Stage::Returned => "finance.history.taken",
                Stage::Sent => "finance.history.sent",
                Stage::Canceled => "finance.history.cancelled",
            });
            let list = log
                .invoices
                .iter()
                .filter_map(|i| batch.lines.get(*i))
                .map(number)
                .collect::<Vec<_>>()
                .join(" · ");
            let title = if log.supplement {
                "finance.history.supplement"
            } else {
                "office.claim.subject"
            };
            view()
                .gap_3()
                .child(ui::group_heading(format!(
                    "{} · {stage}",
                    nsh_core::t!(title)
                )))
                .child(ui::caption(nsh_core::t!(
                    "finance.history.delivery",
                    id = log.outbox.get(),
                    date = records::date_text(log.queued),
                    from = log.from.clone()
                )))
                .child(ui::note(log.subject.clone()))
                .child(ui::caption(list))
                .child(ui::caption(nsh_core::t!(
                    "finance.history.files",
                    count = log.files.len()
                )))
                .child(ui::note(log.files.join("\n")))
                .child(ui::note(tr("finance.history.sent_hint")))
                .into_element()
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(ui::dialog_body().child(body)),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_row()
                    .flex_1()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("nav.back")).on_press(move || self.back()),
                    )
                    .child(view().flex_1())
                    .child(
                        ui::icon_button(Icon::ChevronLeft, "finance.history.newer_log")
                            .disabled(move || position.get() == 0)
                            .on_press(move || position.update(|i| *i = i.saturating_sub(1))),
                    )
                    .child(
                        ui::icon_button(Icon::ChevronRight, "finance.history.older_log")
                            .disabled(move || position.get() + 1 >= total)
                            .on_press(move || position.update(|i| *i += 1)),
                    ),
            ))
    }
}
