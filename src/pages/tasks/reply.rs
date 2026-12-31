//! An unsent meeting reply as seen from the invitation or the calendar.
//! It never changes the attendance the organizer has confirmed.

use fluxmail_proto::{
    EventTime, EventZone, FailureKind, InvitationResponse, OutboxItem, OutboxState,
};
use jiff::{Timestamp, tz::TimeZone};
use nsh_core::prelude::*;

use super::{OutboxAction, OutboxRequest, task_subject};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    store::{PendingReply, Store},
    ui::{self, ButtonSize, Icon, Variant},
};

pub(crate) fn calendar_time(time: &EventTime, inclusive_end: bool) -> Option<String> {
    if !time.all_day && time.zone != EventZone::Floating {
        return ui::message_date(time.seconds).map(|time| time.to_string());
    }
    // Floating times keep their wall clock. An all-day end is the day after the
    // last date on the invitation, so display its preceding calendar day.
    let at = Timestamp::from_second(time.seconds)
        .ok()?
        .to_zoned_datetime(TimeZone::UTC);
    let date = if inclusive_end {
        at.date().yesterday().ok()?
    } else {
        at.date()
    };
    let date = date.strftime(&nsh_core::t!("mail.date.full")).to_string();
    if time.all_day {
        Some(nsh_core::t!("mail.reader.invitation.all_day", date = date))
    } else {
        Some(format!("{date} {}", ui::wall_time(at.time())))
    }
}

fn instance_text(time: &EventTime) -> Option<String> {
    let when = calendar_time(time, false)?;
    Some(nsh_core::t!("calendar.delivery.instance", when = when))
}

pub(super) fn instance(item: &OutboxItem) -> Option<String> {
    instance_text(item.invitation_reply.as_ref()?.recurrence_id.as_ref()?)
}

fn scoped_subject(subject: &str, scope: Option<String>) -> SharedString {
    let subject = task_subject(subject);
    match scope {
        Some(label) => format!("{subject} · {label}").into(),
        None => subject,
    }
}

pub(super) fn subject(item: &OutboxItem) -> SharedString {
    scoped_subject(&item.subject, instance(item))
}

pub(crate) fn reply_status(item: &PendingReply) -> String {
    let answer = nsh_core::t!(match item.reply.response {
        InvitationResponse::Accepted => "mail.reader.invitation.accept",
        InvitationResponse::Tentative => "mail.reader.invitation.tentative",
        InvitationResponse::Declined => "mail.reader.invitation.decline",
    });
    let key = match &item.state {
        OutboxState::Working => "calendar.delivery.working",
        OutboxState::Failed(failure) if failure.kind == FailureKind::Unconfirmed => {
            "calendar.delivery.unconfirmed"
        }
        OutboxState::Failed(_) => "calendar.delivery.failed",
        OutboxState::Queued | OutboxState::Returned => "calendar.delivery.queued",
    };
    nsh_core::t!(key, answer = answer)
}

/// A series invitation may have queued answers for many individual dates.
/// Pin the selected one by outbox ID while the others leave the queue.
pub(crate) fn reply_delivery(
    store: Store,
    replies: Memo<Vec<PendingReply>>,
    recurring: bool,
) -> impl IntoElement {
    let nav = ensure_nav();
    let selected = signal(None);
    let busy = signal(false);
    let position = computed(move || {
        let id = selected.get();
        replies.with(|items| {
            let at = items
                .iter()
                .position(|item| Some(item.id) == id)
                .unwrap_or(0);
            (at, items.len())
        })
    });
    let step = move |forward| {
        let (at, _) = position.get_untracked();
        let next = if forward {
            at.saturating_add(1)
        } else {
            at.saturating_sub(1)
        };
        selected.set(replies.with_untracked(|items| items.get(next).map(|item| item.id)));
    };
    let chosen = computed(move || replies.with(|items| items.get(position.get().0).cloned()));
    when(
        move || position.get().1 != 0,
        move || {
            view()
                .gap_1()
                .child(when(
                    move || position.get().1 > 1,
                    move || {
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(view().flex_1().child(ui::caption(move || {
                                let (at, count) = position.get();
                                nsh_core::t!(
                                    "calendar.delivery.position",
                                    current = at + 1,
                                    count = count
                                )
                            })))
                            .child(
                                ui::icon_button(Icon::ChevronLeft, "calendar.delivery.previous")
                                    .disabled(move || busy.get() || position.get().0 == 0)
                                    .on_press(move || step(false)),
                            )
                            .child(
                                ui::icon_button(Icon::ChevronRight, "calendar.delivery.next")
                                    .disabled(move || {
                                        let (at, count) = position.get();
                                        busy.get() || at + 1 >= count
                                    })
                                    .on_press(move || step(true)),
                            )
                    },
                ))
                .child(dynamic(move || {
                    let item = chosen.get()?;
                    let id = item.id;
                    let scope = match &item.reply.recurrence_id {
                        Some(instance) => instance_text(instance),
                        None if recurring => Some(nsh_core::t!("calendar.reply.series")),
                        None => None,
                    };
                    let subject = scoped_subject(&item.subject, scope.clone());
                    let run = move |action| {
                        if busy.get_untracked()
                            || !chosen
                                .with_untracked(|row| row.as_ref().is_some_and(|row| row.id == id))
                        {
                            return;
                        }
                        busy.set(true);
                        let req = OutboxRequest {
                            id,
                            action,
                            subject: subject.clone(),
                            returned: false,
                            invitation: true,
                        };
                        store.run_operation(async move {
                            let subject = req.subject.clone();
                            if let Err(error) = req.run(store, nav, || {}).await {
                                store.report_for("notifications.outbox_action", subject, error);
                            }
                            busy.try_set(false);
                        });
                    };
                    let retry = run.clone();
                    let status = reply_status(&item);
                    let retryable =
                        matches!(item.state, OutboxState::Failed(_)) && item.can_replace();
                    Some(
                        view().gap_1().child(scope.map(ui::note)).child(
                            view()
                                .flex_row()
                                .items_center()
                                .flex_wrap()
                                .gap_1()
                                .child(ui::note(status))
                                .child(retryable.then(|| {
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Sm,
                                        tr("common.retry"),
                                    )
                                    .disabled(move || busy.get())
                                    .on_press(move || retry(OutboxAction::Retry))
                                }))
                                .child(item.cancelable.then(|| {
                                    ui::sized_button(
                                        Variant::Ghost,
                                        ButtonSize::Sm,
                                        tr("calendar.delivery.cancel"),
                                    )
                                    .disabled(move || busy.get())
                                    .on_press(move || run(OutboxAction::Cancel))
                                })),
                        ),
                    )
                }))
        },
    )
}
