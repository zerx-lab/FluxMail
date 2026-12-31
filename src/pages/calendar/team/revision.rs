//! Update one accepted invitation, without giving an editable draft the
//! original UID. The engine derives sender and recipients from its proof.
use super::super::{Planner, editor, model, model::When};
use super::{CHANGED, Request, clean, meeting_time, review};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, ButtonSize, Icon, Variant},
};
use fluxmail_proto::{
    CalendarKind, CalendarMeetingChange as Change, CalendarMeetingReview as Review,
    CalendarMeetingState as State, CalendarOccurrence, EventStatus, ParticipantRole,
};
use nsh_core::prelude::*;
use std::rc::Rc;

const OPEN: &str = "calendar.team.revision.open";

fn upcoming(when: When, now: i64) -> bool {
    if when.all_day {
        when.days().is_some_and(|(day, _)| day >= model::today())
    } else {
        when.start > now
    }
}

pub(in super::super) fn action(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
) -> Option<impl IntoElement> {
    if event.recurring
        || event.status != EventStatus::Confirmed
        || event.organizer.is_none()
        || event.attendees.is_empty()
    {
        return None;
    }
    let calendar = planner.calendar(event.calendar)?;
    if calendar.kind != CalendarKind::Invitations || !calendar.enabled {
        return None;
    }
    let account = calendar.account?;
    let store = planner.store;
    let guard = planner.calendar_guard(event.calendar);
    let (id, instance) = (event.event, event.instance);
    let event = Rc::clone(event);
    let original = When::of(&event);
    let key = computed(move || {
        if !upcoming(original, planner.now()) {
            return None;
        }
        let queue = store
            .outbox()
            .into_iter()
            .filter(|entry| entry.account == account)
            .map(|entry| (entry.id, entry.state, entry.partial, entry.accepted))
            .collect::<Vec<_>>();
        Some((
            store.sender_epoch(account),
            store.calendar_revision(),
            queue,
        ))
    });
    let answer = resource(
        move || key.get(),
        move |request, _| async move {
            let value = store.calendar_meeting_review(account, id, instance).await?;
            Ok::<_, Message>((request, value))
        },
    );
    Some(dynamic(move || {
        if answer.loading() || answer.error().is_some() || !guard() {
            return None;
        }
        let (request, review) = answer.get()?;
        if request != key.get()? {
            return None;
        }
        let review = review?;
        if review.state != State::Ready {
            let key = if review.state == State::Unconfirmed {
                "calendar.team.revision.uncertain"
            } else {
                "calendar.team.revision.pending"
            };
            return Some(ui::note(tr(key)).into_element());
        }
        let event = Rc::clone(&event);
        Some(
            ui::sized_icon_label_button(Variant::Outline, ButtonSize::Md, Icon::Calendar, tr(OPEN))
                .on_press(move || {
                    if !guard() {
                        return;
                    }
                    batch(|| {
                        planner.put_away();
                        planner.reminder.set(None);
                        planner.meeting_mail.set(Some(Request::Revision {
                            event: Rc::clone(&event),
                            review: review.clone(),
                        }));
                    });
                })
                .into_element(),
        )
    }))
}

#[derive(Clone, Copy)]
struct Fields {
    start: Signal<Option<i64>>,
    end: Signal<Option<i64>>,
    previous: Signal<Option<i64>>,
    place: Signal<String>,
    start_issue: Signal<bool>,
    end_issue: Signal<bool>,
    all_day: bool,
}

impl Fields {
    fn new(event: &CalendarOccurrence) -> Self {
        let original = When::of(event);
        let (first, last) = if original.all_day {
            original
                .days()
                .map(|(a, b)| (model::at_hour(a, 9), model::at_hour(b, 10)))
                .unwrap_or_default()
        } else {
            (Some(original.start), Some(original.end))
        };
        Self {
            start: signal(first),
            end: signal(last),
            previous: signal(first),
            place: signal(event.location.clone().unwrap_or_default()),
            start_issue: signal(false),
            end_issue: signal(false),
            all_day: event.all_day,
        }
    }

    fn moved(self) -> Option<i64> {
        let (old, next) = (self.previous.get_untracked()?, self.start.get_untracked()?);
        let end = self.end.get_untracked()?;
        if !self.all_day {
            return end.checked_add(next.checked_sub(old)?);
        }
        let zone = ui::local_zone();
        let days = model::days_between(
            model::date_in(old, zone.clone())?,
            model::date_in(next, zone.clone())?,
        );
        model::days_later(end, days, zone)
    }

    fn time(self) -> Option<When> {
        let (start, end) = (self.start.get()?, self.end.get()?);
        if self.all_day {
            let first = model::date_in(start, ui::local_zone())?;
            let last = model::date_in(end, ui::local_zone())?;
            if first > last {
                return None;
            }
            When::whole_days(first, last)
        } else {
            (end > start).then_some(When {
                start,
                end,
                all_day: false,
            })
        }
    }

    fn change(self, event: &CalendarOccurrence, now: i64) -> Result<Change, Message> {
        if self.start_issue.get() || self.end_issue.get() {
            return Err(Message::Label("calendar.team.revision.clock"));
        }
        let when = self
            .time()
            .filter(|time| upcoming(*time, now))
            .ok_or(Message::Label("calendar.team.revision.invalid"))?;
        let location = self.place.with(|value| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        });
        if when == When::of(event) && location == event.location {
            return Err(Message::Label("calendar.team.revision.same"));
        }
        Ok(Change::Update {
            start: when.start,
            end: when.end,
            location,
        })
    }
}

#[derive(Clone, Copy)]
struct Control {
    planner: Planner,
    busy: Signal<bool>,
    change: Signal<Option<Change>>,
    issue: Signal<Option<Message>>,
    conflict: Memo<Option<String>>,
}

fn place(value: Option<&str>) -> String {
    value
        .map(clean)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| nsh_core::t!("calendar.team.revision.none"))
}

fn original(event: &CalendarOccurrence, review: &Review, planner: Planner) -> View {
    let address = event
        .organizer
        .as_ref()
        .map(|who| who.address.clone())
        .unwrap_or_default();
    let sender = planner
        .store
        .accounts()
        .iter()
        .find(|account| account.id == review.account)
        .filter(|account| !account.address.as_str().eq_ignore_ascii_case(&address))
        .map_or_else(
            || address.clone(),
            |account| format!("{address} · {}", account.address),
        );
    ui::dialog_body()
        .gap_2()
        .child(ui::caption(clean(&event.summary)))
        .child(ui::note(nsh_core::t!(
            "calendar.team.revision.host",
            sender = sender
        )))
        .child(ui::note(nsh_core::t!(
            "calendar.team.revision.current",
            time = meeting_time(When::of(event)).unwrap_or_default()
        )))
        .child(ui::note(nsh_core::t!(
            "calendar.team.revision.location",
            place = place(event.location.as_deref())
        )))
}

fn conflict(control: Control) -> impl IntoElement {
    dynamic(move || control.conflict.get().map(ui::caution))
}

fn edit(
    control: Control,
    fields: Fields,
    event: Rc<CalendarOccurrence>,
    review: &Review,
) -> impl IntoElement + use<> {
    let changed = move || control.issue.set(None);
    let moving = move || {
        if let Some(next) = fields.moved() {
            fields.end.set(Some(next));
            fields.end_issue.set(false);
        }
        fields.previous.set(fields.start.get_untracked());
        changed();
    };
    let locked = move || control.busy.get();
    let check = move |picked| {
        !fields.all_day
            && ui::local_zone()
                .to_ambiguous_timestamp(picked)
                .unambiguous()
                .is_err()
    };
    let header = original(&event, review, control.planner)
        .child(ui::note(tr("calendar.team.revision.scope")))
        .child(ui::row_divider())
        .child(
            view()
                .gap_2()
                .style_when(|| !ui::is_compact(), |s| s.flex_row())
                .child(
                    view()
                        .min_w(px(0.0))
                        .style_when(|| !ui::is_compact(), |s| s.flex_1())
                        .child(
                            ui::date_time_field(
                                "calendar.field.start",
                                fields.start,
                                "calendar.pick_time",
                            )
                            .date_only(move || fields.all_day)
                            .disabled(locked)
                            .on_pick(move |value| fields.start_issue.set(check(value)))
                            .on_edit(moving),
                        ),
                )
                .child(
                    view()
                        .min_w(px(0.0))
                        .style_when(|| !ui::is_compact(), |s| s.flex_1())
                        .child(
                            ui::date_time_field(
                                "calendar.field.end",
                                fields.end,
                                "calendar.pick_time",
                            )
                            .date_only(move || fields.all_day)
                            .after(move || fields.start.get())
                            .disabled(locked)
                            .on_pick(move |value| fields.end_issue.set(check(value)))
                            .on_edit(changed),
                        ),
                ),
        )
        .child(ui::note(move || {
            if fields.all_day {
                nsh_core::t!("office.meeting.inclusive")
            } else {
                nsh_core::t!(
                    "office.meeting.zone",
                    zone = model::zone_label(
                        &ui::local_zone(),
                        fields.start.get().unwrap_or_default()
                    )
                )
            }
        }))
        .child(conflict(control))
        .child(
            ui::text_field("mail.reader.invitation.location", fields.place)
                .optional()
                .placeholder("calendar.field.location_placeholder")
                .disabled(locked)
                .on_edit(changed),
        )
        .child(
            ui::button(Variant::Danger, tr("calendar.team.revision.cancel"))
                .disabled(locked)
                .on_press(move || {
                    changed();
                    control.change.set(Some(Change::Cancel));
                }),
        );
    view()
        .min_h(px(0.0))
        .flex_1()
        .child(scroll().flex_1().min_h(px(0.0)).child(header))
        .child(issue(control))
        .child(ui::dialog_footer(
            ui::button(Variant::Primary, tr("calendar.team.revision.review"))
                .disabled(locked)
                .on_press(move || {
                    let now = ui::now_seconds().unwrap_or_else(|| control.planner.now());
                    match untracked(|| fields.change(&event, now)) {
                        Ok(change) => {
                            changed();
                            control.change.set(Some(change));
                        }
                        Err(error) => control.issue.set(Some(error)),
                    }
                }),
        ))
}

fn issue(control: Control) -> impl IntoElement {
    dynamic(move || {
        control
            .issue
            .get()
            .map(|error| view().px_5().py_2().child(ui::inline_error(error.text())))
    })
}

fn check(
    control: Control,
    event: Rc<CalendarOccurrence>,
    snapshot: Review,
    change: Change,
) -> impl IntoElement {
    let cancellation = matches!(change, Change::Cancel);
    let mut header = original(&event, &snapshot, control.planner).child(ui::row_divider());
    if let Change::Update {
        start,
        end,
        location,
    } = &change
    {
        let time = When {
            start: *start,
            end: *end,
            all_day: event.all_day,
        };
        header = header
            .child(ui::caption(nsh_core::t!(
                "calendar.team.revision.new_time",
                time = meeting_time(time).unwrap_or_default()
            )))
            .child(ui::note(nsh_core::t!(
                "calendar.team.revision.new_place",
                place = place(location.as_deref())
            )))
            .child(conflict(control));
    }
    let notice = if cancellation {
        "calendar.team.revision.withdraw"
    } else {
        "calendar.team.revision.notify"
    };
    let header = header
        .child(
            event
                .description
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|description| {
                    view()
                        .gap_1()
                        .child(ui::caption(tr("calendar.team.revision.original_notes")))
                        .child(ui::note(description.to_owned()))
                }),
        )
        .child(if cancellation {
            ui::caution(tr(notice)).into_element()
        } else {
            ui::note(tr(notice)).into_element()
        })
        .child(ui::caption(nsh_core::t!(
            "calendar.team.revision.people",
            count = event.attendees.len()
        )));
    let guests = Rc::clone(&event);
    let list = nsh_core::element::list(guests.attendees.len(), move |at| {
        let guests = Rc::clone(&guests);
        let guest = computed(move || guests.attendees.get(at.index()).cloned());
        view()
            .px_5()
            .py_2()
            .gap_1()
            .child(ui::caption(move || {
                guest.get().map(|p| p.address).unwrap_or_default()
            }))
            .child(ui::note(move || {
                guest
                    .get()
                    .map(|p| {
                        let role = if p.role == ParticipantRole::Optional {
                            "calendar.team.roster.optional"
                        } else {
                            "calendar.team.roster.required"
                        };
                        let mut label = nsh_core::t!(role);
                        if p.status == fluxmail_proto::ParticipationStatus::Declined {
                            label.push_str(" · ");
                            label.push_str(&nsh_core::t!("mail.reader.invitation.declined"));
                        }
                        p.name.map_or_else(
                            || label.clone(),
                            |name| format!("{} · {label}", clean(&name)),
                        )
                    })
                    .unwrap_or_default()
            }))
    })
    .header(header)
    .estimated_item_size(px(55.0))
    .min_h(px(0.0))
    .flex_1();
    let (variant, action) = if cancellation {
        (Variant::Danger, "calendar.team.revision.send_cancel")
    } else {
        (Variant::Primary, "calendar.team.revision.send_update")
    };
    let owner = Owner::current();
    let guard = control.planner.calendar_guard(event.calendar);
    let locked = move || control.busy.get();
    let send = move || {
        if untracked(locked) {
            return;
        }
        let event = Rc::clone(&event);
        let expected = snapshot.clone();
        let change = change.clone();
        let planner = control.planner;
        let store = planner.store;
        control.busy.set(true);
        control.issue.set(None);
        store.run_operation(async move {
            let result = async {
                let current = review(store, &event, false).await?;
                if !owner.is_live()
                    || !guard()
                    || current.confirmed_organizer != Some(expected.identity)
                    || current.invitation_account != Some(expected.account)
                {
                    return Err(CHANGED);
                }
                let now = ui::now_seconds().ok_or(CHANGED)?;
                if !upcoming(When::of(&event), now) {
                    return Err(CHANGED);
                }
                if let Change::Update { start, end, .. } = &change
                    && !upcoming(
                        When {
                            start: *start,
                            end: *end,
                            all_day: event.all_day,
                        },
                        now,
                    )
                {
                    return Err(Message::Label("calendar.team.revision.invalid"));
                }
                store
                    .revise_calendar_meeting(expected, change)
                    .await
                    .map_err(|_| Message::Label("calendar.team.revision.failed"))
            }
            .await;
            if !owner.is_live() {
                return;
            }
            control.busy.set(false);
            match result {
                Ok(()) => {
                    planner.meeting_mail.set(None);
                    store
                        .notifications()
                        .done(nsh_core::t!("calendar.team.revision.queued"));
                }
                Err(error) => control.issue.set(Some(error)),
            }
        });
    };
    view()
        .min_h(px(0.0))
        .flex_1()
        .child(list)
        .child(issue(control))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("nav.back"))
                        .disabled(locked)
                        .on_press(move || {
                            control.issue.set(None);
                            control.change.set(None);
                        }),
                )
                .child(
                    ui::button(variant, tr(action))
                        .disabled(locked)
                        .busy(locked)
                        .on_press(send),
                ),
        ))
}

pub(super) fn dialog(
    planner: Planner,
    event: Rc<CalendarOccurrence>,
    review: Review,
) -> impl IntoElement {
    planner.store.notifications().defer_sync();
    let fields = Fields::new(&event);
    let interval = computed(move || fields.time().and_then(When::instants));
    let control = Control {
        planner,
        busy: signal(false),
        change: signal(None),
        issue: signal(None),
        conflict: editor::conflicts(planner, interval, Some(editor::Editing::single(&event))),
    };
    let close = move || {
        if !control.busy.get_untracked() {
            planner.meeting_mail.set(None)
        }
    };
    let title = move || {
        control.change.with(|state| {
            nsh_core::t!(match state {
                Some(Change::Update { .. }) => "calendar.team.revision.review_update",
                Some(Change::Cancel) => "calendar.team.revision.review_cancel",
                None => OPEN,
            })
        })
    };
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |style| style.flex_1())
        .style_when(
            || !ui::is_compact(),
            |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
        )
        .child(ui::dialog_header_with_disabled_close(
            title,
            move || control.busy.get(),
            close,
        ))
        .child(dynamic(move || {
            let change = control.change.get();
            Some(untracked(|| match change {
                Some(change) => {
                    check(control, Rc::clone(&event), review.clone(), change).into_element()
                }
                None => edit(control, fields, Rc::clone(&event), &review).into_element(),
            }))
        }));
    let back = move || {
        if !control.busy.get_untracked() && control.change.with_untracked(Option::is_some) {
            control.issue.set(None);
            control.change.set(None);
        } else {
            close();
        }
    };
    ui::modal(title, px(540.0), ui::ModalPlacement::Adaptive, back, body)
}
