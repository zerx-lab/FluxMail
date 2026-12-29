//! Finder for a single timed event. A suggestion fills just the two date
//! fields, so the person can keep editing, including a draft made from mail.

use super::{Editing, Planner, When, Window, blocks, choice_field, local_date, model};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Icon, Variant},
};
use jiff::civil::Date;
use nsh_core::prelude::*;

const WEEK: i64 = 7;
const WORKDAY: (u16, u16) = (9 * 60, 18 * 60);
const ALL_HOURS: (u16, u16) = (0, model::DAY_MINUTES);

/// Busy intervals are sorted by local start instant, including all-day
/// entries. A meeting ending exactly at the next one's start is fine.
fn first_free(
    (from, until): (i64, i64),
    duration: i64,
    now: i64,
    busy: &[(i64, i64)],
) -> Option<When> {
    if duration <= 0 {
        return None;
    }
    let minute = |time: i64| time.checked_add((60 - time.rem_euclid(60)) % 60);
    let mut start = minute(from.max(now))?;
    for &(begin, end) in busy {
        if end <= start || begin >= end {
            continue;
        }
        if start.checked_add(duration)? <= begin {
            break;
        }
        start = minute(end)?;
    }
    let end = start.checked_add(duration)?;
    (end <= until).then_some(When {
        start,
        end,
        all_day: false,
    })
}

#[test]
fn find_a_time_never_offers_a_past_minute_or_overlaps_a_partial_minute() {
    let busy = [(0, 100), (50, 161), (120, 130), (300, 400)];
    let fits = first_free((0, 600), 120, 30, &busy).unwrap();
    assert_eq!((fits.start, fits.end), (180, 300));
    let later = first_free((0, 600), 120, 181, &busy).unwrap();
    assert_eq!((later.start, later.end), (420, 540));
    assert!(first_free((0, 600), 120, 481, &busy).is_none());
    assert!(first_free((0, 600), 120, 0, &[(0, 600)]).is_none());
}

fn duration_text(seconds: i64) -> String {
    if seconds % 60 != 0 {
        nsh_core::t!("calendar.free.current")
    } else {
        nsh_core::t!("calendar.free.minutes", count = seconds / 60)
    }
}

fn hours_text(hours: (u16, u16)) -> String {
    if hours == ALL_HOURS {
        nsh_core::t!("calendar.free.anytime")
    } else {
        nsh_core::t!(
            "calendar.range",
            start = ui::clock_time(hours.0),
            end = ui::clock_time(hours.1)
        )
    }
}

fn choices<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: impl IntoIterator<Item = T>,
    selected: Signal<T>,
    text: fn(T) -> String,
    locked: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let items = options
        .into_iter()
        .map(|option| {
            ui::check_menu_item(
                move || text(option),
                move || selected.get() == option,
                move || selected.set(option),
            )
        })
        .collect();
    choice_field(label, move || text(selected.get()), locked, items)
}

pub(super) fn finder(
    planner: Planner,
    own: Option<Editing>,
    start: Signal<Option<i64>>,
    interval: Memo<Option<(i64, i64)>>,
    locked: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn(When) + Copy + 'static,
) -> impl IntoElement {
    let open = signal(false);
    view()
        .gap_2()
        .child(
            ui::compact_disclosure_button(
                tr("calendar.free.open"),
                tr("calendar.free.hint"),
                move || open.get(),
            )
            .disabled(locked)
            .on_press(move || open.update(|open| *open = !*open)),
        )
        .child(dynamic(move || {
            if !open.get() {
                return None;
            }
            let first = start
                .get()
                .and_then(local_date)
                .unwrap_or_else(model::today);
            let length = interval.get().map_or(3600, |(a, b)| b.saturating_sub(a));
            Some(untracked(|| {
                panel(planner, own, first, length, locked, move |when| {
                    batch(|| {
                        open.set(false);
                        choose(when);
                    });
                })
            }))
        }))
}

#[derive(Clone, PartialEq)]
enum Answer {
    Loading,
    Failed,
    Hidden,
    Times(Vec<When>),
}

fn panel(
    planner: Planner,
    own: Option<Editing>,
    first: Date,
    length: i64,
    locked: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn(When) + Copy + 'static,
) -> impl IntoElement {
    let store = planner.store;
    let anchor = signal(first.max(model::today()));
    let day = move || anchor.get().max(planner.today.get());
    let weekends = signal(model::is_weekend(anchor.get_untracked()));
    let hours = signal(WORKDAY);
    let duration = signal(length);
    let mut durations = vec![900, 1800, 2700, 3600, 5400, 7200, length];
    durations.sort_unstable();
    durations.dedup();
    let query = computed(move || {
        model::Range::from(day(), WEEK)
            .instants()
            .map(|span| Window::new(store, span))
    });
    let source = resource(
        move || query.get(),
        move |window, _| async move {
            let events = if store.calendars().await?.iter().any(|c| c.enabled) {
                Some(window.events(store).await?)
            } else {
                None
            };
            Ok::<_, Message>((window, events))
        },
    );
    // Refilter the same local snapshot on a duration, hours or RSVP change.
    // Never label a different week's data as this week's availability.
    let refreshed = signal(0_i64);
    let answer = computed(move || {
        let Some(window) = query.get() else {
            return Answer::Failed;
        };
        if source.error().is_some() && !source.loading() {
            return Answer::Failed;
        }
        let Some((_, events)) = source
            .get()
            .filter(|(loaded, _)| !source.loading() && *loaded == window)
        else {
            return Answer::Loading;
        };
        let Some(events) = events else {
            return Answer::Hidden;
        };
        let Some(mut busy) = events
            .iter()
            .filter(|event| blocks(planner, own, event))
            .map(|event| When::of(event).instants())
            .collect::<Option<Vec<_>>>()
        else {
            return Answer::Failed;
        };
        busy.sort_unstable();
        let now = ui::now_seconds()
            .unwrap_or_default()
            .max(planner.now())
            .max(refreshed.get());
        let (from, to) = hours.get();
        let length = duration.get();
        let times = (0..WEEK)
            .map(|offset| model::add_days(day(), offset))
            .filter(|date| weekends.get() || !model::is_weekend(*date))
            .filter_map(|date| {
                // Resolve each boundary on its own date. A day can have 23
                // or 25 hours, and a multi-day block may span either change.
                let span = (model::at_minute(date, from)?, model::at_minute(date, to)?);
                first_free(span, length, now, &busy)
            })
            .collect();
        Answer::Times(times)
    });
    let apply = move |when: When| {
        if untracked(locked)
            || !matches!(answer.get_untracked(), Answer::Times(times) if times.contains(&when))
        {
            return;
        }
        if let Some(now) = ui::now_seconds().filter(|now| *now > when.start) {
            refreshed.set(now);
            return;
        }
        choose(when);
    };
    let shift = move |days| {
        let first = untracked(day);
        anchor.set(model::add_days(first, days).max(planner.today.get_untracked()));
    };
    view()
        .gap_2()
        .child(
            view()
                .flex_row()
                .gap_2()
                .items_center()
                .child(
                    ui::icon_button(Icon::ChevronLeft, "calendar.free.previous")
                        .disabled(move || locked() || day() <= planner.today.get())
                        .on_press(move || shift(-WEEK)),
                )
                .child(
                    ui::caption(move || model::days_title(day(), model::add_days(day(), WEEK - 1)))
                        .flex_1()
                        .min_w(px(0.0))
                        .text_center(),
                )
                .child(
                    ui::icon_button(Icon::ChevronRight, "calendar.free.next")
                        .disabled(locked)
                        .on_press(move || shift(WEEK)),
                ),
        )
        .child(choices(
            "calendar.free.duration",
            durations,
            duration,
            duration_text,
            locked,
        ))
        .child(choices(
            "calendar.free.hours",
            [
                WORKDAY,
                (9 * 60, 12 * 60),
                (13 * 60, 18 * 60),
                (18 * 60, 22 * 60),
                ALL_HOURS,
            ],
            hours,
            hours_text,
            locked,
        ))
        .child(
            ui::switch_row(
                "calendar.free.weekends",
                None,
                move || weekends.get(),
                move |next| weekends.set(next),
            )
            .disabled(locked),
        )
        .child(dynamic(move || match answer.get() {
            Answer::Loading => ui::loading_banner("calendar.free.loading").into_element(),
            Answer::Failed => {
                ui::retry_state("calendar.load_failed", move || source.refetch()).into_element()
            }
            Answer::Hidden => ui::note(tr("calendar.free.hidden")).into_element(),
            Answer::Times(times) if times.is_empty() => {
                ui::note(tr("calendar.free.none")).into_element()
            }
            Answer::Times(times) => view()
                .gap_2()
                .child(ui::note(move || {
                    nsh_core::t!(
                        "calendar.free.scope",
                        zone = ui::local_zone().iana_name().unwrap_or("UTC")
                    )
                }))
                // At most seven buttons, one for each day in this week.
                .children(times.into_iter().filter_map(move |when| {
                    let date = local_date(when.start)?;
                    Some(
                        ui::button(Variant::Outline, move || {
                            nsh_core::t!(
                                "calendar.free.option",
                                weekday = model::short_weekday(date),
                                date = date.strftime(&nsh_core::t!("mail.date.day")).to_string(),
                                hours = ui::brief_range(when.start, when.end)
                            )
                        })
                        .accessibility_label(move || {
                            Some(SharedString::from(nsh_core::t!(
                                "calendar.free.use",
                                day = model::day_title(date),
                                hours = when.text()
                            )))
                        })
                        .disabled(locked)
                        .on_press(move || apply(when)),
                    )
                }))
                .into_element(),
        }))
}
