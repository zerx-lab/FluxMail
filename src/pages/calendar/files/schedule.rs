//! A named rota can be picked from different downloads. Standard desktop
//! imports retain only the digest of the selected file path. Confirm changes
//! individually and never treat missing events as deletions.
mod instances;

use super::super::{Planner, model, moves, peek};
use crate::{
    i18n::tr,
    mail_security::review_text,
    store::Message,
    ui::{self, ButtonSize, Icon, Variant},
};
use fluxmail_proto::{
    Bytes, Calendar, CalendarEvent, CalendarSchedule, EventStatus, EventTime, EventZone,
    Participant, ScheduleSource,
};
use jiff::{Timestamp, tz::TimeZone};
use nsh_core::prelude::*;
use std::{collections::BTreeSet, rc::Rc};

#[derive(PartialEq)]
pub(in super::super) enum Session {
    Named(Calendar),
    Review(Rc<Review>),
}

#[derive(PartialEq)]
pub(in super::super) struct Review {
    calendar: Calendar,
    source: ScheduleSource,
    name: String,
    data: Bytes,
    plan: CalendarSchedule,
}

pub(in super::super) fn named(planner: Planner, calendar: Calendar) {
    super::next_import(planner);
    planner
        .schedule
        .set(Some(Rc::new(Session::Named(calendar))));
}

pub(super) fn open(
    planner: Planner,
    calendar: Calendar,
    source: ScheduleSource,
    name: String,
    data: Bytes,
    mut plan: CalendarSchedule,
) {
    // Review updates first. An optional bulk action only ever checks new events.
    plan.entries.sort_by_key(|item| item.previous.is_none());
    planner
        .schedule
        .set(Some(Rc::new(Session::Review(Rc::new(Review {
            calendar,
            source,
            name,
            data,
            plan,
        })))));
}

pub(in super::super) fn overlay(planner: Planner) -> impl IntoElement {
    dynamic(move || {
        planner.schedule.get().map(|session| {
            untracked(|| {
                planner.store.notifications().defer_sync();
                let control = Control {
                    planner,
                    busy: signal(false),
                    issue: signal(None),
                    owner: Owner::current(),
                };
                match &*session {
                    Session::Named(calendar) => choose(control, calendar.clone()).into_element(),
                    Session::Review(state) => review(control, Rc::clone(state)).into_element(),
                }
            })
        })
    })
}

#[derive(Clone, Copy)]
struct Control {
    planner: Planner,
    busy: Signal<bool>,
    issue: Signal<Option<Message>>,
    owner: Owner,
}

impl Control {
    fn frame(
        self,
        title: &'static str,
        body: impl IntoElement,
        action: impl IntoElement,
    ) -> impl IntoElement {
        let close = move || {
            if !self.busy.get_untracked() {
                self.planner.schedule.set(None);
            }
        };
        let board = view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |style| style.flex_1())
            .style_when(
                || !ui::is_compact(),
                |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
            )
            .child(ui::dialog_header(tr(title), close))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(ui::dialog_body().gap_3().child(body)),
            )
            .child(dynamic(move || {
                self.issue
                    .get()
                    .map(|error| view().px_5().py_2().child(ui::inline_error(error.text())))
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Ghost, tr("common.cancel"))
                            .disabled(move || self.busy.get())
                            .on_press(close),
                    )
                    .child(action),
            ));
        ui::modal(
            tr(title),
            px(550.0),
            ui::ModalPlacement::Adaptive,
            close,
            board,
        )
    }
}

fn choose(control: Control, calendar: Calendar) -> impl IntoElement {
    let store = control.planner.store;
    let name = signal(String::new());
    let names = resource(
        || Some(()),
        move |_, _| async move { store.calendar_schedule_names(calendar.id).await },
    );
    let invalid = move || {
        name.with(|value| {
            let value = value.trim();
            value.is_empty() || value.chars().count() > 100 || value.chars().any(char::is_control)
        })
    };
    let pick = move || {
        if control.busy.get_untracked() || untracked(invalid) {
            return;
        }
        let calendar = calendar.clone();
        let name = name.get_untracked().trim().to_owned();
        control.issue.set(None);
        control.busy.set(true);
        store.run_operation(async move {
            let selected = async {
                let Some((_, data, _)) = super::pick().await? else {
                    return Ok(None);
                };
                let source = ScheduleSource::Named(name.clone());
                let plan = store
                    .calendar_schedule(calendar.id, source.clone(), data.clone())
                    .await?;
                Ok::<_, Message>(Some((source, data, plan)))
            }
            .await;
            if !control.owner.is_live() {
                return;
            }
            control.busy.set(false);
            match selected {
                Ok(Some((source, data, plan))) => {
                    open(control.planner, calendar, source, name, data, plan)
                }
                Ok(None) => {}
                Err(issue) => control.issue.set(Some(issue)),
            }
        });
    };
    let body = view()
        .gap_3()
        .child(ui::note(tr("calendar.schedule.help")))
        .child(
            ui::text_field("calendar.schedule.name", name)
                .auto_focus()
                .disabled(move || control.busy.get()),
        )
        .child(when(
            move || invalid() && name.with(|value| !value.trim().is_empty()),
            move || ui::inline_error(tr("calendar.schedule.name_error")),
        ))
        .child(dynamic(move || {
            if names.error().is_some() {
                return Some(
                    ui::retry_state("calendar.load_failed", move || names.refetch()).into_element(),
                );
            }
            let values = names
                .get()?
                .into_iter()
                .map(|value| {
                    let title = value.clone();
                    let check = value.clone();
                    ui::check_menu_item(
                        move || title.clone(),
                        move || name.with(|text| text.trim() == check),
                        move || name.set(value.clone()),
                    )
                })
                .collect::<Vec<_>>();
            if values.is_empty() {
                return None;
            }
            Some(
                ui::trailing_menu(ui::menu_button(
                    ButtonSize::Md,
                    tr("calendar.schedule.reuse"),
                    tr("calendar.schedule.reuse"),
                ))
                .children(values)
                .into_element(),
            )
        }));
    control.frame(
        "calendar.schedule.title",
        body,
        ui::button(Variant::Primary, tr("calendar.schedule.pick"))
            .disabled(move || control.busy.get() || invalid())
            .busy(move || control.busy.get())
            .on_press(pick),
    )
}

fn stamp(time: &EventTime) -> Option<String> {
    if time.all_day {
        return Some(model::day_title(model::date_in(
            time.seconds,
            TimeZone::UTC,
        )?));
    }
    // A named zone and UTC can share today's offset but change later
    // occurrences by an hour. A floating value follows the viewer's clock,
    // so show the written time without assigning a fixed offset to it.
    let (zone, label) = match &time.zone {
        EventZone::Named(name) => (TimeZone::get(name).ok()?, name.clone()),
        EventZone::Utc => (TimeZone::UTC, "UTC".to_owned()),
        EventZone::Floating => (TimeZone::UTC, nsh_core::t!("calendar.schedule.floating")),
    };
    let at = Timestamp::from_second(time.seconds)
        .ok()?
        .to_zoned_datetime(zone);
    let mut clock = ui::precise_wall_time(at.time());
    if time.zone != EventZone::Floating {
        clock = nsh_core::t!(
            "calendar.zone.offset",
            time = clock,
            offset = at.strftime("%:z").to_string()
        );
    }
    Some(nsh_core::t!(
        "calendar.schedule.clock",
        time = nsh_core::t!(
            "calendar.zone.date",
            date = model::day_title(at.date()),
            time = clock
        ),
        zone = label
    ))
}

fn range(start: &EventTime, end: &EventTime) -> String {
    let mut end = end.clone();
    if end.all_day {
        end.seconds = end.seconds.saturating_sub(86_400);
    }
    let first = stamp(start).unwrap_or_default();
    let last = stamp(&end).unwrap_or_default();
    if start.all_day && first == last {
        first
    } else {
        nsh_core::t!("calendar.range", start = first, end = last)
    }
}

fn person(who: &Participant) -> String {
    review_text(&peek::person(who))
}

fn roster(people: &[Participant]) -> String {
    people
        .iter()
        .map(|who| {
            let detail = nsh_core::t!(
                "calendar.schedule.guest",
                person = person(who),
                role = nsh_core::t!(moves::role_key(who.role)),
                status = nsh_core::t!(moves::status_key(who.status))
            );
            if who.rsvp {
                nsh_core::t!("calendar.schedule.rsvp", detail = detail)
            } else {
                detail
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn field_value(field: &'static str, value: &str) -> String {
    // An explicitly blank override clears the series value. A note can
    // itself say "Cleared", so keep that action outside the value slot.
    if value.is_empty() {
        return nsh_core::t!(
            "calendar.schedule.field_cleared",
            field = nsh_core::t!(field)
        );
    }
    // Only the preview supplies line breaks between fields. Show any
    // in the file as codes and distinguish those from literal markers.
    nsh_core::t!(
        "calendar.field_value",
        field = nsh_core::t!(field),
        value = review_text(value)
    )
}

fn describe(event: &CalendarEvent, show_status: bool) -> String {
    let mut lines = vec![review_text(&event.summary), range(&event.start, &event.end)];
    if show_status {
        let status = match event.status {
            EventStatus::Tentative => "mail.reader.invitation.tentative",
            EventStatus::Confirmed => "calendar.schedule.confirmed",
            EventStatus::Cancelled => "calendar.schedule.cancelled",
        };
        lines.push(field_value(
            "calendar.schedule.status",
            &nsh_core::t!(status),
        ));
    }
    for (field, value) in [
        ("mail.reader.invitation.location", &event.location),
        ("calendar.field.description", &event.description),
    ] {
        if let Some(value) = value {
            lines.push(field_value(field, value));
        }
    }
    if let Some(rule) = &event.recurrence {
        lines.push(rule.clone());
    }
    if event.transparent {
        lines.push(nsh_core::t!("calendar.available.badge"));
    }
    if let Some(organizer) = &event.organizer {
        lines.push(nsh_core::t!(
            "calendar.field_value",
            field = nsh_core::t!("mail.reader.invitation.organizer"),
            value = person(organizer)
        ));
    }
    if !event.attendees.is_empty() {
        lines.push(nsh_core::t!(
            "calendar.schedule.people",
            addresses = roster(&event.attendees)
        ));
    }
    if !event.exdates.is_empty() || !event.overrides.is_empty() {
        lines.push(nsh_core::t!(
            "calendar.schedule.instances",
            exceptions = event.overrides.len(),
            skipped = event.exdates.len()
        ));
    }
    // File text must not reorder the surrounding confirmation.
    lines.join("\n").replace(['\u{202e}', '\u{202d}'], "")
}

fn review(control: Control, state: Rc<Review>) -> impl IntoElement {
    let store = control.planner.store;
    let total = state.plan.entries.len();
    let report = state.plan.report;
    let index = signal(0_usize);
    let selected = signal(BTreeSet::<usize>::new());
    let changes = state
        .plan
        .entries
        .iter()
        .take_while(|row| row.previous.is_some())
        .count();
    let checked = move || selected.with(BTreeSet::len);
    let busy = move || control.busy.get();
    let title = nsh_core::t!(
        "calendar.schedule.destination",
        calendar = state.calendar.name.clone(),
        source = state.name.clone()
    );
    let summary = nsh_core::t!(
        "calendar.schedule.summary",
        changes = changes,
        new = report.add,
        duplicates = report.duplicates,
        skipped = report.skipped
    );
    let protected = state.plan.protected;
    let plan = Rc::clone(&state);
    let body = view()
        .gap_2()
        .child(ui::note(title))
        .child(ui::caption(summary))
        .child(ui::caption(tr("calendar.schedule.policy")))
        .child((protected > 0).then(|| {
            ui::caution(move || nsh_core::t!("calendar.schedule.protected", count = protected))
        }))
        .child((report.alarms_skipped > 0).then(|| {
            ui::note(move || {
                nsh_core::t!(
                    "calendar.file.alarms_skipped",
                    count = report.alarms_skipped
                )
            })
        }))
        .child((report.add > 1).then(|| {
            ui::switch_row(
                "calendar.schedule.all_new",
                None,
                move || selected.with(|picked| (changes..total).all(|i| picked.contains(&i))),
                move |on| {
                    selected.update(|picked| {
                        if on {
                            picked.extend(changes..total);
                        } else {
                            picked.retain(|i| *i < changes);
                        }
                    })
                },
            )
            .disabled(busy)
        }))
        .child((total > 0).then(|| {
            view()
                .gap_2()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            ui::icon_button(Icon::ChevronLeft, "calendar.schedule.previous")
                                .disabled(move || busy() || index.get() == 0)
                                .on_press(move || {
                                    index.update(|value| *value = value.saturating_sub(1))
                                }),
                        )
                        .child(ui::caption(move || {
                            nsh_core::t!(
                                "calendar.schedule.position",
                                index = index.get() + 1,
                                total = total
                            )
                        }))
                        .child(
                            ui::icon_button(Icon::ChevronRight, "calendar.schedule.next")
                                .disabled(move || busy() || index.get() + 1 >= total)
                                .on_press(move || {
                                    index.update(|value| {
                                        *value = (*value + 1).min(total.saturating_sub(1))
                                    })
                                }),
                        ),
                )
                .child(dynamic(move || {
                    let position = index.get();
                    let row = plan.plan.entries.get(position)?;
                    let old = row.previous.as_deref();
                    // The ordinary confirmed state is implicit unless one side
                    // of the comparison is tentative or cancelled.
                    let show_status = row.incoming.status != EventStatus::Confirmed
                        || old.is_some_and(|event| event.status != EventStatus::Confirmed);
                    let title = if old.is_some() {
                        "calendar.schedule.accept"
                    } else {
                        "calendar.schedule.add"
                    };
                    let uid = nsh_core::t!("calendar.schedule.uid", uid = row.incoming.uid.clone());
                    Some(
                        view()
                            .gap_2()
                            .child(
                                ui::switch_row(
                                    title,
                                    None,
                                    move || selected.with(|picked| picked.contains(&position)),
                                    move |on| {
                                        selected.update(|picked| {
                                            if on {
                                                picked.insert(position);
                                            } else {
                                                picked.remove(&position);
                                            }
                                        })
                                    },
                                )
                                .disabled(busy),
                            )
                            .child(ui::caption(uid))
                            .child(instances::review(&plan, position, control.busy))
                            .child(old.map(|event| {
                                view()
                                    .gap_1()
                                    .child(ui::caption(tr("calendar.schedule.before")))
                                    .child(ui::note(describe(event, show_status)))
                                    .child(ui::row_divider())
                            }))
                            .child(ui::caption(tr("calendar.schedule.after")))
                            .child(ui::note(describe(&row.incoming, show_status)))
                            .into_element(),
                    )
                }))
        }));
    let write = move || {
        if control.busy.get_untracked() || selected.with_untracked(BTreeSet::is_empty) {
            return;
        }
        let chosen = selected.with_untracked(|items| {
            items
                .iter()
                .filter_map(|&i| {
                    state
                        .plan
                        .entries
                        .get(i)
                        .map(|row| row.incoming.uid.clone())
                })
                .collect::<Vec<_>>()
        });
        let count = chosen.len();
        let data = Rc::clone(&state);
        control.busy.set(true);
        control.issue.set(None);
        store.run_operation(async move {
            let result = store
                .apply_calendar_schedule(
                    data.calendar.id,
                    data.source.clone(),
                    data.data.clone(),
                    data.plan.revision.clone(),
                    chosen,
                )
                .await;
            if !control.owner.is_live() {
                return;
            }
            control.busy.set(false);
            match result {
                Ok(()) => {
                    control.planner.schedule.set(None);
                    super::result(
                        control.planner,
                        nsh_core::t!("calendar.schedule.applied", count = count),
                    );
                }
                Err(_) => control
                    .issue
                    .set(Some(Message::Label("calendar.schedule.stale"))),
            }
        });
    };
    control.frame(
        "calendar.schedule.review",
        body,
        ui::button(Variant::Primary, move || {
            nsh_core::t!("calendar.schedule.apply", count = checked())
        })
        .disabled(move || busy() || checked() == 0)
        .busy(busy)
        .on_press(write),
    )
}
