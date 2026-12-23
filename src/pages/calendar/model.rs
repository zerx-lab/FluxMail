//! Which days the calendar shows and which events fall on them. Days are
//! the system zone's; a whole-day event keeps its date in every zone.

use std::{cmp::Reverse, collections::BTreeMap, rc::Rc};

use fluxmail_proto::CalendarOccurrence;
use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};

use crate::ui;

/// How many days the agenda reaches.
pub(super) const AGENDA_DAYS: i64 = 30;

/// Days loaded past each edge of what shows, so a step to the next period
/// starts with its nearest events.
const BUFFER_DAYS: i64 = 7;

const DAY_MINUTES: u16 = 24 * 60;

/// The least a timed event takes in the hour grid, so a short one can
/// still be read and pressed.
const LEAST_MINUTES: u16 = 30;

/// The weekdays from Monday; the keys count from Sunday.
pub(super) const WEEKDAYS: [&str; 7] = [
    "calendar.weekday.1",
    "calendar.weekday.2",
    "calendar.weekday.3",
    "calendar.weekday.4",
    "calendar.weekday.5",
    "calendar.weekday.6",
    "calendar.weekday.0",
];

const WEEKDAY_NAMES: [&str; 7] = [
    "calendar.weekday_name.1",
    "calendar.weekday_name.2",
    "calendar.weekday_name.3",
    "calendar.weekday_name.4",
    "calendar.weekday_name.5",
    "calendar.weekday_name.6",
    "calendar.weekday_name.0",
];

const MONTHS: [&str; 12] = [
    "calendar.month.1",
    "calendar.month.2",
    "calendar.month.3",
    "calendar.month.4",
    "calendar.month.5",
    "calendar.month.6",
    "calendar.month.7",
    "calendar.month.8",
    "calendar.month.9",
    "calendar.month.10",
    "calendar.month.11",
    "calendar.month.12",
];

/// How much of the calendar shows at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Period {
    Day,
    Week,
    Month,
    Year,
    Agenda,
}

impl Period {
    /// The first day shown around `anchor` and how many follow from it.
    pub(super) fn days(self, anchor: Date) -> (Date, i64) {
        match self {
            Self::Day => (anchor, 1),
            Self::Year => (anchor.first_of_year(), i64::from(anchor.days_in_year())),
            Self::Month => {
                let first = anchor.first_of_month();
                let lead = i64::from(first.weekday().to_monday_zero_offset());
                let weeks = (lead + i64::from(anchor.days_in_month()) + 6) / 7;
                (monday(first), weeks.max(5) * 7)
            }
            Self::Week => (monday(anchor), 7),
            Self::Agenda => (anchor, AGENDA_DAYS),
        }
    }

    /// `anchor` moved by `steps` periods.
    pub(super) fn step(self, anchor: Date, steps: i64) -> Date {
        match self {
            Self::Month => anchor
                .first_of_month()
                .saturating_add(Span::new().months(steps)),
            Self::Day => add_days(anchor, steps),
            Self::Year => anchor.saturating_add(Span::new().years(steps)),
            Self::Week => add_days(anchor, steps * 7),
            Self::Agenda => add_days(anchor, steps * AGENDA_DAYS),
        }
    }

    pub(super) fn title(self, anchor: Date) -> String {
        match self {
            Self::Day => return day_title(anchor),
            Self::Month => return month_title(anchor),
            Self::Year => return nsh_core::t!("calendar.year_title", year = anchor.year()),
            Self::Week | Self::Agenda => {}
        }
        let (first, days) = self.days(anchor);
        let last = add_days(first, days - 1);
        let (start, end) = if first.year() == last.year() {
            (short_date(first), short_date(last))
        } else {
            (full_date(first), full_date(last))
        };
        nsh_core::t!("calendar.range", start = start, end = end)
    }
}

/// The month and its year.
pub(super) fn month_title(date: Date) -> String {
    nsh_core::t!(
        "calendar.month_title",
        month = month_name(date),
        year = date.year()
    )
}

pub(super) fn month_name(date: Date) -> String {
    usize::try_from(date.month() - 1)
        .ok()
        .and_then(|index| MONTHS.get(index))
        .map(|key| nsh_core::t!(*key))
        .unwrap_or_default()
}

fn short_date(date: Date) -> String {
    date.strftime(&nsh_core::t!("mail.date.day")).to_string()
}

fn full_date(date: Date) -> String {
    date.strftime(&nsh_core::t!("mail.date.full")).to_string()
}

fn weekday_of(date: Date, names: [&'static str; 7]) -> String {
    usize::try_from(date.weekday().to_monday_zero_offset())
        .ok()
        .and_then(|index| names.get(index).copied())
        .map(|key| nsh_core::t!(key))
        .unwrap_or_default()
}

pub(super) fn short_weekday(date: Date) -> String {
    weekday_of(date, WEEKDAYS)
}

/// The weekday and the full date.
pub(super) fn day_title(date: Date) -> String {
    nsh_core::t!(
        "calendar.day_title",
        weekday = weekday_of(date, WEEKDAY_NAMES),
        date = full_date(date)
    )
}

pub(super) fn add_days(date: Date, days: i64) -> Date {
    date.saturating_add(Span::new().days(days))
}

fn monday(date: Date) -> Date {
    add_days(date, -i64::from(date.weekday().to_monday_zero_offset()))
}

/// Today by the app's clock.
pub(super) fn today() -> Date {
    ui::now(ui::local_zone()).map_or(Date::constant(1970, 1, 1), |now| now.date())
}

/// `hour` o'clock on `date`, as an instant.
pub(super) fn at_hour(date: Date, hour: i8) -> Option<i64> {
    at_time(date, hour, 0)
}

/// `minute` of `date` (its first is 0), as an instant.
pub(super) fn at_minute(date: Date, minute: u16) -> Option<i64> {
    at_time(
        date,
        i8::try_from(minute / 60).ok()?,
        i8::try_from(minute % 60).ok()?,
    )
}

fn at_time(date: Date, hour: i8, minute: i8) -> Option<i64> {
    date.at(hour, minute, 0, 0)
        .to_zoned_datetime(ui::local_zone())
        .ok()
        .map(|at| at.timestamp().as_second())
}

/// The day of an instant in `zone`.
pub(super) fn date_in(seconds: i64, zone: TimeZone) -> Option<Date> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|at| at.to_zoned_datetime(zone).date())
}

/// Midnight UTC of `date`: how a whole day is written.
pub(super) fn utc_midnight(date: Date) -> Option<i64> {
    date.at(0, 0, 0, 0)
        .to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|at| at.timestamp().as_second())
}

/// The first and last day `start..end` touches.
pub(super) fn span_days(start: i64, end: i64, all_day: bool) -> Option<(Date, Date)> {
    let zone = if all_day {
        TimeZone::UTC
    } else {
        ui::local_zone()
    };
    let last = end.saturating_sub(1).max(start);
    Some((date_in(start, zone.clone())?, date_in(last, zone)?))
}

/// The instants an occurrence takes here: a whole day is this zone's.
pub(super) fn instants(occurrence: &CalendarOccurrence) -> Option<(i64, i64)> {
    if !occurrence.all_day {
        return Some((occurrence.start, occurrence.end));
    }
    let (first, last) = span_days(occurrence.start, occurrence.end, true)?;
    Some((at_hour(first, 0)?, at_hour(add_days(last, 1), 0)?))
}

/// An occurrence's hours, or that it takes the whole day.
pub(super) fn hours(occurrence: &CalendarOccurrence) -> String {
    if occurrence.all_day {
        return nsh_core::t!("calendar.all_day");
    }
    nsh_core::t!(
        "calendar.range",
        start = ui::day_time(occurrence.start),
        end = ui::day_time(occurrence.end)
    )
}

/// A timed event where one day's hour grid shows it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Placed {
    pub(super) event: Rc<CalendarOccurrence>,
    pub(super) slot: ui::TimeSlot,
}

/// The timed events of `date`, cut at its midnights, those that overlap
/// side by side.
pub(super) fn place(date: Date, events: &[Rc<CalendarOccurrence>]) -> Vec<Placed> {
    let mut held: Vec<_> = events
        .iter()
        .filter(|event| !event.all_day)
        .filter_map(|event| Some((day_minutes(event, date)?, event)))
        .collect();
    held.sort_by_key(|((start, end), _)| (*start, Reverse(*end)));
    let spans: Vec<_> = held.iter().map(|(span, _)| *span).collect();
    held.into_iter()
        .zip(lanes(&spans))
        .map(|(((start, end), event), (lane, lanes))| Placed {
            event: Rc::clone(event),
            slot: ui::TimeSlot {
                start,
                end,
                lane,
                lanes,
            },
        })
        .collect()
}

/// The minutes of `date` an event takes by the wall clock, at least
/// [`LEAST_MINUTES`] and never past midnight.
fn day_minutes(event: &CalendarOccurrence, date: Date) -> Option<(u16, u16)> {
    let zone = ui::local_zone();
    let at = |seconds| {
        let at = Timestamp::from_second(seconds)
            .ok()?
            .to_zoned_datetime(zone.clone());
        if at.date() < date {
            return Some(0);
        }
        if at.date() > date {
            return Some(DAY_MINUTES);
        }
        u16::try_from(i32::from(at.hour()) * 60 + i32::from(at.minute())).ok()
    };
    let start = at(event.start)?.min(DAY_MINUTES - LEAST_MINUTES);
    Some((start, at(event.end)?.max(start + LEAST_MINUTES)))
}

/// The lane of each span and how many lanes its group has. `spans` go by
/// start; a group is the spans that overlap directly or through others.
fn lanes(spans: &[(u16, u16)]) -> Vec<(u16, u16)> {
    let mut placed: Vec<(u16, u16)> = Vec::with_capacity(spans.len());
    let mut ends: Vec<u16> = Vec::new();
    let mut group = 0;
    let mut group_end = 0;
    let close = |placed: &mut Vec<(u16, u16)>, group: usize, count: usize| {
        let count = u16::try_from(count).unwrap_or(u16::MAX);
        placed
            .iter_mut()
            .skip(group)
            .for_each(|(_, lanes)| *lanes = count);
    };
    for &(start, end) in spans {
        if start >= group_end {
            close(&mut placed, group, ends.len());
            group = placed.len();
            ends.clear();
        }
        let lane = ends
            .iter()
            .position(|taken| *taken <= start)
            .unwrap_or(ends.len());
        match ends.get_mut(lane) {
            Some(taken) => *taken = end,
            None => ends.push(end),
        }
        group_end = group_end.max(end);
        placed.push((u16::try_from(lane).unwrap_or(u16::MAX), 1));
    }
    close(&mut placed, group, ends.len());
    placed
}

/// The days to load for a period, first to last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    first: Date,
    last: Date,
}

impl Range {
    pub(super) fn around(period: Period, anchor: Date) -> Self {
        let (first, days) = period.days(anchor);
        Self {
            first: add_days(first, -BUFFER_DAYS),
            last: add_days(first, days - 1 + BUFFER_DAYS),
        }
    }

    pub(super) fn instants(self) -> Option<(i64, i64)> {
        Some((at_hour(self.first, 0)?, at_hour(add_days(self.last, 1), 0)?))
    }

    /// Every day of `other` is in this range too.
    pub(super) fn covers(self, other: Self) -> bool {
        self.first <= other.first && other.last <= self.last
    }
}

/// The occurrences of a range by the days they touch.
#[derive(Debug)]
pub(super) struct Schedule {
    pub(super) range: Range,
    days: BTreeMap<Date, Vec<Rc<CalendarOccurrence>>>,
}

impl Schedule {
    pub(super) fn new(range: Range, occurrences: Vec<CalendarOccurrence>) -> Self {
        let mut days: BTreeMap<Date, Vec<Rc<CalendarOccurrence>>> = BTreeMap::new();
        for occurrence in occurrences {
            let Some((first, last)) =
                span_days(occurrence.start, occurrence.end, occurrence.all_day)
            else {
                continue;
            };
            let occurrence = Rc::new(occurrence);
            let last = last.min(range.last);
            let mut day = first.max(range.first);
            while day <= last {
                days.entry(day).or_default().push(Rc::clone(&occurrence));
                let Ok(next) = day.tomorrow() else { break };
                day = next;
            }
        }
        for held in days.values_mut() {
            held.sort_by_key(|occurrence| (!occurrence.all_day, occurrence.start));
        }
        Self { range, days }
    }

    pub(super) fn day(&self, date: Date) -> &[Rc<CalendarOccurrence>] {
        self.days.get(&date).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_that_only_touch_keep_the_full_width() {
        assert_eq!(lanes(&[(540, 600), (600, 660)]), [(0, 1), (0, 1)]);
    }

    #[test]
    fn a_chain_of_overlaps_shares_its_lanes_and_reuses_a_free_one() {
        // The third overlaps only the second, so it takes the first's lane;
        // the last stands alone.
        assert_eq!(
            lanes(&[(540, 600), (570, 690), (600, 660), (700, 760)]),
            [(0, 2), (1, 2), (0, 2), (0, 1)]
        );
    }

    #[test]
    fn a_long_span_holds_its_lane_beside_later_ones() {
        assert_eq!(
            lanes(&[(0, 1440), (60, 120), (90, 150), (120, 180)]),
            [(0, 3), (1, 3), (2, 3), (1, 3)]
        );
    }

    #[test]
    fn no_spans_take_no_lanes() {
        assert!(lanes(&[]).is_empty());
    }
}
