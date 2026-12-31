//! Which days the calendar shows and which events fall on them. Days are
//! the system zone's; a whole-day event keeps its date in every zone.

use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{CalendarId, CalendarOccurrence};
use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

pub(super) use crate::store::CalendarPeriod as Period;
use crate::ui;

/// How many days the agenda reaches.
pub(super) const AGENDA_DAYS: i64 = 30;

/// Days loaded past each edge of what shows at the least.
const BUFFER_DAYS: i64 = 7;

pub(super) const DAY_MINUTES: u16 = 24 * 60;

const DAY_SECONDS: i64 = 86_400;

/// The least a timed event takes in the hour grid, so a short one can
/// still be read and pressed.
const LEAST_MINUTES: u16 = 25;

/// The working day's first hour: where a new event goes on another day.
const MORNING: u16 = 9 * 60;

pub(super) type Occurrence = Rc<CalendarOccurrence>;

/// One occurrence of an event: the event and, where it repeats, the start of
/// the instance. One that does not repeat stays the same as it moves.
pub(super) type Key = (i64, Option<i64>);

pub(super) fn key(occurrence: &CalendarOccurrence) -> Key {
    let instance = occurrence.recurring.then_some(occurrence.instance);
    (occurrence.event.get(), instance)
}

/// The weekdays from Sunday, short enough for a column's heading.
const WEEKDAYS: [&str; 7] = [
    "calendar.weekday_short.0",
    "calendar.weekday_short.1",
    "calendar.weekday_short.2",
    "calendar.weekday_short.3",
    "calendar.weekday_short.4",
    "calendar.weekday_short.5",
    "calendar.weekday_short.6",
];

/// The weekdays from Sunday, as small as they come: the months of a year.
const WEEKDAY_LETTERS: [&str; 7] = [
    "calendar.weekday.0",
    "calendar.weekday.1",
    "calendar.weekday.2",
    "calendar.weekday.3",
    "calendar.weekday.4",
    "calendar.weekday.5",
    "calendar.weekday.6",
];

const WEEKDAY_NAMES: [&str; 7] = [
    "calendar.weekday_name.0",
    "calendar.weekday_name.1",
    "calendar.weekday_name.2",
    "calendar.weekday_name.3",
    "calendar.weekday_name.4",
    "calendar.weekday_name.5",
    "calendar.weekday_name.6",
];

impl Period {
    /// The first day shown around `anchor` and how many follow from it.
    pub(super) fn days(self, anchor: Date) -> (Date, i64) {
        match self {
            Self::Day => (anchor, 1),
            Self::Year => (anchor.first_of_year(), i64::from(anchor.days_in_year())),
            Self::Month => {
                let first = week_start(anchor.first_of_month());
                let last = week_start(anchor.last_of_month());
                (first, days_between(first, last) + 7)
            }
            Self::Week => (week_start(anchor), 7),
            Self::Agenda => (anchor, AGENDA_DAYS),
        }
    }

    /// `anchor` moved by `steps` periods; a month or a year away it keeps
    /// its day where that month has it.
    pub(super) fn step(self, anchor: Date, steps: i64) -> Date {
        match self {
            Self::Day => add_days(anchor, steps),
            Self::Week => add_days(anchor, steps * 7),
            Self::Month => add_months(anchor, steps),
            Self::Year => anchor.saturating_add(Span::new().years(steps)),
            Self::Agenda => add_days(anchor, steps * AGENDA_DAYS),
        }
    }

    /// Whether `date` is of the period shown around `anchor`. A month's own
    /// days, not those of its neighbours that fill its weeks.
    pub(super) fn holds(self, anchor: Date, date: Date) -> bool {
        if self == Self::Month {
            return date.first_of_month() == anchor.first_of_month();
        }
        let (first, days) = self.days(anchor);
        first <= date && date < add_days(first, days)
    }

    pub(super) fn title(self, anchor: Date) -> String {
        match self {
            Self::Day => return day_title(anchor),
            Self::Month => return month_title(anchor),
            Self::Year => return nsh_core::t!("calendar.year_title", year = anchor.year()),
            Self::Week | Self::Agenda => {}
        }
        let (first, days) = self.days(anchor);
        days_title(first, add_days(first, days - 1))
    }
}

/// `date` by the pattern the translation of `key` gives.
fn written(date: Date, key: &'static str) -> String {
    date.strftime(&nsh_core::t!(key)).to_string()
}

/// `first` to `last`, the month and the year said once where both share
/// them.
pub(super) fn days_title(first: Date, last: Date) -> String {
    if first == last {
        return written(first, "mail.date.full");
    }
    let (start, end) = if first.year() != last.year() {
        ("mail.date.full", "mail.date.full")
    } else if first.month() != last.month() {
        ("calendar.format.first", "calendar.format.last_other_month")
    } else {
        ("calendar.format.first", "calendar.format.last_same_month")
    };
    nsh_core::t!(
        "calendar.range",
        start = written(first, start),
        end = written(last, end)
    )
}

/// The month and its year.
pub(super) fn month_title(date: Date) -> String {
    written(date, "calendar.format.month_year")
}

pub(super) fn month_name(date: Date) -> String {
    written(date, "calendar.format.month")
}

pub(super) fn short_month(date: Date) -> String {
    written(date, "calendar.format.month_short")
}

/// The number of a day in the month's grid, its month said on the first.
pub(super) fn day_label(date: Date) -> String {
    if date.day() == 1 {
        written(date, "mail.date.day")
    } else {
        date.day().to_string()
    }
}

fn weekday_of(date: Date, names: [&'static str; 7]) -> String {
    usize::try_from(date.weekday().to_sunday_zero_offset())
        .ok()
        .and_then(|index| names.get(index).copied())
        .map(|key| nsh_core::t!(key))
        .unwrap_or_default()
}

pub(super) fn short_weekday(date: Date) -> String {
    weekday_of(date, WEEKDAYS)
}

pub(super) fn weekday_letter(date: Date) -> String {
    weekday_of(date, WEEKDAY_LETTERS)
}

pub(super) fn weekday_name(date: Date) -> String {
    weekday_of(date, WEEKDAY_NAMES)
}

/// The weekday and the full date.
pub(super) fn day_title(date: Date) -> String {
    nsh_core::t!(
        "calendar.day_title",
        weekday = weekday_name(date),
        date = written(date, "mail.date.full")
    )
}

/// What the days beside today are called; `None` for the others.
pub(super) fn near_day(date: Date, today: Date) -> Option<&'static str> {
    match days_between(today, date) {
        -1 => Some("mail.date.yesterday"),
        0 => Some("calendar.today"),
        1 => Some("calendar.tomorrow"),
        _ => None,
    }
}

pub(super) fn add_days(date: Date, days: i64) -> Date {
    date.saturating_add(Span::new().days(days))
}

pub(super) fn add_months(date: Date, months: i64) -> Date {
    date.saturating_add(Span::new().months(months))
}

/// How many days `to` is after `from`.
pub(super) fn days_between(from: Date, to: Date) -> i64 {
    to.duration_since(from).as_hours() / 24
}

/// The first day of `date`'s week, as the system starts its weeks.
pub(super) fn week_start(date: Date) -> Date {
    let first = locale_settings().first_day_of_week.number() % 7;
    let past = (date.weekday().to_sunday_zero_offset() + 7 - i8::try_from(first).unwrap_or(0)) % 7;
    add_days(date, -i64::from(past))
}

pub(super) fn is_weekend(date: Date) -> bool {
    date.weekday().to_monday_zero_offset() >= 5
}

/// The days of the week starting at `first` that have a column.
pub(super) fn week_days(first: Date, weekends: bool) -> Vec<Date> {
    (0..7)
        .map(|day| add_days(first, day))
        .filter(|date| weekends || !is_weekend(*date))
        .collect()
}

/// The ISO number of the week starting at `first`: that of its Thursday,
/// whichever day the week starts on.
pub(super) fn week_number(first: Date) -> i8 {
    (0..7)
        .map(|day| add_days(first, day))
        .find(|date| date.weekday().to_monday_zero_offset() == 3)
        .unwrap_or(first)
        .iso_week_date()
        .week()
}

/// Today by the app's clock.
pub(super) fn today() -> Date {
    ui::now(ui::local_zone()).map_or(Date::constant(1970, 1, 1), |now| now.date())
}

/// `hour` o'clock on `date`, as an instant.
pub(super) fn at_hour(date: Date, hour: i8) -> Option<i64> {
    at_time(date, hour, 0)
}

/// `minute` of `date` (its first is 0, its last the next day's first), as
/// an instant.
pub(super) fn at_minute(date: Date, minute: u16) -> Option<i64> {
    if minute >= DAY_MINUTES {
        return at_time(add_days(date, 1), 0, 0);
    }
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

/// Android can provide only a fixed offset (for example GMT+05:30).
/// This label is for display, never a replacement IANA identifier.
pub(super) fn zone_label(zone: &TimeZone, at: i64) -> String {
    if let Some(name) = zone.iana_name() {
        return name.to_owned();
    }
    let local = Timestamp::from_second(at)
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(zone.clone());
    nsh_core::t!(
        "calendar.zone.fixed",
        offset = local.strftime("%:z").to_string()
    )
}

/// The day of an instant in `zone`.
pub(super) fn date_in(seconds: i64, zone: TimeZone) -> Option<Date> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|at| at.to_zoned_datetime(zone).date())
}

/// The instant `days` after `seconds`, at the same time of day in `zone`.
pub(super) fn days_later(seconds: i64, days: i64, zone: TimeZone) -> Option<i64> {
    let at = Timestamp::from_second(seconds)
        .ok()?
        .to_zoned_datetime(zone.clone())
        .datetime();
    add_days(at.date(), days)
        .to_datetime(at.time())
        .to_zoned_datetime(zone)
        .ok()
        .map(|at| at.timestamp().as_second())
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

/// When an event takes place, as an occurrence writes it: instants, or for
/// whole days midnight UTC of the first and of the day after the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct When {
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) all_day: bool,
}

impl When {
    pub(super) fn of(occurrence: &CalendarOccurrence) -> Self {
        Self {
            start: occurrence.start,
            end: occurrence.end,
            all_day: occurrence.all_day,
        }
    }

    /// `from` to `to`, minutes of `date`.
    pub(super) fn hours(date: Date, from: u16, to: u16) -> Option<Self> {
        Self::timed(
            at_minute(date, from)?,
            at_minute(date, to)?,
            to.checked_sub(from)?,
        )
    }

    /// `start` to `end`; `length` minutes where a change of the clocks took
    /// the time between them away.
    fn timed(start: i64, end: i64, length: u16) -> Option<Self> {
        let end = if end > start {
            end
        } else {
            start.checked_add(i64::from(length) * 60)?
        };
        Some(Self {
            start,
            end,
            all_day: false,
        })
    }

    /// `length` minutes from `minute` of `date`, over its midnight too.
    pub(super) fn lasting(date: Date, minute: u16, length: u16) -> Option<Self> {
        let end = minute.saturating_add(length);
        Self::timed(
            at_minute(date, minute)?,
            at_minute(
                add_days(date, i64::from(end / DAY_MINUTES)),
                end % DAY_MINUTES,
            )?,
            length,
        )
    }

    /// The whole days `first` to `last`.
    pub(super) fn whole_days(first: Date, last: Date) -> Option<Self> {
        Some(Self {
            start: utc_midnight(first)?,
            end: utc_midnight(add_days(last, 1))?,
            all_day: true,
        })
    }

    /// The first and last day it touches here.
    pub(super) fn days(self) -> Option<(Date, Date)> {
        span_days(self.start, self.end, self.all_day)
    }

    /// The instants it takes here: a whole day is this zone's.
    pub(super) fn instants(self) -> Option<(i64, i64)> {
        if !self.all_day {
            return Some((self.start, self.end));
        }
        let (first, last) = self.days()?;
        Some((at_hour(first, 0)?, at_hour(add_days(last, 1), 0)?))
    }

    /// Drawn over the hours rather than in them: whole days, and hours that
    /// would fill a day's column.
    pub(super) fn banner(self) -> bool {
        self.all_day || self.end.saturating_sub(self.start) >= DAY_SECONDS
    }

    /// As long as it is, `days` later at the same time of day.
    pub(super) fn moved_days(self, days: i64) -> Option<Self> {
        if self.all_day {
            let by = days.checked_mul(DAY_SECONDS)?;
            return Some(Self {
                start: self.start.checked_add(by)?,
                end: self.end.checked_add(by)?,
                ..self
            });
        }
        self.moved_to(days_later(self.start, days, ui::local_zone())?)
    }

    /// As long as it is, from the instant `start`.
    fn moved_to(self, start: i64) -> Option<Self> {
        Some(Self {
            start,
            end: start.checked_add(self.end.checked_sub(self.start)?)?,
            ..self
        })
    }

    /// From `minute` of `date`: as long as it is, an hour where it took
    /// whole days.
    pub(super) fn moved_into_hours(self, date: Date, minute: u16) -> Option<Self> {
        if self.all_day {
            return Self::hours(date, minute, (minute + 60).min(DAY_MINUTES));
        }
        self.moved_to(at_minute(date, minute)?)
    }

    /// The whole days from `date` it has, one where it took hours.
    pub(super) fn moved_into_days(self, date: Date) -> Option<Self> {
        let (first, last) = self.days()?;
        let days = if self.banner() {
            days_between(first, last)
        } else {
            0
        };
        Self::whole_days(date, add_days(date, days))
    }

    /// The minutes of `date` it takes by the wall clock; `None` on a day it
    /// does not touch.
    pub(super) fn minutes(self, date: Date) -> Option<(u16, u16)> {
        let (first, last) = self.days()?;
        if self.all_day || date < first || last < date {
            return None;
        }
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
        Some((at(self.start)?, at(self.end)?))
    }

    /// Its hours, or that it takes whole days.
    pub(super) fn text(self) -> String {
        if self.all_day {
            return nsh_core::t!("calendar.all_day");
        }
        nsh_core::t!(
            "calendar.range",
            start = ui::day_time(self.start),
            end = ui::day_time(self.end)
        )
    }

    /// The day or days it is on, with its hours when they are on several.
    pub(super) fn date_text(self) -> String {
        match self.days() {
            Some((first, last)) if first == last => day_title(first),
            Some((first, last)) if self.all_day => days_title(first, last),
            Some(_) => nsh_core::t!(
                "calendar.range",
                start = ui::message_date(self.start).unwrap_or_default(),
                end = ui::message_date(self.end).unwrap_or_default()
            ),
            None => String::new(),
        }
    }

    /// The hours it takes under [`Self::date_text`]: empty where that says
    /// them already.
    pub(super) fn hours_text(self) -> String {
        match self.days() {
            Some((first, last)) if self.all_day || first == last => self.text(),
            _ => String::new(),
        }
    }
}

/// The time of a new event as its small form edits it: the days it takes
/// while they are whole, else its hours, which outlast a turn to whole days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Draft {
    pub(super) first: Date,
    pub(super) last: Date,
    /// Its first minute on `first`, and how many minutes it lasts.
    pub(super) start: u16,
    pub(super) length: u16,
    pub(super) all_day: bool,
}

/// The shortest an event is drawn or dragged to; a typed end may be sooner.
pub(super) const LEAST_LENGTH: u16 = 15;

impl Draft {
    /// `when`; where it takes whole days, the hours it would take else are
    /// `usual`'s.
    pub(super) fn of(when: When, usual: When) -> Option<Self> {
        let (first, last) = when.days()?;
        let hours = if when.all_day { usual } else { when };
        let (day, until) = hours.days()?;
        let (start, _) = hours.minutes(day)?;
        let (_, end) = hours.minutes(until)?;
        // By the clock on the wall, as the form shows it: a day may have an
        // hour more or less.
        let length =
            days_between(day, until) * i64::from(DAY_MINUTES) + i64::from(end) - i64::from(start);
        let length = u16::try_from(length)
            .unwrap_or_default()
            .clamp(LEAST_LENGTH, DAY_MINUTES);
        Some(Self {
            first,
            // Hours past midnight are no second day once it takes whole ones.
            last: if when.all_day { last } else { first },
            start,
            length,
            all_day: when.all_day,
        })
    }

    pub(super) fn when(self) -> Option<When> {
        if self.all_day {
            return When::whole_days(self.first, self.last);
        }
        When::lasting(self.first, self.start, self.length)
    }

    /// From `start`, as long as it is.
    pub(super) fn starting(self, start: u16) -> Self {
        Self { start, ..self }
    }

    /// Until `end`, which is the next day's where it is not after the start.
    pub(super) fn ending(self, end: u16) -> Self {
        let length = if end > self.start {
            end - self.start
        } else {
            end + DAY_MINUTES - self.start
        };
        Self { length, ..self }
    }

    pub(super) fn end(self) -> u16 {
        self.start.saturating_add(self.length) % DAY_MINUTES
    }
}

/// The hour a new event takes by itself on `date`: the next full one
/// today, once the morning has begun, else the morning's first.
pub(super) fn usual_hour(date: Date, today: Date, minute: u16) -> Option<When> {
    let start = if date == today {
        (minute.div_ceil(60) * 60).clamp(MORNING, DAY_MINUTES - 60)
    } else {
        MORNING
    };
    When::hours(date, start, start + 60)
}

/// An occurrence and the days it touches here.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Entry {
    pub(super) event: Occurrence,
    pub(super) first: Date,
    pub(super) last: Date,
}

impl Entry {
    pub(super) fn new(event: CalendarOccurrence) -> Option<Self> {
        let (first, last) = When::of(&event).days()?;
        Some(Self {
            event: Rc::new(event),
            first,
            last,
        })
    }

    pub(super) fn key(&self) -> Key {
        key(&self.event)
    }

    pub(super) fn when(&self) -> When {
        When::of(&self.event)
    }

    pub(super) fn banner(&self) -> bool {
        self.when().banner()
    }

    /// The last day it has a line on: one that only runs past midnight
    /// stays on the day it starts.
    pub(super) fn last_line(&self) -> Date {
        if self.banner() { self.last } else { self.first }
    }

    /// How far an event of several days is on `date`: its day and how many
    /// it has.
    pub(super) fn progress(&self, date: Date) -> Option<(i64, i64)> {
        let days = days_between(self.first, self.last_line()) + 1;
        (days > 1).then(|| (days_between(self.first, date) + 1, days))
    }
}

/// The minutes the hour grid draws of an event that takes `minutes` of a
/// day: at least [`LEAST_MINUTES`], never past midnight.
pub(super) fn drawn((start, end): (u16, u16)) -> (u16, u16) {
    let start = start.min(DAY_MINUTES - LEAST_MINUTES);
    (start, end.max(start + LEAST_MINUTES))
}

/// The days to load for a period, first to last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Range {
    first: Date,
    last: Date,
}

impl Range {
    /// The period around `anchor` with the ones before and after it, so a
    /// step shows its events at once. A year loads alone: three of them
    /// are too many events for one look.
    pub(super) fn around(period: Period, anchor: Date) -> Self {
        let shown = Self::shown(period, anchor);
        let (before, after) = if period == Period::Year {
            (shown, shown)
        } else {
            (
                Self::shown(period, period.step(anchor, -1)),
                Self::shown(period, period.step(anchor, 1)),
            )
        };
        Self {
            first: before.first.min(add_days(shown.first, -BUFFER_DAYS)),
            last: after.last.max(add_days(shown.last, BUFFER_DAYS)),
        }
    }

    /// `days` days from `first`.
    pub(super) fn from(first: Date, days: i64) -> Self {
        Self {
            first,
            last: add_days(first, days - 1),
        }
    }

    /// The days that show and no more.
    pub(super) fn shown(period: Period, anchor: Date) -> Self {
        let (first, days) = period.days(anchor);
        Self::from(first, days)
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
    days: BTreeMap<Date, Vec<Rc<Entry>>>,
}

impl Schedule {
    pub(super) fn new(range: Range, occurrences: Vec<CalendarOccurrence>) -> Self {
        let mut days: BTreeMap<Date, Vec<Rc<Entry>>> = BTreeMap::new();
        for entry in occurrences.into_iter().filter_map(Entry::new) {
            let entry = Rc::new(entry);
            let last = entry.last.min(range.last);
            let mut day = entry.first.max(range.first);
            while day <= last {
                days.entry(day).or_default().push(Rc::clone(&entry));
                let Ok(next) = day.tomorrow() else { break };
                day = next;
            }
        }
        for held in days.values_mut() {
            held.sort_by_key(|entry| (!entry.banner(), entry.event.start, entry.event.event.get()));
        }
        Self { range, days }
    }

    pub(super) fn day(&self, date: Date) -> &[Rc<Entry>] {
        self.days.get(&date).map_or(&[], Vec::as_slice)
    }

    /// Remove retired invitations immediately while a new range is loading.
    /// Keep the same entries and row order for every unaffected calendar.
    pub(super) fn visible(self: &Rc<Self>, ids: &HashSet<CalendarId>) -> Rc<Self> {
        let keep = |entry: &Rc<Entry>| ids.contains(&entry.event.calendar);
        if self.days.values().flatten().all(keep) {
            return Rc::clone(self);
        }
        let mut days = self.days.clone();
        for rows in days.values_mut() {
            rows.retain(keep);
        }
        Rc::new(Self {
            range: self.range,
            days,
        })
    }

    /// The event `key` as this schedule has it.
    pub(super) fn find(&self, key: Key) -> Option<&Rc<Entry>> {
        self.days
            .values()
            .flatten()
            .find(|entry| entry.key() == key)
    }

    /// The events with a line on `date`, in reading order.
    pub(super) fn lines(&self, date: Date) -> impl Iterator<Item = &Rc<Entry>> {
        self.day(date)
            .iter()
            .filter(move |entry| date <= entry.last_line())
    }
}
