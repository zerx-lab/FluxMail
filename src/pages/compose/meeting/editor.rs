//! Apply only confirmed meeting details to this compose tab. Dismissing the
//! form or removing the calendar part never edits the letter or its recipients.

use fluxmail_proto::{InvitationMethod, NewInvitation};
use nsh_core::prelude::*;

use super::{Control, Store, Variant, supported, time, tr, ui};

fn optional(value: String) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub(super) fn dialog(
    control: Control,
    store: Store,
    dirty: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let original = control.invite.get_untracked();
    let existing = original.is_some();
    let editable = original.as_ref().is_none_or(supported);
    let times = if let Some(invite) = &original {
        time::picks(invite, ui::local_zone())
    } else {
        time::suggested().and_then(|start| Some((start, start.checked_add(3600)?)))
    };
    let start = signal(times.map(|pair| pair.0));
    let previous = signal(start.get_untracked());
    let end = signal(times.map(|pair| pair.1));
    let all_day = signal(original.as_ref().is_some_and(|invite| invite.start.all_day));
    let location = signal(
        original
            .as_ref()
            .and_then(|invite| invite.location.clone())
            .unwrap_or_default(),
    );
    let details = signal(
        original
            .as_ref()
            .and_then(|invite| invite.description.clone())
            .unwrap_or_default(),
    );
    let changed = signal(false);
    let confirming = signal(false);
    let locked = move || confirming.get() || control.busy.get();
    let problem = signal((!editable).then_some("office.meeting.unsupported"));
    let edited = move || {
        changed.set(true);
        problem.set(None);
    };
    let move_start = move || {
        let next = start.get_untracked();
        // Keep the length of a timed meeting when picking a different day.
        // For date ranges, keep the last day unless the new start overtakes it.
        if let (Some(new), Some(old), Some(until)) =
            (next, previous.get_untracked(), end.get_untracked())
        {
            if all_day.get_untracked() {
                if new > until {
                    end.set(Some(new));
                }
            } else if until > old {
                end.set(
                    until
                        .checked_sub(old)
                        .and_then(|duration| new.checked_add(duration)),
                );
            }
        }
        previous.set(next);
        edited();
    };
    let close = move || {
        control.open.try_set(false);
    };
    let confirm = move |remove: bool| {
        if untracked(locked) {
            return;
        }
        if !remove && !changed.get_untracked() {
            close();
            return;
        }
        let (title, hint, verb) = if remove {
            (
                "office.meeting.remove_title",
                "office.meeting.remove_hint",
                "office.meeting.remove",
            )
        } else {
            (
                "office.meeting.discard_title",
                "office.meeting.discard_hint",
                "office.meeting.discard",
            )
        };
        confirming.set(true);
        spawn(async move {
            let answer = ui::confirm_destructive(nsh_core::t!(title), hint, verb).await;
            confirming.try_set(false);
            match answer {
                Ok(true)
                    if control.open.try_get() == Some(true)
                        && control.busy.try_get() == Some(false) =>
                {
                    batch(|| {
                        if remove {
                            control.invite.set(None);
                            control.source.set(None);
                            dirty();
                        }
                        close();
                    });
                }
                Err(error) => store.report("compose.review.failed", error),
                _ => {}
            }
        });
    };
    let dismiss = move || confirm(false);
    let apply = move || {
        if !editable || untracked(locked) {
            return;
        }
        let times = start
            .get_untracked()
            .zip(end.get_untracked())
            .and_then(|(start, end)| {
                time::event_times(start, end, all_day.get_untracked(), ui::local_zone())
            });
        let Some((start, end)) = times else {
            problem.set(Some("office.meeting.invalid"));
            return;
        };
        if !existing || changed.get_untracked() {
            let invite = NewInvitation {
                method: InvitationMethod::Request,
                uid: None,
                sequence: 0,
                summary: None,
                location: optional(location.get_untracked()),
                description: optional(details.get_untracked()),
                start,
                end: Some(end),
                recurrence: None,
                attendees: Vec::new(),
            };
            if !supported(&invite) {
                problem.set(Some("office.meeting.invalid"));
                return;
            }
            control.invite.set(Some(invite));
            dirty();
        }
        close();
    };
    let title = tr(if existing {
        "office.meeting.edit"
    } else {
        "office.meeting.title"
    });
    let body = ui::dialog_body()
        .gap_3()
        .child(ui::note(tr("office.meeting.hint")))
        .child(
            ui::switch_row(
                "calendar.all_day",
                None,
                move || all_day.get(),
                move |next| {
                    all_day.set(next);
                    edited();
                },
            )
            .disabled(locked),
        )
        .child(
            view()
                .gap_3()
                .style_when(|| !ui::is_compact(), |s| s.flex_row())
                .child(
                    view()
                        .min_w(px(0.0))
                        .style_when(|| !ui::is_compact(), |s| s.flex_1())
                        .child(
                            ui::date_time_field(
                                "calendar.field.start",
                                start,
                                "calendar.pick_time",
                            )
                            .past()
                            .date_only(move || all_day.get())
                            .disabled(locked)
                            .on_edit(move_start),
                        ),
                )
                .child(
                    view()
                        .min_w(px(0.0))
                        .style_when(|| !ui::is_compact(), |s| s.flex_1())
                        .child(
                            ui::date_time_field("calendar.field.end", end, "calendar.pick_time")
                                .past()
                                .after(move || start.get())
                                .date_only(move || all_day.get())
                                .disabled(locked)
                                .on_edit(edited),
                        ),
                ),
        )
        .child(ui::note(move || {
            if all_day.get() {
                nsh_core::t!("office.meeting.inclusive")
            } else {
                let zone = nsh_core::t!("office.meeting.zone", zone = time::zone());
                if let Some((from, until)) = start
                    .get()
                    .zip(end.get())
                    .and_then(|(a, b)| ui::clock_change_times(a, b))
                {
                    let range = nsh_core::t!("calendar.range", start = from, end = until);
                    format!("{zone} · {range}")
                } else {
                    zone
                }
            }
        }))
        .child(super::conflicts::notice(
            store,
            control.source.get_untracked(),
            start,
            end,
            all_day,
        ))
        .child(
            ui::text_field("mail.reader.invitation.location", location)
                .placeholder("calendar.field.location_placeholder")
                .optional()
                .disabled(locked)
                .on_edit(edited),
        )
        .child(
            ui::text_field("office.meeting.details", details)
                .placeholder("office.meeting.details_hint")
                .optional()
                .multiline()
                .disabled(locked)
                .on_edit(edited),
        )
        .child(ui::note(tr("office.meeting.visibility")))
        .child(existing.then(|| {
            ui::button(Variant::Danger, tr("office.meeting.remove"))
                .disabled(locked)
                .on_press(move || confirm(true))
        }));
    let footer = ui::dialog_footer(
        view()
            .flex_1()
            .gap_2()
            .child(when(
                move || problem.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        problem
                            .get()
                            .map_or_else(String::new, |key| nsh_core::t!(key))
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(locked)
                            .on_press(dismiss),
                    )
                    .child(
                        ui::button(
                            Variant::Primary,
                            tr(if existing {
                                "office.meeting.apply"
                            } else {
                                "office.meeting.add_confirm"
                            }),
                        )
                        .disabled(move || locked() || !editable)
                        .on_press(apply),
                    ),
            ),
    );
    ui::modal(
        title,
        px(520.0),
        ui::ModalPlacement::Adaptive,
        dismiss,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 700.0))),
            )
            .child(ui::dialog_title(title, dismiss))
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(body),
            )
            .child(footer),
    )
}
