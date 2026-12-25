//! Which senders reach the inbox: the screening of strangers, and the lists
//! of those accepted and blocked.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::Store,
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

pub(super) fn senders(store: Store) -> impl IntoElement {
    let busy = signal(false);
    // The list open over the page: the blocked senders, or the accepted.
    let open = signal(None::<bool>);
    let policies = move || store.sender_policies();
    view()
        .gap_3()
        .child(
            ui::switch_row(
                "triage.screen.switch",
                Some("triage.screen.switch_hint"),
                move || policies().screening,
                move |enabled| {
                    busy.set(true);
                    store.run_operation(async move {
                        if let Err(error) = store.set_sender_screening(enabled).await {
                            store.report("triage.screen.failed", error);
                        }
                        busy.try_set(false);
                    });
                },
            )
            .disabled(busy),
        )
        .child(
            ui::nav_row(Icon::Contacts, move || {
                nsh_core::t!("triage.senders.accepted", count = policies().accepted.len())
            })
            .on_press(move || open.set(Some(false))),
        )
        .child(
            ui::nav_row(Icon::Ban, move || {
                nsh_core::t!("triage.senders.blocked", count = policies().blocked.len())
            })
            .on_press(move || open.set(Some(true))),
        )
        .child(dynamic(move || {
            open.get()
                .map(|blocked| untracked(|| decided(store, open, blocked).into_element()))
        }))
}

/// The senders decided about one way, to look through and take back.
fn decided(store: Store, open: Signal<Option<bool>>, blocked: bool) -> impl IntoElement {
    let close = move || open.set(None);
    let query = signal(String::new());
    let busy = signal(false);
    let title = if blocked {
        "triage.senders.blocked_title"
    } else {
        "triage.senders.accepted_title"
    };
    let rows = computed(move || {
        let policies = store.sender_policies();
        let known = if blocked {
            &policies.blocked
        } else {
            &policies.accepted
        };
        let term = query.with(|query| query.trim().to_lowercase());
        Rc::<[String]>::from(
            known
                .iter()
                .filter(|sender| sender.contains(&term))
                .cloned()
                .collect::<Vec<_>>(),
        )
    });
    let forget = move |sender: String| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        store.run_operation(async move {
            match store.forget_senders(vec![sender.clone()]).await {
                Ok(()) => {
                    let text = nsh_core::t!(
                        if blocked {
                            "triage.senders.unblocked"
                        } else {
                            "triage.senders.forgotten"
                        },
                        sender = &sender
                    );
                    store.notifications().offer_undo(text, move || {
                        let senders = vec![sender.clone()];
                        store.run_operation(async move {
                            let result = if blocked {
                                store.block_senders(senders).await.map(|_| ())
                            } else {
                                store.accept_senders(senders).await.map(|_| ())
                            };
                            if let Err(error) = result {
                                store.report("triage.screen.failed", error);
                            }
                        });
                    });
                }
                Err(error) => store.report("triage.screen.failed", error),
            }
            busy.try_set(false);
        });
    };
    let compact = ui::is_compact();
    let list = when(
        move || rows.with(|rows| !rows.is_empty()),
        move || {
            nsh_core::element::list(
                move || rows.with(|rows| rows.len()),
                move |at| {
                    let sender = move || {
                        rows.with(|rows| rows.get(at.index()).cloned())
                            .unwrap_or_default()
                    };
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_5()
                        .py_1()
                        .child(
                            text(sender)
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            ui::sized_button(
                                Variant::Ghost,
                                ButtonSize::Sm,
                                tr("triage.senders.remove"),
                            )
                            .accessibility_label(move || {
                                Some(
                                    nsh_core::t!("triage.senders.remove_name", sender = sender())
                                        .into(),
                                )
                            })
                            .disabled(busy)
                            .on_press(move || forget(untracked(sender))),
                        )
                },
            )
            .keys(move || rows.with(|rows| rows.to_vec()))
            .estimated_item_size(px(if is_desktop() { 36.0 } else { 52.0 }))
            .test_id("decided-senders")
            .flex_1()
        },
    )
    .otherwise(move || {
        dynamic(move || {
            Some(
                view()
                    .flex_1()
                    .p_5()
                    .child(ui::note(tr(
                        if query.with(|query| query.trim().is_empty()) {
                            "triage.senders.none"
                        } else {
                            "triage.senders.no_match"
                        },
                    )))
                    .into_element(),
            )
        })
    });
    let content = view()
        .when(compact, |body| body.flex_1())
        .when(!compact, |body| {
            body.h(move || px((window().height.0 - 48.0).clamp(0.0, 480.0)))
        })
        .min_h(px(0.0))
        .child(ui::dialog_header(tr(title), close))
        .child(
            view()
                .px_5()
                .py_3()
                .gap_3()
                .child(ui::note(tr(if blocked {
                    "triage.senders.blocked_hint"
                } else {
                    "triage.senders.accepted_hint"
                })))
                .child(ui::text_field("triage.senders.find", query).code()),
        )
        .child(list);
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        if compact {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        },
        close,
        content,
    )
}
