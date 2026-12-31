//! Read one durable batch at a time. Choosing a person can only open a
//! new, empty-of-attachments draft, never resubmit the original mail.
use std::rc::Rc;

use fluxmail_proto::{MergeDelivery, MergeHistory, MergeStatus, OutboxId};
use nsh_core::prelude::*;

use super::{ComposeSender, Merge, Step};
use crate::{
    i18n::tr,
    nav::{Nav, ensure_nav},
    store::Message,
    ui::{self, ButtonSize, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Status(MergeStatus),
    Bounced,
    Receipt,
    Confirmed,
    Outstanding,
}

impl Filter {
    fn includes(self, row: &MergeDelivery) -> bool {
        match self {
            Self::All => true,
            Self::Status(status) => row.status == status,
            Self::Bounced => row.bounced,
            Self::Receipt => row.receipt,
            Self::Confirmed => row.confirmed_at.is_some(),
            Self::Outstanding => may_follow_up(row),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "compose.history.all",
            Self::Status(MergeStatus::Sent) => "compose.history.sent",
            Self::Status(MergeStatus::Waiting) => "compose.history.waiting",
            Self::Status(MergeStatus::Failed) => "compose.history.failed",
            Self::Status(MergeStatus::Unknown) => "compose.history.unknown",
            Self::Status(MergeStatus::Canceled) => "compose.history.canceled",
            Self::Bounced => "compose.history.bounced",
            Self::Receipt => "compose.history.receipt",
            Self::Confirmed => "compose.history.confirmed",
            Self::Outstanding => "compose.history.outstanding",
        }
    }

    const ALL: [Self; 10] = [
        Self::All,
        Self::Outstanding,
        Self::Status(MergeStatus::Sent),
        Self::Bounced,
        Self::Receipt,
        Self::Confirmed,
        Self::Status(MergeStatus::Waiting),
        Self::Status(MergeStatus::Failed),
        Self::Status(MergeStatus::Canceled),
        Self::Status(MergeStatus::Unknown),
    ];
}

fn may_follow_up(row: &MergeDelivery) -> bool {
    row.status == MergeStatus::Sent && !row.bounced && row.confirmed_at.is_none()
}

fn status(row: &MergeDelivery) -> String {
    let mut text = vec![tr(Filter::Status(row.status).label())()];
    for flag in [Filter::Bounced, Filter::Receipt, Filter::Confirmed] {
        if flag.includes(row) {
            text.push(tr(flag.label())())
        }
    }
    text.join(" · ")
}

#[derive(Clone, Copy)]
pub(super) struct History {
    nav: Nav,
    pub(super) back: Signal<Step>,
    owner: Signal<Option<ComposeSender>>,
    page: Signal<Option<Rc<MergeHistory>>>,
    trail: Signal<Vec<OutboxId>>,
    selected: Signal<Option<OutboxId>>,
    filter: Signal<Filter>,
}

impl History {
    pub(super) fn new() -> Self {
        Self {
            nav: ensure_nav(),
            back: signal(Step::Template),
            owner: signal(None),
            page: signal(None),
            trail: signal(Vec::new()),
            selected: signal(None),
            filter: signal(Filter::All),
        }
    }

    pub(super) fn clear(self) {
        self.owner.set(None);
        self.page.set(None);
        self.trail.set(Vec::new());
        self.selected.set(None);
        self.filter.set(Filter::All);
    }

    fn row(self) -> Option<MergeDelivery> {
        let id = self.selected.get()?;
        self.page
            .with(|page| page.as_ref()?.rows.iter().find(|row| row.id == id).cloned())
    }
}

impl Merge {
    pub(super) fn open_history(self, from: Step) {
        self.history.clear();
        self.history.back.set(from);
        self.history.owner.set(Some(self.sender.get_untracked()));
        self.go(Step::History);
        self.load_history(Vec::new());
    }

    fn current_history(self) -> bool {
        self.history.owner.with(|owner| {
            owner.as_ref().is_some_and(|sender| {
                self.sender
                    .with(|now| sender.account == now.account && sender.mailbox == now.mailbox)
                    && self.store.sender_current(sender)
            })
        })
    }

    fn history_error(self, error: Message) {
        self.busy.set(false);
        self.issue.set(Some(error.text().into()));
    }

    fn load_history(self, trail: Vec<OutboxId>) {
        let Some(owner) = self.history.owner.get_untracked() else {
            return;
        };
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            match self
                .store
                .merge_history(&owner, trail.last().copied())
                .await
            {
                Ok(page) if untracked(|| self.current_history()) => {
                    batch(|| {
                        self.history.trail.set(trail);
                        self.history.page.set(page.map(Rc::new));
                        self.history.selected.set(None);
                        self.history.filter.set(Filter::All);
                        self.busy.set(false);
                    });
                }
                Err(error) => self.history_error(error),
                _ => self.history_error(Message::Label("compose.mailbox.changed")),
            }
        });
    }

    /// Re-read the same batch even if a newer one was just queued elsewhere.
    async fn refresh_delivery(self, owner: &ComposeSender) -> Result<MergeDelivery, Message> {
        let stale = || Message::Label("compose.history.changed");
        let batch = self
            .history
            .page
            .with_untracked(|page| page.as_ref().map(|batch| batch.batch))
            .ok_or_else(stale)?;
        let cursor = batch.get().checked_add(1).map(OutboxId::new);
        let page = self
            .store
            .merge_history(owner, cursor)
            .await?
            .filter(|page| page.batch == batch && untracked(|| self.current_history()))
            .ok_or_else(stale)?;
        self.history.page.set(Some(Rc::new(page)));
        untracked(|| self.history.row()).ok_or_else(stale)
    }

    fn toggle_confirmation(self) {
        let Some(owner) = self.history.owner.get_untracked() else {
            return;
        };
        let Some(row) = untracked(|| self.history.row()) else {
            return;
        };
        self.issue.set(None);
        self.busy.set(true);
        self.spawn(async move {
            let changed = self.store.confirm_merge(&owner, &row).await;
            let fresh = self.refresh_delivery(&owner).await;
            self.busy.set(false);
            if let Err(error) = changed.and(fresh) {
                self.history_error(error);
            }
        });
    }

    fn start_follow_up(self) {
        let Some(owner) = self.history.owner.get_untracked() else {
            return;
        };
        self.issue.set(None);
        self.busy.set(true);
        self.spawn(async move {
            let result = async {
                let row = self.refresh_delivery(&owner).await?;
                if !may_follow_up(&row) {
                    return Err(Message::Label("compose.history.changed"));
                }
                let sender = self
                    .store
                    .compose_senders()
                    .await?
                    .into_iter()
                    .find(|sender| {
                        sender.account == owner.account
                            && sender.mailbox == owner.mailbox
                            && sender.identity == row.identity
                            && sender.address.as_str() == row.sender
                            && self.store.sender_current(sender)
                    })
                    .ok_or(Message::Label("compose.history.sender_changed"))?;
                Ok((row, sender))
            }
            .await;
            self.busy.set(false);
            match result {
                Err(error) => self.history_error(error),
                Ok((row, sender)) => {
                    let subject = nsh_core::t!("compose.history.subject", subject = row.subject);
                    let body = nsh_core::t!(
                        "compose.history.body",
                        subject = row.subject,
                        date = ui::full_date(row.queued_at)
                    );
                    self.close();
                    self.history.nav.open_merge_follow_up(
                        row.id,
                        sender,
                        row.recipient.address,
                        subject,
                        body,
                    );
                }
            }
        });
    }
}

impl Merge {
    pub(super) fn history_step(self, fill: bool) -> AnyElement {
        let page = self.history.page;
        let filter = self.history.filter;
        view()
            .min_h(px(0.0))
            .when(fill, |body| body.flex_1())
            .child(dynamic(move || {
                if !self.current_history() {
                    return Some(
                        ui::dialog_body()
                            .child(ui::inline_error(tr("compose.mailbox.changed")))
                            .into_element(),
                    );
                }
                let Some(current) = page.get() else {
                    return Some(
                        ui::dialog_body()
                            .child(ui::note(move || {
                                tr(if self.busy.get() {
                                    "compose.history.loading"
                                } else {
                                    "compose.history.empty"
                                })()
                            }))
                            .into_element(),
                    );
                };
                let first = current.rows.first()?;
                let date = ui::full_date(first.queued_at);
                let time = ui::day_time(first.queued_at);
                let sender = first.sender.clone();
                let options = Filter::ALL
                    .into_iter()
                    .map(|option| {
                        let count = current
                            .rows
                            .iter()
                            .filter(|row| option.includes(row))
                            .count();
                        let label = nsh_core::t!(
                            "compose.history.count",
                            label = tr(option.label())(),
                            count = count
                        );
                        ui::option_label(option, label.into())
                    })
                    .collect();
                let visible = computed(move || {
                    let selected = filter.get();
                    page.with(|page| {
                        page.as_ref()
                            .map(|batch| {
                                batch
                                    .rows
                                    .iter()
                                    .filter(|row| selected.includes(row))
                                    .cloned()
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    })
                });
                let rows = list(
                    move || visible.with(Vec::len),
                    move |at| {
                        let read = move |value: fn(&MergeDelivery) -> String| {
                            visible.with(|rows| rows.get(at.index()).map(value).unwrap_or_default())
                        };
                        view().px_3().child(ui::composer::recipient_choice_row(
                            move || read(|row| row.recipient.address.clone()),
                            move || read(status),
                            move || {
                                visible.with(|rows| {
                                    rows.get(at.index()).is_some_and(|row| {
                                        self.history.selected.get() == Some(row.id)
                                    })
                                })
                            },
                            move || self.busy.get(),
                            move || {
                                if let Some(id) = visible
                                    .with_untracked(|rows| rows.get(at.index()).map(|row| row.id))
                                {
                                    self.history.selected.set(Some(id));
                                    self.go(Step::Delivery);
                                }
                            },
                        ))
                    },
                )
                .keys(move || {
                    visible.with(|rows| rows.iter().map(|row| row.id.get()).collect::<Vec<_>>())
                })
                .estimated_item_size(px(48.0))
                .when(fill, |rows| rows.flex_1().min_h(px(0.0)))
                .when(!fill, |rows| {
                    rows.h(move || px((window().height.0 * 0.32).clamp(100.0, 290.0)))
                });
                Some(
                    view()
                        .min_h(px(0.0))
                        .when(fill, |body| body.flex_1())
                        .child(
                            view()
                                .px_5()
                                .pt_3()
                                .pb_2()
                                .gap_2()
                                .child(ui::caption(nsh_core::t!(
                                    "compose.history.when",
                                    date = date,
                                    time = time,
                                    sender = sender
                                )))
                                .child(ui::note(first.subject.clone()))
                                .child(ui::select(
                                    "compose.history.filter",
                                    options,
                                    move || filter.get(),
                                    move |next| filter.set(next),
                                ))
                                .child(when(
                                    move || visible.with(Vec::is_empty),
                                    || ui::note(tr("compose.history.no_match")),
                                )),
                        )
                        .child(rows)
                        .into_element(),
                )
            }))
            .into_element()
    }

    pub(super) fn history_controls(self) -> AnyElement {
        let history = self.history;
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::sized_button(
                    Variant::Outline,
                    ButtonSize::Md,
                    tr("compose.history.refresh"),
                )
                .disabled(move || self.busy.get() || !self.current_history())
                .on_press(move || self.load_history(Vec::new())),
            )
            .child(when(
                move || !history.trail.with(Vec::is_empty),
                move || {
                    ui::sized_button(
                        Variant::Outline,
                        ButtonSize::Md,
                        tr("compose.history.newer"),
                    )
                    .disabled(self.busy)
                    .on_press(move || {
                        let mut trail = history.trail.get_untracked();
                        trail.pop();
                        self.load_history(trail);
                    })
                },
            ))
            .child(when(
                move || {
                    history
                        .page
                        .with(|page| page.as_ref().is_some_and(|batch| batch.has_older))
                },
                move || {
                    ui::sized_button(
                        Variant::Outline,
                        ButtonSize::Md,
                        tr("compose.history.older"),
                    )
                    .disabled(self.busy)
                    .on_press(move || {
                        if let Some(current) = history.page.get_untracked() {
                            let mut trail = history.trail.get_untracked();
                            trail.push(current.batch);
                            self.load_history(trail);
                        }
                    })
                },
            ))
            .into_element()
    }

    pub(super) fn delivery_step(self, fill: bool) -> AnyElement {
        scroll()
            .when(fill, |body| body.flex_1().min_h(px(0.0)))
            .when(!fill, |body| {
                body.max_h(move || px(window().height.0 * 0.52))
            })
            .child(dynamic(move || {
                if !self.current_history() {
                    return Some(
                        ui::dialog_body()
                            .child(ui::inline_error(tr("compose.mailbox.changed")))
                            .into_element(),
                    );
                }
                let row = self.history.row()?;
                let display = tr(Filter::Status(row.status).label())();
                let yes = |flag| {
                    tr(if flag {
                        "compose.history.seen"
                    } else {
                        "compose.history.not_seen"
                    })()
                };
                let manual = row
                    .confirmed_at
                    .map(|at| format!("{} {}", ui::full_date(at), ui::day_time(at)))
                    .unwrap_or_else(|| tr("compose.history.no_confirmation")());
                let lines = [
                    ("compose.history.state", display),
                    (Filter::Bounced.label(), yes(row.bounced)),
                    (Filter::Receipt.label(), yes(row.receipt)),
                    (Filter::Confirmed.label(), manual),
                ];
                Some(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::caption(row.recipient.address))
                        .child(ui::note(row.subject))
                        .children(lines.into_iter().map(|(label, value)| {
                            ui::caption(nsh_core::t!(
                                "compose.history.value",
                                label = tr(label)(),
                                value = value
                            ))
                            .into_element()
                        }))
                        .child(ui::note(tr("compose.history.hint")))
                        .child((row.status == MergeStatus::Unknown).then(|| {
                            ui::inline_error(tr("compose.history.uncertain")).into_element()
                        }))
                        .into_element(),
                )
            }))
            .into_element()
    }

    pub(super) fn delivery_controls(self) -> AnyElement {
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::sized_button(Variant::Outline, ButtonSize::Md, move || {
                    tr(
                        if self
                            .history
                            .row()
                            .is_some_and(|row| row.confirmed_at.is_some())
                        {
                            "compose.history.undo"
                        } else {
                            "compose.history.confirm"
                        },
                    )()
                })
                .disabled(move || self.busy.get() || !self.current_history())
                .on_press(move || self.toggle_confirmation()),
            )
            .child(when(
                move || {
                    self.current_history() && self.history.row().as_ref().is_some_and(may_follow_up)
                },
                move || {
                    ui::sized_button(
                        Variant::Primary,
                        ButtonSize::Md,
                        tr("compose.history.draft"),
                    )
                    .disabled(self.busy)
                    .on_press(move || self.start_follow_up())
                },
            ))
            .into_element()
    }
}
