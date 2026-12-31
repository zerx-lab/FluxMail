//! A month is independent of the checks on the visible 50-message page.
//! Only a complete read of the same account, rechecked before use, may
//! become a claim. Receipt dates here are the dates of the source mail.
use std::{cell::Cell, collections::HashSet, rc::Rc};

use fluxmail_proto::{
    AccountId, Event, ExpenseFilter, ExpenseStatus, OrganizerItem, OrganizerQuery, OrganizerView,
};
use nsh_core::prelude::*;

use super::{
    Center, Section, handoff, model,
    receipts::{Month, Review},
    scope::Targets,
};
use crate::{
    i18n::tr,
    pages::records,
    store::{Message, Store},
    ui::{self, ButtonSize, Variant},
};

const PAGE: u16 = 250;
const LIMIT: usize = OrganizerQuery::MAX_MONTH_ITEMS;
const CHANGED: Message = Message::Label("organizer.matches.changed");
const PARTIAL: Message = Message::Label("finance.month.incomplete");

#[derive(Clone, PartialEq)]
enum Source {
    Month(Month),
    Checked(OrganizerQuery, Rc<Vec<OrganizerItem>>),
}

#[derive(Clone, PartialEq)]
pub(super) struct Request {
    account: AccountId,
    source: Source,
    targets: Targets,
    epoch: u64,
}

#[derive(PartialEq)]
enum Snapshot {
    Stable(String),
    Unknown,
    Changed,
}

struct Read {
    rows: Vec<OrganizerItem>,
    snapshot: Snapshot,
}

impl Request {
    fn available(&self, store: Store) -> bool {
        self.targets.current(store) && self.epoch == store.sender_epoch(self.account)
    }

    fn month_query(&self, month: &Month, limit: u32) -> OrganizerQuery {
        OrganizerQuery {
            account: Some(self.account),
            view: OrganizerView::Expenses(ExpenseFilter::All),
            text: String::new(),
            dated: Some(month.range),
            limit,
            after: None,
        }
    }

    async fn read(&self, store: Store) -> Result<Read, Message> {
        if !self.available(store) {
            return Err(CHANGED);
        }
        let month = match &self.source {
            Source::Month(month) => month,
            Source::Checked(query, expected) => {
                let page = store.organizer_page(query.clone()).await?;
                if !self.available(store)
                    || !expected.iter().all(|row| {
                        row.message.account == self.account
                            && page.items.iter().any(|new| model::same_claim(row, new))
                    })
                {
                    return Err(CHANGED);
                }
                return Ok(Read {
                    rows: expected.as_ref().clone(),
                    snapshot: Snapshot::Unknown,
                });
            }
        };
        let mut query = self.month_query(month, u32::from(PAGE));
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut total = None;
        let mut snapshot = Snapshot::Unknown;
        loop {
            if !self.available(store) {
                return Err(CHANGED);
            }
            let page = store.organizer_page(query.clone()).await?;
            if !self.available(store) {
                return Err(CHANGED);
            }
            let count = usize::try_from(page.rows).map_err(|_| PARTIAL)?;
            if count > LIMIT || page.items.is_empty() && page.next.is_some() {
                return Err(PARTIAL);
            }
            if total.replace(count).is_some_and(|prior| prior != count) {
                return Err(CHANGED);
            }
            let current = page
                .expense_snapshot
                .filter(|s| !s.is_empty())
                .map_or(Snapshot::Unknown, Snapshot::Stable);
            if query.after.is_none() {
                snapshot = current;
            } else if snapshot != current {
                snapshot = Snapshot::Changed;
            }
            for row in page.items {
                let date = row.message.date;
                if row.message.account != self.account
                    || !seen.insert(row.message.id)
                    || date < month.range.0
                    || date >= month.range.1
                    || rows.len() >= count
                {
                    return Err(CHANGED);
                }
                rows.push(row);
            }
            let Some(next) = page.next else { break };
            query.after = Some(next);
        }
        if total != Some(rows.len()) {
            return Err(PARTIAL);
        }
        Ok(Read { rows, snapshot })
    }

    async fn load(self, store: Store) -> Result<Rc<Report>, Message> {
        let Read {
            rows: raw,
            snapshot,
        } = self.read(store).await?;
        let view = match &self.source {
            Source::Month(_) => OrganizerView::Expenses(ExpenseFilter::All),
            Source::Checked(query, _) => query.view.clone(),
        };
        if raw
            .iter()
            .map(|r| {
                r.record
                    .expense
                    .as_ref()
                    .map_or(1, |e| e.additional.len() + 1)
            })
            .sum::<usize>()
            > LIMIT
        {
            return Err(PARTIAL);
        }
        let records = super::invoices::rows(&raw, &view).into_owned();
        let report = Rc::new(Report {
            request: self,
            raw,
            records,
        });
        // Only the initial review can skip its second pass. Preparing
        // a draft or exporting a reviewed report still calls check().
        if report.paged() && !matches!(snapshot, Snapshot::Stable(_)) {
            report.check(store).await?;
        }
        Ok(report)
    }
}

#[derive(PartialEq)]
pub(super) struct Report {
    request: Request,
    raw: Vec<OrganizerItem>,
    records: Vec<OrganizerItem>,
}

/// Mail list revisions are coalesced during a burst. Watch source edits
/// separately so a second edit during the one retry cannot go unnoticed.
/// A dropped resource must release its observer even if a page is in flight.
struct PageWatch {
    store: Store,
    token: u64,
    edited: Rc<Cell<bool>>,
}

impl PageWatch {
    fn new(store: Store, report: &Report) -> Self {
        let account = report.request.account;
        let ids: HashSet<_> = report.raw.iter().map(|row| row.message.id).collect();
        let edited = Rc::new(Cell::new(false));
        let flag = Rc::clone(&edited);
        let token = store.subscribe_events(move |event| {
            let touched = match event {
                // A receipt outside this month can change the reviewed
                // duplicate counts. This event carries no account or number.
                Event::MessageRecordChanged { .. } => true,
                Event::MessageRecordsImported { account: owner } => *owner == account,
                Event::MessagesRemoved { ids: gone } => gone.iter().any(|id| ids.contains(id)),
                _ => false,
            };
            if touched {
                flag.set(true);
            }
        });
        Self {
            store,
            token,
            edited,
        }
    }
}

impl Drop for PageWatch {
    fn drop(&mut self) {
        self.store.unsubscribe_event(self.token);
    }
}

impl Report {
    fn paged(&self) -> bool {
        self.raw.len() > usize::from(PAGE)
    }

    pub(super) fn available(&self, store: Store) -> bool {
        self.request.available(store)
    }

    pub(super) fn counts(&self) -> std::collections::HashMap<fluxmail_proto::MessageId, usize> {
        self.raw
            .iter()
            .filter_map(|row| {
                Some((
                    row.message.id,
                    row.record.expense.as_ref()?.additional.len() + 1,
                ))
            })
            .collect()
    }

    pub(super) fn targets(&self) -> Targets {
        self.request.targets.clone()
    }

    pub(super) async fn check(&self, store: Store) -> Result<(), Message> {
        if !self.paged() {
            return self.compare(store).await.map(|_| ());
        }
        let revision = untracked(|| store.mail_revision());
        let watch = PageWatch::new(store, self);
        let snapshot = self.compare(store).await?;
        if watch.edited.replace(false)
            || untracked(|| store.mail_revision()) != revision
            || matches!(snapshot, Snapshot::Changed)
        {
            // Page one can change while we await page two. Do one more
            // comparison, without letting unrelated mail restart it again.
            let snapshot = self.compare(store).await?;
            if matches!(snapshot, Snapshot::Changed) {
                return Err(CHANGED);
            }
            if watch.edited.replace(false) {
                // An edit event does not identify an invoice number. A
                // final token check distinguishes unrelated records from
                // a late change to the reviewed set or a cross-month match.
                let (Source::Month(month), Snapshot::Stable(token)) =
                    (&self.request.source, snapshot)
                else {
                    return Err(CHANGED);
                };
                let last = store
                    .organizer_page(self.request.month_query(month, 1))
                    .await?;
                if !self.available(store)
                    || watch.edited.get()
                    || last.expense_snapshot != Some(token)
                {
                    return Err(CHANGED);
                }
            }
        }
        Ok(())
    }

    async fn compare(&self, store: Store) -> Result<Snapshot, Message> {
        let Read {
            rows: fresh,
            snapshot,
        } = self.request.read(store).await?;
        if self.raw.len() != fresh.len()
            || !self
                .raw
                .iter()
                .zip(&fresh)
                .all(|(a, b)| model::same_claim(a, b))
        {
            return Err(CHANGED);
        }
        Ok(snapshot)
    }
}

pub(super) fn button(state: Center) -> impl IntoElement {
    ui::icon_button(ui::Icon::FileText, "finance.month.open")
        .disabled(state.busy)
        .on_press(move || {
            let account = state.account.get_untracked().or_else(|| {
                match state.store.account_ids().as_slice() {
                    [id] => Some(*id),
                    _ => None,
                }
            });
            let Some(account) = account else {
                state
                    .issue
                    .set(Some(Message::Label("finance.month.account")));
                return;
            };
            let Some(month) = state.month.get_untracked().or_else(Month::current) else {
                state
                    .issue
                    .set(Some(Message::Label("finance.month.choose")));
                return;
            };
            state.issue.set(None);
            state.monthly.set(Some(Request {
                account,
                source: Source::Month(month),
                targets: Targets::capture(state.store, [account]),
                epoch: state.store.sender_epoch(account),
            }));
        })
}

pub(super) fn checked(state: Center, rows: Vec<OrganizerItem>) {
    let Ok(account) = super::team::account(&rows) else {
        state.issue.set(Some(Message::Label("office.claim.mixed")));
        return;
    };
    state.issue.set(None);
    state.monthly.set(Some(Request {
        account,
        source: Source::Checked(untracked(|| state.query()), Rc::new(rows)),
        targets: state.guard.selected.get_untracked(),
        epoch: state.store.sender_epoch(account),
    }));
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    let available = computed(move || {
        state
            .monthly
            .with(|request| request.as_ref().is_some_and(|r| r.available(state.store)))
    });
    dynamic(move || {
        let request = state.monthly.get()?;
        if !available.get() {
            return Some(
                ui::modal(
                    tr("finance.month.open"),
                    px(400.0),
                    ui::ModalPlacement::Adaptive,
                    move || state.monthly.set(None),
                    view()
                        .child(ui::dialog_header(tr("finance.month.open"), move || {
                            state.monthly.set(None)
                        }))
                        .child(
                            ui::dialog_body()
                                .child(ui::inline_error(tr("organizer.scope_changed"))),
                        ),
                )
                .into_element(),
            );
        }
        Some(untracked(|| panel(state, request).into_element()))
    })
}

fn panel(state: Center, request: Request) -> impl IntoElement {
    ui::defer_form_sync();
    let close = move || state.monthly.set(None);
    let store = state.store;
    let account = request.account;
    let (period, title, hint) = match request.source {
        Source::Month(month) => (month.label(), "finance.month.open", "finance.month.scope"),
        Source::Checked(_, ref rows) => (
            nsh_core::t!("finance.invoice.mails", count = rows.len()),
            "finance.invoice.review",
            "finance.invoice.scope",
        ),
    };
    let load = resource(|| Some(()), move |(), _| request.clone().load(store));
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 720.0))),
        )
        .child(ui::dialog_header(tr(title), close))
        .child(
            view()
                .px_4()
                .py_1()
                .gap_1()
                .child(ui::caption(move || {
                    format!("{} · {}", period, store.folder_account_address(account))
                }))
                .child(ui::note(tr(hint))),
        )
        .child(dynamic(move || {
            if let Some(error) = load.error() {
                return ui::dialog_body()
                    .child(ui::inline_error(move || error.text()))
                    .into_element();
            }
            if let Some(report) = load.get() {
                return untracked(|| review(state, report).into_element());
            }
            ui::loading_state("mail.loading").into_element()
        }));
    ui::modal(
        tr(title),
        px(680.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Ready,
    Repeated,
    Missing,
    Submitted,
    Reimbursed,
}

fn eligible(row: &OrganizerItem) -> bool {
    row.record.expense.as_ref().is_some_and(|receipt| {
        receipt.status == ExpenseStatus::Pending
            && receipt.hundredths.is_some_and(|amount| amount > 0)
            && !receipt.currency.is_empty()
    })
}

impl Filter {
    fn matches(self, item: &OrganizerItem) -> bool {
        let receipt = item.record.expense.as_ref();
        let status = receipt.map(|r| r.status);
        match self {
            Self::All => true,
            Self::Ready => eligible(item) && item.expense_matches == 0,
            Self::Repeated => item.expense_matches > 0,
            Self::Missing => {
                receipt.is_none_or(|r| r.hundredths.is_none() || r.currency.is_empty())
            }
            Self::Submitted => status == Some(ExpenseStatus::Submitted),
            Self::Reimbursed => status == Some(ExpenseStatus::Reimbursed),
        }
    }

    fn label(self, rows: &[OrganizerItem]) -> String {
        let count = rows.iter().filter(|r| self.matches(r)).count();
        let key = match self {
            Self::All => "finance.month.all",
            Self::Ready => "finance.month.ready",
            Self::Repeated => "finance.month.duplicates",
            Self::Missing => "finance.month.missing",
            Self::Submitted => "organizer.expense.submitted",
            Self::Reimbursed => "organizer.expense.reimbursed",
        };
        format!("{} · {count}", nsh_core::t!(key))
    }
}

fn review(state: Center, report: Rc<Report>) -> impl IntoElement {
    let report = stored(report);
    let selected = signal(HashSet::<usize>::new());
    let filter = signal(Filter::All);
    let indexes = computed(move || {
        let mode = filter.get();
        report.with(|report| {
            report
                .records
                .iter()
                .enumerate()
                .filter_map(|(i, row)| mode.matches(row).then_some(i))
                .collect::<Vec<_>>()
        })
    });
    let mode = ui::menu(
        ui::menu_button(
            ButtonSize::Sm,
            move || report.with(|r| filter.get().label(&r.records)),
            tr("finance.month.filter"),
        ),
        false,
    )
    .children(
        [
            Filter::All,
            Filter::Ready,
            Filter::Repeated,
            Filter::Missing,
            Filter::Submitted,
            Filter::Reimbursed,
        ]
        .into_iter()
        .map(move |item| {
            let label = report.with(|r| item.label(&r.records));
            ui::check_menu_item(
                move || label.clone(),
                move || filter.get() == item,
                move || filter.set(item),
            )
        }),
    );
    let totals = computed(move || {
        let mode = filter.get();
        report.with(|report| Review::totals(report.records.iter().filter(|r| mode.matches(r))))
    });
    let summary = computed(move || {
        selected.with(|ids| {
            report.with(|r| {
                let amounts = Review::totals(ids.iter().filter_map(|i| r.records.get(*i)));
                nsh_core::t!(
                    "finance.month.selection",
                    count = ids.len(),
                    amounts = amounts
                )
            })
        })
    });
    let list = nsh_core::element::list(
        move || indexes.with(Vec::len),
        move |at| {
            let index = move || indexes.with(|v| v.get(at.index()).copied());
            let row = computed(move || report.with(|r| r.records.get(index()?).cloned()));
            let title = move || {
                row.with(|row| {
                    row.as_ref()
                        .map(|r| {
                            r.record
                                .expense
                                .as_ref()
                                .map(|e| e.number.clone())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| model::title(r, false))
                        })
                        .unwrap_or_default()
                })
            };
            let detail = move || {
                row.with(|row| {
                    row.as_ref()
                        .map(|r| model::detail(Section::Expenses, r, false, None))
                        .unwrap_or_default()
                })
            };
            let context = move || {
                row.with(|row| {
                    row.as_ref()
                        .map(|r| {
                            format!(
                                "{} · {}",
                                records::date_text(r.message.date),
                                model::title(r, false)
                            )
                        })
                        .unwrap_or_default()
                })
            };
            let checked = move || index().is_some_and(|i| selected.with(|set| set.contains(&i)));
            let problem = move || row.with(|r| r.as_ref().is_some_and(|v| v.expense_matches > 0));
            let disabled = move || row.with(|r| r.as_ref().is_none_or(|r| !eligible(r)));
            let toggle = move || {
                if !untracked(disabled)
                    && let Some(i) = untracked(index)
                {
                    selected.update(|ids| {
                        if !ids.remove(&i) {
                            ids.insert(i);
                        }
                    });
                }
            };
            view()
                .flex_row()
                .px_3()
                .items_center()
                .child(
                    ui::selection_box(
                        "finance-month-check",
                        move || nsh_core::t!("organizer.select", title = title()),
                        checked,
                        || false,
                        toggle,
                    )
                    .disabled(disabled),
                )
                .child(
                    ui::organizer_row(title, context, detail, checked, problem)
                        .disabled(disabled)
                        .on_press(toggle),
                )
        },
    )
    .keys(move || indexes.get())
    .estimated_item_size(px(76.0))
    .flex_1()
    .min_h(px(0.0))
    .test_id("finance-month-list");
    let choose = move || {
        selected.set(report.with(|r| {
            r.records
                .iter()
                .enumerate()
                .filter_map(|(i, row)| Filter::Ready.matches(row).then_some(i))
                .collect()
        }));
    };
    let continue_review = move || {
        let snapshot = report.get();
        let rows = selected.with_untracked(|ids| {
            snapshot
                .records
                .iter()
                .enumerate()
                .filter(|(i, row)| ids.contains(i) && eligible(row))
                .map(|(_, r)| r.clone())
                .collect::<Vec<_>>()
        });
        if !rows.is_empty() && snapshot.request.available(state.store) {
            batch(|| {
                state.monthly.set(None);
                handoff::monthly(state, rows, snapshot);
            });
        }
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .px_4()
                .py_1()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(mode)
                        .child(
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Sm,
                                tr("finance.month.pick"),
                            )
                            .on_press(choose),
                        ),
                )
                .child(ui::caption(move || totals.get()).truncate()),
        )
        .child(list)
        .child(view().px_4().py_1().child(ui::note(move || summary.get())))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .flex_wrap()
                .gap_2()
                .justify_end()
                .child(
                    ui::button(Variant::Outline, tr("finance.month.clear"))
                        .disabled(move || selected.with(HashSet::is_empty))
                        .on_press(move || selected.set(HashSet::new())),
                )
                .child(
                    ui::button(Variant::Primary, tr("office.claim.button"))
                        .test_id("finance-invoice-continue")
                        .disabled(move || selected.with(HashSet::is_empty))
                        .on_press(continue_review),
                ),
        ))
}
