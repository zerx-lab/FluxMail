//! Choose who must answer this specific message. A reply on another
//! branch or an automatic response stays on the local waiting list.
use super::{Message, Panel, Variant, tr, ui};
use fluxmail_proto::{ReplyAudience, ReplyEvidence, ReplyRecipient};
use nsh_core::{geometry::percentage, prelude::*};
use std::collections::BTreeSet;

fn answered(person: &ReplyRecipient) -> bool {
    matches!(person.evidence, ReplyEvidence::Answered(_))
}

#[derive(Clone, Copy)]
struct Form {
    panel: Panel,
    review: Stored<ReplyAudience>,
    selected: Signal<BTreeSet<String>>,
    named: Signal<bool>,
    remaining: Signal<bool>,
    due: Signal<Option<i64>>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Form {
    fn new(panel: Panel, data: ReplyAudience, busy: Signal<bool>) -> Self {
        let now = ui::now_seconds();
        let due = data
            .reminder
            .map(|item| item.due)
            .filter(|&at| now.is_some_and(|now| at > now))
            .or_else(|| now.and_then(|now| now.checked_add(86_400)));
        let existing = !data.required.is_empty();
        Self {
            panel,
            named: signal(existing || data.reminder.is_none()),
            remaining: signal(existing),
            selected: signal(data.required.iter().cloned().collect()),
            review: stored(data),
            due: signal(due),
            busy,
            error: signal(None),
        }
    }

    fn counts(self) -> (usize, usize) {
        self.selected.with(|chosen| {
            self.review.with(|data| {
                data.recipients
                    .iter()
                    .filter(|person| chosen.contains(&person.address))
                    .fold((0, 0), |(n, left), person| {
                        (n + 1, left + usize::from(!answered(person)))
                    })
            })
        })
    }

    fn can_save(self) -> bool {
        if self.busy.get()
            || !self
                .due
                .get()
                .zip(ui::now_seconds())
                .is_some_and(|(at, now)| at > now)
        {
            return false;
        }
        let (count, left) = self.counts();
        !self.named.get()
            || (left > 0
                && count <= ReplyAudience::LIMIT
                && count == self.selected.with(BTreeSet::len))
    }

    fn save(self, close: impl Fn() + Copy + 'static) {
        if !untracked(|| self.can_save() && self.panel.state.matches_mailbox()) {
            return;
        }
        let Some(due) = self.due.get_untracked() else {
            return;
        };
        let required = if self.named.get_untracked() {
            self.selected.get_untracked().into_iter().collect()
        } else {
            Vec::new()
        };
        self.busy.set(true);
        self.error.set(None);
        let expected = self.review.get();
        spawn(async move {
            let result = self
                .panel
                .store
                .require_replies(expected, due, required)
                .await;
            if self.busy.try_get() != Some(true) {
                return;
            }
            self.busy.set(false);
            match result {
                Ok(()) => close(),
                Err(error) => self.error.set(Some(error)),
            }
        });
    }

    fn person(self, person: ReplyRecipient) -> impl IntoElement {
        let status = match person.evidence {
            ReplyEvidence::Answered(_) => "office.reply_by.answered",
            ReplyEvidence::Waiting => "office.reply_by.waiting",
            ReplyEvidence::Check(_) => "office.reply_by.check",
        };
        let name = person.address;
        let selected = stored(name.clone());
        let marked = move || {
            self.selected
                .with(|chosen| selected.with(|name| chosen.contains(name)))
        };
        let check = ui::selection_box(
            "required-recipient",
            move || {
                selected.with(|address| nsh_core::t!("office.reply_by.person", address = address))
            },
            marked,
            || false,
            move || {
                if self.busy.get_untracked() {
                    return;
                }
                let address = selected.get();
                self.selected.update(|set| {
                    if !set.remove(&address) && set.len() < ReplyAudience::LIMIT {
                        set.insert(address);
                    }
                });
            },
        )
        .disabled(move || {
            self.busy.get()
                || (!marked() && self.selected.with(BTreeSet::len) >= ReplyAudience::LIMIT)
        });
        view()
            .px_5()
            .py_2()
            .flex_row()
            .items_center()
            .gap_2()
            .child(check)
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_1()
                    .child(ui::caption(name))
                    .child(ui::note(tr(status))),
            )
    }

    fn people(self) -> impl IntoElement {
        let available = self.review.with(|data| data.recipients.is_empty());
        let indices = computed(move || {
            self.review.with(|data| {
                let only = self.remaining.get();
                self.selected.with(|set| {
                    data.recipients
                        .iter()
                        .enumerate()
                        .filter(|(_, person)| {
                            !only || set.contains(&person.address) && !answered(person)
                        })
                        .map(|(i, _)| i)
                        .collect::<Vec<_>>()
                })
            })
        });
        let list = nsh_core::element::list(
            move || indices.with(Vec::len),
            move |at| {
                dynamic(move || {
                    let i = indices.with(|values| values.get(at.index()).copied())?;
                    let person = self.review.with(|data| data.recipients.get(i).cloned())?;
                    Some(self.person(person))
                })
            },
        )
        .keys(move || indices.get())
        .estimated_item_size(px(64.0))
        .flex_1()
        .min_h(px(0.0))
        .test_id("required-recipients");
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_1()
            .child(
                view()
                    .px_5()
                    .gap_1()
                    .child(ui::switch_row(
                        "office.reply_by.left",
                        None,
                        move || self.remaining.get(),
                        move |value| self.remaining.set(value),
                    ))
                    .child(ui::caption(move || {
                        let (count, left) = self.counts();
                        if available {
                            tr("office.reply_by.none")()
                        } else if count != self.selected.with(BTreeSet::len) {
                            tr("office.reply_by.changed")()
                        } else {
                            nsh_core::t!(
                                "office.reply_by.count",
                                count = count,
                                left = left,
                                limit = ReplyAudience::LIMIT
                            )
                        }
                    })),
            )
            .child(list)
    }

    fn body(self, close: impl Fn() + Copy + 'static) -> AnyElement {
        let elapsed = self
            .review
            .with(|review| review.reminder)
            .filter(|item| item.fired)
            .and_then(|item| ui::message_date(item.due));
        let top = ui::dialog_body()
            .gap_2()
            .child(elapsed.map(|time| {
                ui::caption(move || nsh_core::t!("office.reply_by.fired", time = &time))
            }))
            .child(
                ui::choice(
                    "office.reply_by.mode",
                    vec![
                        ui::option(true, "office.reply_by.selected"),
                        ui::option(false, "office.reply_by.any"),
                    ],
                    move || self.named.get(),
                    move |named| self.named.set(named),
                )
                .disabled(move || self.busy.get()),
            )
            .child(
                ui::form().row(
                    ui::date_time_field("office.reply_by.date", self.due, "calendar.pick_time")
                        .inline()
                        .disabled(move || self.busy.get()),
                ),
            )
            .child(ui::note(move || {
                tr(if self.named.get() {
                    "office.reply_by.hint"
                } else {
                    "office.reply_by.any_hint"
                })()
            }));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .max_h(move || percentage(if self.named.get() { 44.0 } else { 78.0 }))
                    .child(top),
            )
            .child(when(move || self.named.get(), move || self.people()))
            .child(dynamic(move || {
                self.error.get().map(|e| {
                    view()
                        .px_5()
                        .child(ui::inline_error(e.text()))
                        .into_element()
                })
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(move || self.busy.get())
                            .on_press(close),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.reply_by.save"))
                            .disabled(move || !self.can_save())
                            .on_press(move || self.save(close)),
                    ),
            ))
            .into_element()
    }
}

pub(super) fn dialog(panel: Panel, close: impl Fn() + Copy + 'static) -> AnyElement {
    let title = tr("office.reply_by.title");
    let busy = signal(false);
    let cancel = move || {
        if !busy.get_untracked() {
            close();
        }
    };
    let loaded = resource(
        || Some(()),
        move |(), _| {
            let sent = panel.sent.get();
            async move {
                let data = panel.store.reply_audience(sent.id).await?;
                if sent.account != data.account {
                    return Err(super::CHANGED);
                }
                Ok(data)
            }
        },
    );
    let body = view()
        .test_id("reply-audience")
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 620.0))),
        )
        .child(ui::dialog_header(title, cancel))
        .child(dynamic(move || {
            if loaded.loading() {
                return Some(ui::loading_banner("mail.loading").into_element());
            }
            if let Some(error) = loaded.error() {
                return Some(
                    ui::dialog_body()
                        .child(ui::inline_error(error.text()))
                        .into_element(),
                );
            }
            let data = loaded.get()?;
            Some(untracked(move || Form::new(panel, data, busy).body(close)))
        }));
    ui::modal(title, px(540.0), ui::ModalPlacement::Adaptive, cancel, body).into_element()
}
