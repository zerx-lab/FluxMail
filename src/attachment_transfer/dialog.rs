use std::{collections::HashMap, rc::Rc};

use nsh_core::prelude::*;

use super::{Outcome, Phase, Problem, Transfer};
use crate::{i18n::tr, ui};

impl Problem {
    fn key(self) -> &'static str {
        match self {
            Self::Duplicate => "attachments.import.duplicate",
            Self::SourceChanged => "attachments.import.changed",
            Self::Denied => "attachments.import.denied",
            Self::Fetch => "attachments.import.fetch_error",
            Self::Stage => "attachments.import.stage_error",
            Self::Blocked => "attachments.import.blocked",
            Self::Sender => "attachments.import.sender_error",
            Self::Session => "attachments.import.session_error",
            Self::Lookup => "attachments.import.lookup_error",
        }
    }
}

impl Transfer {
    pub(crate) fn modal(self) -> impl IntoElement {
        when(
            move || self.busy(),
            move || {
                let close = move || self.cancel();
                let title = tr(if self.target.is_some() {
                    "attachments.import.title"
                } else {
                    "attachments.import.new"
                });
                ui::modal(
                    title,
                    px(480.0),
                    ui::ModalPlacement::Adaptive,
                    close,
                    view()
                        .test_id("attachment-import")
                        .flex_shrink(1.0)
                        .min_h(px(0.0))
                        .style_when(|| !ui::is_compact(), |v| v.max_h(px(540.0)))
                        .style_when(ui::is_compact, |v| v.flex_1())
                        .child(ui::dialog_header(title, close))
                        .child(dynamic(move || self.content(self.phase.get())))
                        .child(
                            ui::dialog_footer(
                                ui::button(ui::Variant::Outline, tr("common.cancel"))
                                    .test_id("attachment-import-cancel")
                                    .on_press(close),
                            )
                            .child(dynamic(move || self.action(self.phase.get()))),
                        ),
                )
            },
        )
    }

    fn content(self, phase: Phase) -> AnyElement {
        let body = ui::dialog_body().gap_3();
        let body = match phase {
            Phase::Closed => return view().into_element(),
            Phase::Preparing | Phase::Committing => {
                body.child(ui::loading_banner("attachments.import.checking"))
            }
            Phase::Confirm => body.child(self.confirmation()),
            Phase::Fetching => body
                .child(ui::loading_banner("attachments.import.fetching"))
                .child(ui::caption(move || {
                    self.progress.with(|(current, total, _)| {
                        nsh_core::t!(
                            "attachments.import.progress",
                            current = current,
                            total = total
                        )
                    })
                }))
                .child(ui::caption(move || {
                    self.progress.with(|(_, _, name)| name.clone())
                })),
            Phase::Review(_) | Phase::Risk => return self.review_body(phase == Phase::Risk),
            Phase::Error(problem) => body.child(ui::inline_error(tr(problem.key()))),
        };
        scroll()
            .min_h(px(0.0))
            .flex_shrink(1.0)
            .style_when(ui::is_compact, |v| v.flex_1())
            .keyboard_taps(KeyboardTaps::Handled)
            .child(body)
            .into_element()
    }

    fn confirmation(self) -> impl IntoElement {
        let mut counts = HashMap::new();
        let mut origins = Vec::new();
        self.items.with(|items| {
            for item in items
                .iter()
                .filter(|item| !matches!(item.outcome, Outcome::Failed(_)))
            {
                if let Some(origin) = &item.origin {
                    let count = counts.entry(origin.account).or_insert_with(|| {
                        origins.push(origin.clone());
                        0_usize
                    });
                    *count += 1;
                }
            }
        });
        let selected = self.selected;
        let address =
            move || selected.with(|s| s.as_ref().map(|s| s.address.clone()).unwrap_or_default());
        let sender = if self.target.is_some() {
            ui::caption(address).into_element()
        } else {
            let trigger = ui::dropdown_field_trigger(address, tr("compose.choose_sender"), || true)
                .test_id("attachment-import-sender");
            ui::menu(trigger, false)
                .children(self.senders.get().into_iter().map(move |sender| {
                    let identity = sender.identity;
                    let label = sender.address.clone();
                    ui::check_menu_item(
                        move || label.to_string(),
                        move || {
                            selected.with(|s| s.as_ref().is_some_and(|s| s.identity == identity))
                        },
                        move || selected.set(Some(sender.clone())),
                    )
                }))
                .into_element()
        };
        let sources = origins
            .iter()
            .filter_map(|origin| {
                let count = *counts.get(&origin.account)?;
                let address = origin.address.clone();
                Some(ui::caption(move || {
                    nsh_core::t!(
                        "attachments.import.source",
                        address = address,
                        count = count
                    )
                }))
            })
            .collect::<Vec<_>>();
        view()
            .gap_2()
            .child(ui::caption(tr("compose.from")))
            .child(sender)
            .child(
                self.target
                    .is_none()
                    .then(|| ui::caption(tr("attachments.import.new_hint"))),
            )
            .children(sources)
            .child(when(
                move || {
                    selected.with(|sender| {
                        sender
                            .as_ref()
                            .is_some_and(|s| origins.iter().any(|o| o.account != s.account))
                    })
                },
                || ui::inline_error(tr("attachments.import.cross")),
            ))
    }

    fn review_body(self, risk: bool) -> AnyElement {
        let mut retry = false;
        let rows = self.items.with(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let reason = match item.outcome {
                        Outcome::Failed(problem) if !risk => {
                            retry |= problem.retryable();
                            Some(problem)
                        }
                        Outcome::Ready { risk: true, .. } if risk => None,
                        _ => return None,
                    };
                    Some((index, item.name.clone(), reason))
                })
                .collect::<Rc<[_]>>()
        });
        let count = rows.len();
        let heading = if risk {
            ui::inline_error(tr("attachments.import.risk")).into_element()
        } else if count == 0 {
            ui::caption(tr("attachments.import.remaining")).into_element()
        } else {
            ui::inline_error(move || nsh_core::t!("attachments.import.failures", count = count))
                .into_element()
        };
        let list = nsh_core::element::list(
            move || count,
            move |at| {
                let rows = Rc::clone(&rows);
                dynamic(move || {
                    let Some((index, name, reason)) = rows.get(at.index()) else {
                        return view();
                    };
                    let index = *index;
                    let label = name.clone();
                    view()
                        .px_5()
                        .py_2()
                        .gap_1()
                        .child(ui::caption(name.clone()))
                        .child(reason.map(|reason| ui::inline_error(tr(reason.key()))))
                        .child(
                            ui::button(ui::Variant::Outline, tr("attachments.import.remove"))
                                .accessibility_label(move || {
                                    Some(SharedString::from(nsh_core::t!(
                                        "attachments.import.remove_name",
                                        name = label
                                    )))
                                })
                                .test_id(&format!("attachment-import-remove-{index}"))
                                .on_press(move || self.remove(index)),
                        )
                })
            },
        )
        .keyboard_taps(KeyboardTaps::Handled)
        .estimated_item_size(px(104.0))
        .flex_1();
        view()
            .min_h(px(0.0))
            .h(px(340.0))
            .flex_shrink(1.0)
            .style_when(ui::is_compact, |v| v.flex_1())
            .child(
                ui::dialog_body()
                    .gap_2()
                    .child(heading)
                    .child(retry.then(|| self.retry_button())),
            )
            .child(list)
            .into_element()
    }

    fn remove(self, index: usize) {
        self.items.with(|items| {
            if index < items.len() {
                items.remove(index);
            }
        });
        // Removing a warned file never implicitly accepts other files.
        self.review();
    }

    fn retry_button(self) -> impl IntoElement {
        ui::button(ui::Variant::Outline, tr("common.retry"))
            .test_id("attachment-import-retry")
            .on_press(move || self.retry())
    }

    fn action(self, phase: Phase) -> AnyElement {
        match phase {
            Phase::Confirm => ui::button(ui::Variant::Primary, tr("attachments.import.continue"))
                .test_id("attachment-import-confirm")
                .on_press(move || self.phase.set(Phase::Fetching))
                .into_element(),
            Phase::Review(_) => {
                let count = self.items.with(|items| {
                    items
                        .iter()
                        .filter(|item| matches!(item.outcome, Outcome::Ready { .. }))
                        .count()
                });
                if count == 0 {
                    return view().into_element();
                }
                ui::button(ui::Variant::Primary, move || {
                    nsh_core::t!("attachments.import.successes", count = count)
                })
                .test_id("attachment-import-successes")
                .on_press(move || self.accept_ready())
                .into_element()
            }
            Phase::Risk => ui::button(ui::Variant::Primary, tr("attachments.import.allow"))
                .test_id("attachment-import-risk")
                .on_press(move || self.phase.set(Phase::Committing))
                .into_element(),
            Phase::Error(problem) if problem.retryable() => self.retry_button().into_element(),
            _ => view().into_element(),
        }
    }
}
