//! Expand once per year, using the same exceptions and enabled calendars as
//! the grid. Typing only filters that answer, including changed instances.

use super::{
    Planner,
    model::{self, Period, Range, When},
    moves,
};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Icon},
};
use fluxmail_proto::CalendarOccurrence;
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(PartialEq)]
struct Hit {
    event: Rc<CalendarOccurrence>,
    words: String,
}

impl Hit {
    fn new(event: CalendarOccurrence) -> Self {
        let mut text = vec![
            event.summary.as_str(),
            event.location.as_deref().unwrap_or_default(),
            event.description.as_deref().unwrap_or_default(),
        ];
        for person in event.organizer.iter().chain(&event.attendees) {
            text.push(&person.address);
            if let Some(name) = person.name.as_deref() {
                text.push(name);
            }
        }
        let words = text.join("\n").to_lowercase();
        Self {
            event: Rc::new(event),
            words,
        }
    }
}

fn reveal(planner: Planner, event: Rc<CalendarOccurrence>, details: bool) {
    planner.searching.set(false);
    if let Some((date, _)) = When::of(&event).days() {
        planner.go_to(date);
    }
    if details && let Some(calendar) = untracked(|| planner.calendar(event.calendar)) {
        if !calendar.read_only {
            planner.open(event);
        } else if let Some(message) = event.message {
            moves::open_mail(planner, message, &event);
        }
    }
}

/// Same-titled meetings in a year's results need dates as well as hours.
/// A timed end at midnight names the next day, while an all-day end is
/// exclusive and should name the last date occupied.
fn result_time(when: When) -> String {
    let Some((first, last)) = when.days() else {
        return when.text();
    };
    let last = if when.all_day {
        last
    } else {
        model::date_in(when.end, ui::local_zone()).unwrap_or(last)
    };
    nsh_core::t!(
        "calendar.find.when",
        date = model::days_title(first, last),
        time = when.text()
    )
}

pub(super) fn dialog(planner: Planner) -> impl IntoElement {
    ui::defer_form_sync();
    let store = planner.store;
    let anchor = signal(planner.anchor.get_untracked());
    let needle = signal(String::new());
    let close = move || planner.searching.set(false);
    let source = resource(
        move || {
            Some((
                Range::shown(Period::Year, anchor.get()),
                store.calendar_revision(),
            ))
        },
        move |(range, revision), _| async move {
            let (from, to) = range
                .instants()
                .ok_or(Message::Label("calendar.load_failed"))?;
            let zone = ui::local_zone().iana_name().map(str::to_owned);
            // Whole-day dates are stored at UTC midnight. Near New Year a
            // neighbouring year's day can overlap this local year in UTC.
            let found = store.calendar_events(from, to, zone).await?;
            let mut local = found
                .into_iter()
                .filter_map(|event| {
                    let (start, end) = When::of(&event).instants()?;
                    (start < to && end > from).then_some((start, event))
                })
                .collect::<Vec<_>>();
            local.sort_by_key(|(start, _)| *start);
            Ok::<_, Message>((
                revision,
                Rc::new(
                    local
                        .into_iter()
                        .map(|(_, event)| Hit::new(event))
                        .collect::<Vec<_>>(),
                ),
            ))
        },
    );
    let results = computed(move || {
        if source.loading() || source.error().is_some() {
            return Rc::new(Vec::new());
        }
        let words = needle.get().to_lowercase();
        let terms = words.split_whitespace().collect::<Vec<_>>();
        Rc::new(
            source
                .get()
                .filter(|(revision, _)| *revision == store.calendar_revision())
                .map(|(_, entries)| {
                    entries
                        .iter()
                        .filter(|entry| terms.iter().all(|term| entry.words.contains(term)))
                        .map(|entry| Rc::clone(&entry.event))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        )
    });
    let line_count = move || results.with(|events| events.len());
    let first = move || {
        if let Some(event) = results.with_untracked(|events| events.first().cloned()) {
            reveal(planner, event, true);
        }
    };
    let list = nsh_core::element::list(line_count, move |at| {
        let item = computed(move || results.with(|events| events.get(at.index()).cloned()));
        let title = move || {
            item.get()
                .map(|event| moves::titled(&event.summary))
                .unwrap_or_default()
        };
        let time = move || {
            item.get()
                .map(|event| result_time(When::of(&event)))
                .unwrap_or_default()
        };
        let detail = move || {
            item.get()
                .map(|event| {
                    let name = planner
                        .calendar(event.calendar)
                        .map(|c| c.name)
                        .unwrap_or_default();
                    event
                        .location
                        .as_ref()
                        .filter(|value| !value.is_empty())
                        .map_or_else(|| name.clone(), |location| format!("{name} · {location}"))
                })
                .unwrap_or_default()
        };
        let show = move |open| {
            if let Some(event) = item.get_untracked() {
                reveal(planner, event, open);
            }
        };
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .child(
                ui::organizer_row(title, time, detail, || false, || false)
                    .on_press(move || show(true)),
            )
            .child(
                ui::icon_button(Icon::Calendar, "calendar.find.go")
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "calendar.find.show",
                            title = title(),
                            time = format!("{} · {}", time(), detail())
                        )))
                    })
                    .on_press(move || show(false)),
            )
    })
    .keys(move || {
        results.with(|events| {
            events
                .iter()
                .map(|event| model::key(event))
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(76.0))
    .test_id("calendar-search-results")
    .flex_1()
    .min_h(px(0.0));
    let shift = move |steps| anchor.update(|date| *date = Period::Year.step(*date, steps));
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 620.0))),
        )
        .child(ui::dialog_header(tr("calendar.find"), close))
        .child(
            view()
                .px_4()
                .pt_3()
                .gap_2()
                .child(
                    ui::text_field("calendar.find.field", needle)
                        .placeholder("calendar.find.hint")
                        .auto_focus()
                        .on_submit(first),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            ui::icon_button(Icon::ChevronLeft, "calendar.find.previous")
                                .on_press(move || shift(-1)),
                        )
                        .child(ui::caption(move || Period::Year.title(anchor.get())))
                        .child(
                            ui::icon_button(Icon::ChevronRight, "calendar.find.next")
                                .on_press(move || shift(1)),
                        )
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                ui::caption(move || {
                                    if source.loading() {
                                        nsh_core::t!("mail.loading")
                                    } else if line_count() == 1 {
                                        nsh_core::t!("calendar.find.one")
                                    } else {
                                        nsh_core::t!("calendar.find.count", count = line_count())
                                    }
                                })
                                .truncate(),
                            ),
                        ),
                ),
        )
        .child(when(
            move || source.error().is_some(),
            move || ui::retry_state("calendar.load_failed", move || source.refetch()),
        ))
        .child(when(
            move || !source.loading() && source.error().is_none() && line_count() == 0,
            || {
                view()
                    .px_4()
                    .py_4()
                    .child(ui::note(tr("calendar.find.none")))
            },
        ))
        .child(list);
    ui::modal(
        tr("calendar.find"),
        px(570.0),
        ui::ModalPlacement::Adaptive,
        close,
        body,
    )
}
