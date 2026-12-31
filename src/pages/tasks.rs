//! The outbox: title-bar bell popover on desktop and modal dialog on compact
//! screens, showing live outgoing queue items plus recent completed tasks.

mod reply;
pub(crate) use reply::{calendar_time, reply_delivery, reply_status};

use fluxmail_proto::{
    BlindCopy, BlindCopyState, ComposeId, MeetingNotice, OperationId, OperationKind, OutboxId,
    OutboxItem, OutboxKind, OutboxState, PendingOperation,
};
use nsh_base::PopoverEvent;
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{Nav, ensure_nav},
    store::{Message, Store, TaskOutcome, TaskRecord, outbox_failure, use_store},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

const POPOVER_WIDTH: Points = px(360.0);
const DIALOG_WIDTH: Points = px(520.0);

/// Title-bar notification bell button with popover listing active & recent tasks.
pub(crate) fn task_bell() -> impl IntoElement {
    let store = use_store();
    let extensions = ensure_extensions();
    let open = signal(false);
    let trigger = ui::notification_bell_trigger(
        move || store.active_task_count(),
        move || store.failed_task_count(),
        tr("tasks.bell"),
        move || open.get(),
    );
    ui::popover(
        trigger,
        Align::End,
        POPOVER_WIDTH,
        extensions.render_surface(SurfaceId::TASKS, move || {
            task_panel(store, move || {
                open.try_set(false);
            })
        }),
    )
    .open(move || Some(open.get()))
    .on_open_change(move |event: &PopoverEvent| {
        if let PopoverEvent::OpenChange(next, _) = event {
            open.set(*next);
        }
    })
}

/// Modal outbox/task dialog used on compact/mobile layouts.
pub(crate) fn outbox_dialog(open: Signal<bool>) -> impl IntoElement {
    let store = use_store();
    let extensions = ensure_extensions();
    when(open, move || {
        let title = tr("tasks.title");
        let close = move || open.set(false);
        ui::modal(
            title,
            DIALOG_WIDTH,
            ModalPlacement::Center,
            close,
            view()
                .child(ui::dialog_header(title, close))
                .child(extensions.render_surface(SurfaceId::TASKS, move || {
                    task_panel(store, move || {
                        open.try_set(false);
                    })
                })),
        )
    })
}

/// `leave` closes the panel, for a composer that opens from it.
fn task_panel(store: Store, leave: impl Fn() + Copy + 'static) -> impl IntoElement {
    let nav = ensure_nav();
    let items = computed(move || store.outbox());
    let recent = computed(move || store.recent_tasks());
    let changes = computed(move || store.pending_operations());
    let discarding = signal(None::<OperationId>);
    let pending = signal(None::<OutboxRequest>);

    effect(move || {
        let Some(request) = pending.get() else { return };
        store.run_operation(async move {
            let subject = request.subject.clone();
            if let Err(error) = request.run(store, nav, leave).await {
                store.report_for("notifications.outbox_action", subject, error);
            }
            pending.try_set(None);
        });
    });

    view()
        .max_h(px(440.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_3p5()
                .py_2p5()
                .border_b(px(1.0))
                .border_color(move || nsh_base::theme().border)
                .child(
                    text(tr("tasks.title"))
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(when(
                    move || recent.with(|list| !list.is_empty()),
                    move || {
                        ui::sized_button(
                            Variant::Ghost,
                            ButtonSize::Xs,
                            tr("tasks.clear_completed"),
                        )
                        .on_press(move || store.clear_recent_tasks())
                    },
                )),
        )
        .child(
            scroll().max_h(px(380.0)).child(
                view().p_2().gap_2().child(
                    when(
                        move || {
                            items.with(Vec::is_empty)
                                && recent.with(Vec::is_empty)
                                && changes.with(Vec::is_empty)
                        },
                        || {
                            view()
                                .py_6()
                                .px_4()
                                .child(ui::empty_state("tasks.empty", "tasks.empty_hint"))
                        },
                    )
                    .otherwise(move || {
                        view()
                            .gap_2()
                            .child(when(
                                move || items.with(|list| !list.is_empty()),
                                move || {
                                    view()
                                        .gap_1()
                                        .child(
                                            text(tr("tasks.active"))
                                                .px_2()
                                                .pt_1()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(move || {
                                                    nsh_base::theme().muted_foreground
                                                }),
                                        )
                                        .child(each(
                                            move || items.get(),
                                            |item: &OutboxItem| item.id,
                                            move |item, _| active_task_row(item, pending),
                                        ))
                                },
                            ))
                            .child(when(
                                move || changes.with(|list| !list.is_empty()),
                                move || {
                                    view()
                                        .gap_1()
                                        .child(
                                            text(tr("tasks.changes"))
                                                .px_2()
                                                .pt_1()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(move || {
                                                    nsh_base::theme().muted_foreground
                                                }),
                                        )
                                        .child(each(
                                            move || changes.get(),
                                            |change: &PendingOperation| change.id,
                                            move |change, _| change_row(store, change, discarding),
                                        ))
                                },
                            ))
                            .child(when(
                                move || recent.with(|list| !list.is_empty()),
                                move || {
                                    view()
                                        .gap_1()
                                        .child(
                                            text(tr("tasks.recent"))
                                                .px_2()
                                                .pt_1()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(move || {
                                                    nsh_base::theme().muted_foreground
                                                }),
                                        )
                                        .child(each(
                                            move || recent.get(),
                                            |record: &TaskRecord| record.id,
                                            move |record, _| recent_task_row(record),
                                        ))
                                },
                            ))
                    }),
                ),
            ),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutboxAction {
    Retry,
    Edit,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutboxSource {
    Mail,
    Returned,
    Reply,
    Meeting {
        notice: MeetingNotice,
        unconfirmed: bool,
        accepted: bool,
    },
}

impl OutboxSource {
    fn of(item: &OutboxItem) -> Self {
        if let Some(notice) = item.meeting_notice {
            Self::Meeting {
                notice,
                unconfirmed: item.unconfirmed_meeting(),
                accepted: item.accepted,
            }
        } else if item.invitation_reply.is_some() {
            Self::Reply
        } else if item.state == OutboxState::Returned {
            Self::Returned
        } else {
            Self::Mail
        }
    }
}

#[derive(Clone, PartialEq)]
struct OutboxRequest {
    id: OutboxId,
    action: OutboxAction,
    subject: SharedString,
    source: OutboxSource,
}

impl OutboxRequest {
    async fn run(self, store: Store, nav: Nav, leave: impl Fn()) -> Result<(), Message> {
        let result = match self.action {
            OutboxAction::Retry => store.retry_outgoing(self.id).await,
            OutboxAction::Edit => super::edit_outgoing(store, nav, self.id, leave).await,
            OutboxAction::Cancel => {
                let (title, hint, confirm) = match self.source {
                    OutboxSource::Returned => (
                        "compose.outbox.returned.delete_title",
                        "compose.outbox.returned.delete_hint",
                        "compose.outbox.returned.delete_confirm",
                    ),
                    OutboxSource::Meeting {
                        unconfirmed: true, ..
                    } => (
                        "compose.outbox.cancel_title",
                        "compose.outbox.meeting.remove_hint",
                        "compose.outbox.cancel_confirm",
                    ),
                    _ => (
                        "compose.outbox.cancel_title",
                        "compose.outbox.cancel_hint",
                        "compose.outbox.cancel_confirm",
                    ),
                };
                let confirmed = ui::confirm_destructive(
                    nsh_core::t!(title, subject = self.subject),
                    hint,
                    confirm,
                )
                .await?;
                if confirmed {
                    // The reply could have been replaced, or the result of a
                    // meeting change could have arrived during confirmation.
                    if matches!(
                        self.source,
                        OutboxSource::Reply | OutboxSource::Meeting { .. }
                    ) && !store.current_outbox().await?.iter().any(|item| {
                        item.id == self.id
                            && OutboxSource::of(item) == self.source
                            && self.action.available(item)
                    }) {
                        return Err(Message::Label(if self.source == OutboxSource::Reply {
                            "calendar.delivery.changed"
                        } else {
                            "compose.outbox.meeting.changed"
                        }));
                    }
                    store.cancel_outgoing(self.id).await
                } else {
                    Ok(())
                }
            }
        };
        if self.source == OutboxSource::Reply {
            result.map_err(Message::for_invitation_reply)
        } else {
            result
        }
    }
}

impl OutboxAction {
    fn available(self, item: &OutboxItem) -> bool {
        match self {
            Self::Retry => {
                matches!(item.state, OutboxState::Failed(_)) && !item.unconfirmed_meeting()
            }
            // What the engine wrote itself has no compose session. What a
            // server holds or has taken is not here to change.
            Self::Edit => {
                item.meeting_notice.is_none()
                    && item.compose != ComposeId(0)
                    && !item.accepted
                    && !matches!(item.state, OutboxState::Working)
                    && item.scheduled.is_none_or(|scheduled| !scheduled.on_server)
                    && item.undo.is_none_or(|undo| !undo.on_server)
            }
            Self::Cancel => Store::can_cancel_outgoing(item),
        }
    }
}

fn outbox_subject(item: &OutboxItem) -> SharedString {
    let Some(notice) = item.meeting_notice else {
        return task_subject(&item.subject);
    };
    let key = match notice {
        MeetingNotice::Update => "compose.outbox.meeting.update",
        MeetingNotice::Cancel => "compose.outbox.meeting.cancel",
    };
    nsh_core::t!(key, subject = task_subject(&item.subject)).into()
}

fn active_task_row(
    item: ReadSignal<OutboxItem>,
    pending: Signal<Option<OutboxRequest>>,
) -> impl IntoElement {
    let title = move || item.with(outbox_subject);
    let meeting = move || item.with(|it| it.meeting_notice.is_some());
    let failed = move || item.with(|it| matches!(it.state, OutboxState::Failed(_)));
    let status = move || {
        text(move || item.with(outbox_status))
            .selectable(move || is_desktop() && failed())
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || {
                if failed() {
                    nsh_base::theme().destructive
                } else {
                    nsh_base::theme().primary
                }
            })
    };
    let recipients_text = move || {
        item.with(|it| {
            it.to
                .iter()
                .map(|p| p.address.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
    };
    let available = move |action: OutboxAction| item.with(|it| action.available(it));
    let run = move |action: OutboxAction| {
        if pending.get_untracked().is_some() {
            return;
        }
        let req = item.with_untracked(|it| {
            action.available(it).then(|| OutboxRequest {
                id: it.id,
                action,
                subject: if it.invitation_reply.is_some() {
                    reply::subject(it)
                } else {
                    outbox_subject(it)
                },
                source: OutboxSource::of(it),
            })
        });
        if let Some(req) = req {
            pending.set(Some(req));
        }
    };

    view()
        .gap_1()
        .p_2p5()
        .rounded(px(8.0))
        .bg(move || nsh_base::theme().secondary.opacity(0.55))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    text(title)
                        .flex_1()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(when(move || !meeting(), status)),
        )
        // Leave room for the type of notice and the meeting subject on a phone.
        .child(when(meeting, status))
        .child(when(
            move || {
                item.with(|it| {
                    it.invitation_reply
                        .as_ref()
                        .is_some_and(|reply| reply.recurrence_id.is_some())
                })
            },
            move || ui::note(move || item.with(|it| reply::instance(it).unwrap_or_default())),
        ))
        .child(when(
            move || item.with(OutboxItem::unconfirmed_meeting),
            move || ui::note(tr("compose.outbox.meeting.unconfirmed")),
        ))
        .child(when(
            move || item.with(|it| it.scheduled.is_some()),
            move || {
                ui::note(move || {
                    item.with(|it| {
                        let Some(scheduled) = it.scheduled else {
                            return SharedString::default();
                        };
                        let Some(time) = ui::message_date(scheduled.at) else {
                            return SharedString::default();
                        };
                        let key = if scheduled.on_server {
                            "compose.schedule.held_server"
                        } else {
                            "compose.schedule.held_device"
                        };
                        nsh_core::t!(key, time = time).into()
                    })
                })
            },
        ))
        .child(when(
            move || item.with(|it| !it.to.is_empty()),
            move || {
                text(move || nsh_core::t!("compose.outbox.recipient", address = recipients_text()))
                    .truncate()
                    .text_xs()
                    .text_color(move || nsh_base::theme().muted_foreground)
            },
        ))
        .child(each(
            move || item.with(|it| it.undelivered.clone()),
            |copy: &BlindCopy| copy.address.clone(),
            move |copy, _| undelivered_row(copy),
        ))
        .child(when(
            move || {
                [
                    OutboxAction::Retry,
                    OutboxAction::Edit,
                    OutboxAction::Cancel,
                ]
                .into_iter()
                .any(available)
            },
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .pt_1()
                    .child(when(
                        move || available(OutboxAction::Retry),
                        move || {
                            ui::sized_button(Variant::Outline, ButtonSize::Xs, move || {
                                if item.with(|it| it.meeting_notice.is_some() && it.accepted) {
                                    nsh_core::t!("compose.outbox.meeting.retry_copy")
                                } else {
                                    nsh_core::t!("common.retry")
                                }
                            })
                            .disabled(move || pending.with(Option::is_some))
                            .on_press(move || run(OutboxAction::Retry))
                        },
                    ))
                    .child(when(
                        move || available(OutboxAction::Edit),
                        move || {
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Xs,
                                tr("compose.outbox.edit"),
                            )
                            .disabled(move || pending.with(Option::is_some))
                            .on_press(move || run(OutboxAction::Edit))
                        },
                    ))
                    .child(when(
                        move || available(OutboxAction::Cancel),
                        move || {
                            ui::sized_button(Variant::Ghost, ButtonSize::Xs, move || {
                                if item.with(|it| it.state == OutboxState::Returned) {
                                    nsh_core::t!("compose.outbox.returned.delete")
                                } else if item.with(|it| it.meeting_notice.is_some()) {
                                    nsh_core::t!("compose.outbox.meeting.remove")
                                } else {
                                    nsh_core::t!("compose.outbox.cancel")
                                }
                            })
                            .disabled(move || pending.with(Option::is_some))
                            .on_press(move || run(OutboxAction::Cancel))
                        },
                    ))
            },
        ))
}

/// A change made here that its server has not taken yet: what it is, what
/// it waits for, and giving it up.
fn change_row(
    store: Store,
    change: ReadSignal<PendingOperation>,
    discarding: Signal<Option<OperationId>>,
) -> impl IntoElement {
    let title = move || nsh_core::t!(change.with(|change| change_key(change.kind)));
    let failed = move || change.with(|change| change.attempts > 0);
    let about = move || {
        let count = change.with(|change| change.messages.len());
        let folder = change
            .with(|change| store.operation_folder(change))
            .map(|folder| crate::nav::folder_display_name(&folder));
        let account = change.with(|change| change.account);
        let address = store
            .accounts()
            .into_iter()
            .find(|known| known.id == account)
            .map(|known| known.address.as_str().to_owned());
        (count > 0)
            .then(|| nsh_core::t!("tasks.change.messages", count = count))
            .into_iter()
            .chain(folder)
            .chain(address)
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let waits = move || {
        change.with(|change| match (&change.failure, change.attempts) {
            (_, 0) => nsh_core::t!("tasks.change.waiting"),
            (Some(reason), attempts) => nsh_core::t!(
                "tasks.change.failed_because",
                count = attempts,
                reason = reason.as_str()
            ),
            (None, attempts) => nsh_core::t!("tasks.change.failed", count = attempts),
        })
    };
    let discard = move || {
        if discarding.get_untracked().is_some() {
            return;
        }
        let (id, kind) = change.with_untracked(|change| (change.id, change.kind));
        let name = untracked(title);
        discarding.set(Some(id));
        store.run_operation(async move {
            let result = async {
                if ui::confirm_destructive(
                    nsh_core::t!("tasks.change.discard_title", change = name.as_str()),
                    discard_consequence(kind),
                    "tasks.change.discard",
                )
                .await?
                {
                    store.discard_operation(id).await?;
                }
                Ok::<_, Message>(())
            }
            .await;
            if let Err(error) = result {
                store.report_for("notifications.outbox_action", name.into(), error);
            }
            discarding.try_set(None);
        });
    };
    view()
        .gap_1()
        .p_2p5()
        .rounded(px(8.0))
        .bg(move || nsh_base::theme().secondary.opacity(0.55))
        .child(
            text(title)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || nsh_base::theme().foreground),
        )
        .child(
            text(about)
                .truncate()
                .text_xs()
                .text_color(move || nsh_base::theme().muted_foreground),
        )
        .child(
            text(waits)
                .selectable(move || is_desktop() && failed())
                .text_xs()
                .text_color(move || {
                    if failed() {
                        nsh_base::theme().destructive
                    } else {
                        nsh_base::theme().muted_foreground
                    }
                }),
        )
        .child(when(
            move || change.with(can_discard),
            move || {
                view().flex_row().pt_1().child(
                    ui::sized_button(Variant::Danger, ButtonSize::Xs, tr("tasks.change.discard"))
                        .accessibility_label(move || {
                            Some(
                                nsh_core::t!("tasks.change.discard_named", change = title()).into(),
                            )
                        })
                        .disabled(move || discarding.with(Option::is_some))
                        .on_press(discard),
                )
            },
        ))
}

/// The engine gives up only what failed, and a move between accounts, which
/// is queued like an import, at any time.
fn can_discard(change: &PendingOperation) -> bool {
    change.attempts > 0 || change.kind == OperationKind::ImportMessages
}

fn change_key(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::MoveMessages => "tasks.change.move",
        OperationKind::CopyMessages => "tasks.change.copy",
        OperationKind::DeleteMessages => "tasks.change.delete",
        OperationKind::EmptyMailbox => "tasks.change.empty",
        OperationKind::CreateMailbox => "tasks.change.create_folder",
        OperationKind::RenameMailbox => "tasks.change.rename_folder",
        OperationKind::DeleteMailbox => "tasks.change.delete_folder",
        OperationKind::ImportMessages => "tasks.change.import",
        OperationKind::SetSubscribed => "tasks.change.subscribe",
        OperationKind::MarkMailboxRead => "tasks.change.mark_read",
        OperationKind::SetMailboxColor => "tasks.change.color",
    }
}

fn discard_consequence(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::MoveMessages => "tasks.change.undo_move",
        OperationKind::CopyMessages => "tasks.change.undo_copy",
        OperationKind::DeleteMessages | OperationKind::EmptyMailbox => "tasks.change.undo_delete",
        OperationKind::ImportMessages => "tasks.change.undo_import",
        OperationKind::CreateMailbox
        | OperationKind::RenameMailbox
        | OperationKind::DeleteMailbox
        | OperationKind::SetSubscribed
        | OperationKind::MarkMailboxRead
        | OperationKind::SetMailboxColor => "tasks.change.undo_folder",
    }
}

/// A `Bcc` recipient whose own copy has not arrived, and why. One text, so
/// that a screen reader says the address together with its state.
fn undelivered_row(copy: ReadSignal<BlindCopy>) -> impl IntoElement {
    text(move || copy.with(undelivered_text))
        .selectable(is_desktop())
        .text_xs()
        .text_color(move || {
            if copy.with(|copy| copy.state == BlindCopyState::Waiting) {
                nsh_base::theme().muted_foreground
            } else {
                nsh_base::theme().destructive
            }
        })
}

fn undelivered_text(copy: &BlindCopy) -> String {
    let address = copy.address.as_str();
    match &copy.state {
        BlindCopyState::Waiting => nsh_core::t!("compose.outbox.bcc_waiting", address = address),
        BlindCopyState::Refused(failure) => nsh_core::t!(
            "compose.outbox.bcc_refused",
            address = address,
            reason = failure.message.as_str()
        ),
        BlindCopyState::Unconfirmed => {
            nsh_core::t!("compose.outbox.bcc_unconfirmed", address = address)
        }
    }
}

fn recent_task_row(record: ReadSignal<TaskRecord>) -> impl IntoElement {
    let title = move || record.with(|r| task_subject(&r.subject));
    let status = move || {
        record.with(|r| match r.outcome {
            TaskOutcome::Sent => nsh_core::t!("tasks.outcome.sent"),
            TaskOutcome::DraftSaved => nsh_core::t!("tasks.outcome.draft_saved"),
            TaskOutcome::Canceled => nsh_core::t!("tasks.outcome.canceled"),
        })
    };
    let glyph = move || {
        record.with(|r| match r.outcome {
            TaskOutcome::Sent | TaskOutcome::DraftSaved => Icon::CheckCircle,
            TaskOutcome::Canceled => Icon::Clock,
        })
    };
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_2()
        .rounded(px(8.0))
        .child(
            ui::icon(glyph(), ui::IconSize::Sm)
                .text_color(move || nsh_base::theme().muted_foreground),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(when(
                    move || record.with(|r| !r.recipients.is_empty()),
                    move || {
                        text(move || record.with(|r| r.recipients.clone()))
                            .truncate()
                            .text_xs()
                            .text_color(move || nsh_base::theme().muted_foreground)
                    },
                )),
        )
        .child(
            text(status)
                .text_xs()
                .text_color(move || nsh_base::theme().muted_foreground),
        )
}

fn task_subject(subject: &str) -> SharedString {
    if subject.trim().is_empty() {
        nsh_core::t!("compose.outbox.no_subject").into()
    } else {
        SharedString::from(subject.to_owned())
    }
}

fn outbox_status(item: &OutboxItem) -> String {
    nsh_core::t!(status_key(item))
}

fn status_key(item: &OutboxItem) -> &'static str {
    if item
        .scheduled
        .is_some_and(|held| held.cancellation_requested)
        || item.undo.is_some_and(|held| held.cancellation_requested)
    {
        "compose.outbox.canceling"
    } else if item.scheduled.is_some() && !matches!(item.state, OutboxState::Failed(_)) {
        "compose.outbox.scheduled"
    } else {
        match (item.kind, &item.state) {
            (_, OutboxState::Returned) => "compose.outbox.returned.status",
            (_, OutboxState::Failed(_)) => outbox_failure(item),
            (OutboxKind::Send, _) if item.accepted && !item.partial => {
                if item.undelivered.is_empty() {
                    "compose.outbox.filing"
                } else {
                    "compose.outbox.bcc_pending"
                }
            }
            (OutboxKind::Send, OutboxState::Queued) => "compose.outbox.send_queued",
            (OutboxKind::Send, OutboxState::Working) => "compose.outbox.sending",
            (OutboxKind::SaveDraft, OutboxState::Queued) => "compose.outbox.save_queued",
            (OutboxKind::SaveDraft, OutboxState::Working) => "compose.outbox.saving",
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AccountId, ComposeId, Failure, FailureKind, Scheduled};

    use super::*;

    #[test]
    fn a_message_the_server_took_is_never_called_unsent() {
        let failed = || OutboxState::Failed(Failure::new(FailureKind::Unauthenticated, "no"));
        let refused = || BlindCopyState::Refused(Failure::new(FailureKind::Conflict, "no"));
        for (state, accepted, copies, key) in [
            (failed(), false, vec![], "compose.outbox.send_failed"),
            (
                failed(),
                false,
                vec![refused()],
                "compose.outbox.send_failed",
            ),
            (
                failed(),
                true,
                vec![BlindCopyState::Waiting],
                "compose.outbox.bcc_pending",
            ),
            (
                failed(),
                true,
                vec![BlindCopyState::Waiting, refused()],
                "compose.outbox.bcc_missing",
            ),
            (failed(), true, vec![], "compose.outbox.filing_failed"),
            (
                OutboxState::Queued,
                true,
                vec![BlindCopyState::Waiting],
                "compose.outbox.bcc_pending",
            ),
            (OutboxState::Working, true, vec![], "compose.outbox.filing"),
            (
                OutboxState::Working,
                false,
                vec![BlindCopyState::Waiting],
                "compose.outbox.sending",
            ),
        ] {
            let item = OutboxItem {
                state,
                accepted,
                undelivered: copies
                    .into_iter()
                    .map(|state| BlindCopy {
                        address: "carol@example.net".to_owned(),
                        state,
                    })
                    .collect(),
                scheduled: None,
                ..held()
            };
            assert_eq!(status_key(&item), key, "{item:?}");
        }
    }

    #[test]
    fn a_message_some_recipients_have_can_be_retried_or_given_up_but_not_edited() {
        let item = OutboxItem {
            state: OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "no")),
            scheduled: None,
            accepted: true,
            partial: true,
            ..held()
        };
        assert_eq!(status_key(&item), "compose.outbox.partly_sent");
        assert!(OutboxAction::Retry.available(&item));
        assert!(OutboxAction::Cancel.available(&item));
        assert!(!OutboxAction::Edit.available(&item));
    }

    #[test]
    fn a_lost_meeting_answer_is_never_retried_but_a_refusal_or_unsaved_copy_can_be() {
        for notice in [MeetingNotice::Update, MeetingNotice::Cancel] {
            let mut item = OutboxItem {
                compose: ComposeId(0),
                meeting_notice: Some(notice),
                scheduled: None,
                state: OutboxState::Failed(Failure::new(FailureKind::Unconfirmed, "no answer")),
                ..held()
            };
            assert_eq!(status_key(&item), "compose.outbox.unconfirmed");
            assert!(!OutboxAction::Edit.available(&item));
            assert!(!OutboxAction::Retry.available(&item));
            assert!(OutboxAction::Cancel.available(&item));
            let lost = OutboxSource::of(&item);
            item.accepted = true;
            assert_eq!(status_key(&item), "compose.outbox.filing_failed");
            assert!(OutboxAction::Retry.available(&item));
            assert!(lost != OutboxSource::of(&item));
            item.accepted = false;
            item.state = OutboxState::Failed(Failure::new(FailureKind::InvalidInput, "no"));
            assert!(OutboxAction::Retry.available(&item));
            assert!(lost != OutboxSource::of(&item));
        }
    }

    #[test]
    fn a_returned_message_is_available_only_to_edit_or_delete() {
        let item = OutboxItem {
            state: OutboxState::Returned,
            scheduled: None,
            ..held()
        };
        assert_eq!(status_key(&item), "compose.outbox.returned.status");
        assert!(!OutboxAction::Retry.available(&item));
        assert!(OutboxAction::Edit.available(&item));
        assert!(OutboxAction::Cancel.available(&item));
    }

    #[test]
    fn a_server_hold_already_canceling_cannot_be_canceled_again() {
        let item = held();
        assert!(!OutboxAction::Cancel.available(&item));
        assert!(!OutboxAction::Retry.available(&item));
    }

    /// A send the server holds and was asked to give back.
    fn held() -> OutboxItem {
        OutboxItem {
            id: OutboxId::new(1),
            compose: ComposeId(1),
            account: AccountId::new(1),
            kind: OutboxKind::Send,
            subject: String::new(),
            to: Vec::new(),
            queued_at: 0,
            state: OutboxState::Queued,
            undo: None,
            scheduled: Some(Scheduled {
                at: 60,
                on_server: true,
                cancelable: true,
                cancellation_requested: true,
            }),
            accepted: false,
            partial: false,
            meeting_notice: None,
            invitation_reply: None,
            undelivered: Vec::new(),
        }
    }
}
