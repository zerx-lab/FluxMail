//! Finder for a timed event or calendar openings to suggest by mail.

mod zones;

use super::{
    Availability, Editing, Planner, When, Window, blocks, choice_field, local_date, model,
};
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
const GAPS: [i64; 5] = [0, 5 * 60, 10 * 60, 15 * 60, 30 * 60];

#[derive(Clone, Copy)]
enum Search {
    Edit(Option<Editing>),
    Suggest(When),
    Options {
        picked: Memo<Vec<Slot>>,
        review: Signal<bool>,
    },
}

impl Search {
    fn busy(self, planner: Planner, availability: &Availability) -> Option<Vec<(i64, i64)>> {
        let (own, keep) = match self {
            Self::Edit(own) => (own, None),
            // The original meeting still stands. An alias that declined
            // it must not turn its own time into an alternative.
            Self::Suggest(original) => (None, Some(original)),
            Self::Options { .. } => (None, None),
        };
        let mut busy = availability
            .events
            .iter()
            .filter(|event| blocks(planner, own, event))
            .map(When::of)
            .chain(keep)
            .map(When::instants)
            .collect::<Option<Vec<_>>>()?;
        busy.extend(availability.reserved(planner.now()));
        busy.sort_unstable();
        Some(busy)
    }
}

#[derive(Clone, PartialEq)]
pub(in super::super) struct Slot {
    other: Option<jiff::tz::TimeZone>,
    pub(in super::super) when: When,
    gaps: (i64, i64),
}

impl Slot {
    pub(in super::super) fn reservation(&self) -> Option<fluxmail_proto::CalendarSlot> {
        Some(fluxmail_proto::CalendarSlot {
            start: self.when.start,
            end: self.when.end,
            before: u16::try_from(self.gaps.0).ok()?,
            after: u16::try_from(self.gaps.1).ok()?,
        })
    }

    pub(in super::super) fn other_time(&self) -> Option<String> {
        zones::time(self.other.as_ref()?, self.when)
    }

    /// Mail can stay on the review step past the start of a slot, or
    /// while another event fills the meeting or either of its gaps.
    pub(in super::super) async fn available(
        &self,
        planner: Planner,
        original: When,
        owner: Owner,
    ) -> Result<bool, Message> {
        self.recheck(planner, Search::Suggest(original), owner)
            .await
    }

    pub(in super::super) async fn available_to_offer(
        &self,
        planner: Planner,
        owner: Owner,
    ) -> Result<bool, Message> {
        self.recheck(planner, Search::Edit(None), owner).await
    }

    pub(in super::super) fn upcoming(&self, now: i64) -> bool {
        self.fits(now, &[])
    }

    async fn recheck(
        &self,
        planner: Planner,
        search: Search,
        owner: Owner,
    ) -> Result<bool, Message> {
        let store = planner.store;
        let span = (
            self.when.start.saturating_sub(self.gaps.0),
            self.when.end.saturating_add(self.gaps.1),
        );
        let window = Window::new(store, span);
        let events = window.events(store).await?;
        if !owner.is_live() || window != Window::new(store, span) {
            return Ok(false);
        }
        let Some(busy) = search.busy(planner, &events) else {
            return Ok(false);
        };
        let Some(now) = ui::now_seconds() else {
            return Ok(false);
        };
        Ok(self.fits(now, &busy))
    }

    fn fits(&self, now: i64, busy: &[(i64, i64)]) -> bool {
        first_free(
            (self.when.start, self.when.end),
            self.when.end.saturating_sub(self.when.start),
            now,
            busy,
            self.gaps,
        ) == Some(self.when)
    }
}

/// Options are mutually exclusive. Their meeting times must be distinct
/// but, unlike booked events, they can share preparation and travel time.
fn first_other(
    mut span: (i64, i64),
    duration: i64,
    now: i64,
    busy: &[(i64, i64)],
    gaps: (i64, i64),
    picked: &[Slot],
) -> Option<When> {
    loop {
        let next = first_free(span, duration, now, busy, gaps)?;
        let overlap = picked
            .iter()
            .map(|slot| slot.when)
            .filter(|when| when.start < next.end && next.start < when.end)
            .map(|when| when.end)
            .max();
        match overlap {
            Some(end) => span.0 = end,
            None => return Some(next),
        }
    }
}

#[test]
fn time_options_can_share_gaps_but_never_overlap_even_after_changing_duration() {
    let choice = |start, end| Slot {
        other: None,
        when: When {
            start,
            end,
            all_day: false,
        },
        gaps: (300, 300),
    };
    let picked = [choice(900, 1800), choice(2400, 3600)];
    let find = |duration| first_other((0, 5400), duration, 0, &[(0, 300)], (300, 300), &picked);
    assert_eq!(find(300).unwrap().start, 600);
    assert_eq!(find(600).unwrap().start, 1800);
    assert_eq!(find(900).unwrap().start, 3600);
    assert!(find(2100).is_none());
    let start = first_other(
        (0, 5400),
        600,
        0,
        &[(0, 300), (2550, 2700)],
        (300, 300),
        &picked,
    );
    assert_eq!(start.unwrap().start, 3600);
}

/// Busy intervals are sorted by local start instant, including all-day
/// entries. The selected hours and duration describe the meeting itself.
/// Its gaps may extend beyond those hours but must be free and not past.
fn first_free(
    (from, until): (i64, i64),
    duration: i64,
    now: i64,
    busy: &[(i64, i64)],
    (before, after): (i64, i64),
) -> Option<When> {
    if duration <= 0 || before < 0 || after < 0 {
        return None;
    }
    let minute = |time: i64| time.checked_add((60 - time.rem_euclid(60)) % 60);
    let mut start = minute(from.max(now.checked_add(before)?))?;
    for &(begin, end) in busy {
        if end <= start.saturating_sub(before) || begin >= end {
            continue;
        }
        if start.checked_add(duration)?.checked_add(after)? <= begin {
            break;
        }
        start = minute(end.checked_add(before)?)?;
    }
    let end = start.checked_add(duration)?;
    (end <= until).then_some(When {
        start,
        end,
        all_day: false,
    })
}

#[test]
fn proposed_times_are_rechecked_with_both_gaps_and_the_current_clock() {
    let slot = Slot {
        other: None,
        when: When {
            start: 900,
            end: 1800,
            all_day: false,
        },
        gaps: (300, 600),
    };
    assert!(slot.fits(600, &[(0, 600), (2400, 3000)]));
    assert!(!slot.fits(601, &[]));
    assert!(!slot.fits(300, &[(600, 601)]));
    assert!(!slot.fits(300, &[(1500, 1501)]));
    assert!(!slot.fits(300, &[(2399, 2400)]));
}

#[test]
fn find_a_time_never_offers_a_past_minute_or_overlaps_a_partial_minute() {
    let busy = [(0, 100), (50, 161), (120, 130), (300, 400)];
    let fits = first_free((0, 600), 120, 30, &busy, (0, 0)).unwrap();
    assert_eq!((fits.start, fits.end), (180, 300));
    let later = first_free((0, 600), 120, 181, &busy, (0, 0)).unwrap();
    assert_eq!((later.start, later.end), (420, 540));
    assert!(first_free((0, 600), 120, 481, &busy, (0, 0)).is_none());
    assert!(first_free((0, 600), 120, 0, &[(0, 600)], (0, 0)).is_none());
}

#[test]
fn gaps_consider_neighboring_days_without_extending_the_meeting() {
    let gaps = (15 * 60, 5 * 60);
    let span = (0, 3600);
    // The prior day ended with a meeting and the next starts two minutes
    // after this window. A 45-minute call would miss its follow-up gap.
    let busy = [(-3600, 0), (3720, 7200)];
    assert!(first_free(span, 2700, -7200, &busy, gaps).is_none());
    let exact = first_free(span, 2520, -7200, &busy, gaps).unwrap();
    assert_eq!((exact.start, exact.end), (900, 3420));
    let now = first_free(span, 1800, 1, &[], gaps).unwrap();
    assert_eq!((now.start, now.end), (960, 2760));
    let edge = first_free(span, 3600, -900, &[(-1800, -900), (3900, 4500)], gaps).unwrap();
    assert_eq!((edge.start, edge.end), span);
}

#[test]
fn gaps_skip_overlapping_meetings_and_reject_overflow() {
    let busy = [(0, 300), (100, 541), (900, 1200), (2400, 2700)];
    let slot = first_free((0, 3000), 600, 0, &busy, (300, 300)).unwrap();
    assert_eq!((slot.start, slot.end), (1500, 2100));
    assert!(first_free((0, 3000), 600, i64::MAX, &[], (300, 300)).is_none());
    assert!(first_free((0, 3000), 600, 0, &[(0, i64::MAX)], (300, 300)).is_none());
}

fn gap_text(seconds: i64) -> String {
    if seconds == 0 {
        nsh_core::t!("calendar.team.gap.none")
    } else {
        duration_text(seconds)
    }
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

fn clock_change(when: When) -> Option<String> {
    let (start, end) = ui::clock_change_times(when.start, when.end)?;
    Some(nsh_core::t!("calendar.range", start = start, end = end))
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
    choice_field(
        element_ref(),
        label,
        move || text(selected.get()),
        locked,
        items,
    )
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
                panel(
                    planner,
                    Search::Edit(own),
                    first,
                    length,
                    locked,
                    move |slot| {
                        batch(|| {
                            open.set(false);
                            choose(slot.when);
                        });
                    },
                )
            }))
        }))
}

pub(in super::super) fn alternatives(
    planner: Planner,
    original: When,
    locked: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn(Slot) + Copy + 'static,
) -> impl IntoElement {
    panel(
        planner,
        Search::Suggest(original),
        local_date(original.start).unwrap_or_else(model::today),
        original.end.saturating_sub(original.start),
        locked,
        choose,
    )
}

pub(in super::super) fn options(
    planner: Planner,
    picked: Memo<Vec<Slot>>,
    review: Signal<bool>,
    locked: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn(Slot) + Copy + 'static,
) -> impl IntoElement {
    panel(
        planner,
        Search::Options { picked, review },
        planner.anchor.get_untracked(),
        1800,
        locked,
        choose,
    )
}

#[derive(Clone, PartialEq)]
enum Answer {
    Invalid(&'static str),
    Loading,
    Failed,
    Hidden,
    Times(Vec<When>),
}

fn panel(
    planner: Planner,
    search: Search,
    first: Date,
    length: i64,
    locked: impl Fn() -> bool + Copy + 'static,
    choose: impl Fn(Slot) + Copy + 'static,
) -> impl IntoElement {
    let store = planner.store;
    let anchor = signal(first.max(model::today()));
    let day = move || anchor.get().max(planner.today.get());
    let weekends = signal(model::is_weekend(anchor.get_untracked()));
    let hours = signal(WORKDAY);
    let offices = zones::Controls::new();
    let duration = signal(length);
    let expanded = signal(false);
    let before = signal(0_i64);
    let after = signal(0_i64);
    let mut durations = vec![900, 1800, 2700, 3600, 5400, 7200, length];
    durations.sort_unstable();
    durations.dedup();
    let query = computed(move || {
        // A slot starting on the last day may run into the following
        // workday. Window::events still pads both edges for all-day rows.
        model::Range::from(day(), WEEK + i64::from(offices.enabled.get()))
            .instants()
            .map(|span| Window::new(store, span))
    });
    let source = resource(
        // Reopen a fresh week after checking the selected intervals,
        // while retaining the user's hours, week, duration and gaps.
        move || match search {
            Search::Options { review, .. } if review.get() => None,
            _ => query.get(),
        },
        move |window, _| async move {
            let events = if store.calendars().await?.iter().any(|c| c.enabled) {
                Some(window.events(store).await?)
            } else {
                None
            };
            Ok::<_, Message>((window, events))
        },
    );
    // Window::events fetches the adjacent days as well. An event just
    // outside the displayed week can still overlap a required gap.
    // Refilter the same local snapshot on a duration, gap or RSVP change.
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
        let Some(busy) = search.busy(planner, &events) else {
            return Answer::Failed;
        };
        let now = ui::now_seconds()
            .unwrap_or_default()
            .max(planner.now())
            .max(refreshed.get());
        let (from, to) = hours.get();
        let length = duration.get();
        let gaps = (before.get(), after.get());
        let picked = match search {
            Search::Options { picked, .. } => picked.get(),
            _ => Vec::new(),
        };
        let pair = match offices.read() {
            Ok(value) => value,
            Err(key) => return Answer::Invalid(key),
        };
        let times = (0..WEEK)
            .map(|offset| model::add_days(day(), offset))
            .filter(|date| pair.is_some() || weekends.get() || !model::is_weekend(*date))
            .filter_map(|date| {
                if let Some(pair) = &pair {
                    return pair.first_on(date, |span| {
                        first_other(span, length, now, &busy, gaps, &picked)
                    });
                }
                // Resolve each boundary on its own date. A day can have 23
                // or 25 hours, and a multi-day block may span either change.
                let span = (model::at_minute(date, from)?, model::at_minute(date, to)?);
                first_other(span, length, now, &busy, gaps, &picked)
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
        let prepare = when.start.saturating_sub(before.get_untracked());
        if let Some(now) = ui::now_seconds().filter(|now| *now > prepare) {
            refreshed.set(now);
            return;
        }
        choose(Slot {
            other: untracked(|| offices.read())
                .ok()
                .flatten()
                .map(|pair| pair.zone()),
            when,
            gaps: (before.get_untracked(), after.get_untracked()),
        });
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
        .child(offices.fields(locked))
        .child(when(
            move || !offices.enabled.get(),
            move || {
                view()
                    .gap_2()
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
            },
        ))
        .child(
            ui::compact_disclosure_button(
                tr("calendar.team.gap.title"),
                move || match (before.get(), after.get()) {
                    (0, 0) => nsh_core::t!("calendar.team.gap.none"),
                    (first, last) => nsh_core::t!(
                        "calendar.team.gap.summary",
                        before = first / 60,
                        after = last / 60,
                    ),
                },
                move || expanded.get(),
            )
            .disabled(locked)
            .on_press(move || expanded.update(|open| *open = !*open)),
        )
        .child(when(
            move || expanded.get(),
            move || {
                view()
                    .gap_2()
                    .child(choices(
                        "calendar.team.gap.before",
                        GAPS,
                        before,
                        gap_text,
                        locked,
                    ))
                    .child(choices(
                        "calendar.team.gap.after",
                        GAPS,
                        after,
                        gap_text,
                        locked,
                    ))
                    .child(ui::note(tr(if matches!(search, Search::Options { .. }) {
                        "calendar.team.options.gap"
                    } else {
                        "calendar.team.gap.hint"
                    })))
            },
        ))
        .child(dynamic(move || match answer.get() {
            Answer::Invalid(key) => ui::note(tr(key)).into_element(),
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
                        zone = model::zone_label(&ui::local_zone(), planner.now())
                    )
                }))
                // At most seven buttons, one for each day in this week.
                .children(times.into_iter().filter_map(move |when| {
                    let date = local_date(when.start)?;
                    let overnight = date != local_date(when.end)?;
                    let local = if overnight {
                        zones::time(&ui::local_zone(), when)
                    } else {
                        clock_change(when)
                    };
                    let other = offices
                        .read()
                        .ok()
                        .flatten()
                        .and_then(|pair| zones::time(&pair.zone(), when));
                    let extra = match (local.as_deref(), other.as_deref()) {
                        (Some(here), Some(there)) => Some(format!("{here}\n{there}")),
                        _ => other.clone().or_else(|| local.clone()),
                    };
                    let announced = local.unwrap_or_else(|| when.text());
                    let announced = other.map_or_else(
                        || announced.clone(),
                        |remote| format!("{announced}, {remote}"),
                    );
                    let button = ui::button(Variant::Outline, move || {
                        nsh_core::t!(
                            "calendar.free.option",
                            weekday = model::short_weekday(date),
                            date = date.strftime(&nsh_core::t!("mail.date.day")).to_string(),
                            hours = ui::brief_range(when.start, when.end)
                        )
                    })
                    .accessibility_label(move || {
                        Some(SharedString::from(if overnight {
                            nsh_core::t!("calendar.free.use_range", hours = announced.clone())
                        } else {
                            nsh_core::t!(
                                "calendar.free.use",
                                day = model::day_title(date),
                                hours = announced.clone()
                            )
                        }))
                    })
                    .disabled(locked)
                    .on_press(move || apply(when));
                    Some(match extra {
                        Some(label) => view()
                            .gap_1()
                            .child(button)
                            .child(ui::caption(label))
                            .into_element(),
                        None => button.into_element(),
                    })
                }))
                .into_element(),
        }))
}
