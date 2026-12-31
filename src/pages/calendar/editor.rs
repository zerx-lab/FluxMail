//! The dialog with every field of an event, and the drafts that save, move
//! and bring back events.

pub(super) mod free;
mod participants;
mod pattern;
mod reminders;
pub(super) mod reuse;

use std::rc::Rc;

use fluxmail_proto::{
    CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId, CalendarKind,
    CalendarOccurrence, EventOverride, EventReminder, EventTime, EventZone, MessageId, Participant,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

use super::{Planner, model, model::When, moves};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

const EDITOR_WIDTH: Points = px(520.0);

/// Whether saving a repeating event changes one instance or the series.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Occurrence,
    Series,
}

const DAY: i64 = 86_400;

/// What the dialog opens on.
#[derive(Clone, PartialEq)]
pub(super) enum Edit {
    /// A new event, with what its small form knew already and why that
    /// could not save it.
    New {
        when: When,
        title: String,
        message: Option<MessageId>,
        calendar: Option<CalendarId>,
        failed: Option<Message>,
    },
    /// Only the visible details of one occurrence, on a new date.
    Reuse {
        when: When,
        calendar: Option<CalendarId>,
        title: String,
        location: String,
        description: String,
        transparent: bool,
        reminders: Vec<EventReminder>,
    },
    /// The whole event, and the occurrence of it that was pressed.
    Event {
        event: Box<CalendarEvent>,
        occurrence: Rc<CalendarOccurrence>,
    },
}

impl Edit {
    fn event(&self) -> Option<&CalendarEvent> {
        match self {
            Self::New { .. } | Self::Reuse { .. } => None,
            Self::Event { event, .. } => Some(event),
        }
    }
}

pub(super) fn overlay(planner: Planner) -> impl IntoElement {
    dynamic(move || {
        let edit = planner.editor.get()?;
        Some(untracked(|| form(planner, edit)))
    })
}

/// When a reminder comes, as the form's menu calls it where that has it.
pub(super) fn reminder_text(minutes: u32) -> String {
    const HOUR: u32 = 60;
    const DAY: u32 = 24 * HOUR;
    let offered = reminders::PRESETS
        .iter()
        .find(|(offered, _)| *offered == Some(minutes));
    match offered {
        Some((_, key)) => nsh_core::t!(*key),
        None if minutes == 1 => nsh_core::t!("calendar.team.reminders.minute"),
        None if minutes == DAY => nsh_core::t!("calendar.reminder.day"),
        None if minutes.is_multiple_of(DAY) => {
            nsh_core::t!("calendar.reminder.days", count = minutes / DAY)
        }
        None if minutes.is_multiple_of(HOUR) => {
            nsh_core::t!("calendar.reminder.hours", count = minutes / HOUR)
        }
        None => nsh_core::t!("calendar.reminder.minutes", count = minutes),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Never,
    Daily,
    Weekdays,
    Weekly,
    Biweekly,
    WeeklyOn(u8),
    MonthlyOn(i8, u8),
    Monthly,
    Yearly,
    /// A rule this menu does not offer: kept as it is.
    Kept,
}

const REPEATS: [(Repeat, &str); 9] = [
    (Repeat::Never, "calendar.repeat.none"),
    (Repeat::Daily, "calendar.repeat.daily"),
    (Repeat::Weekdays, "calendar.repeat.weekdays"),
    (Repeat::Weekly, "calendar.repeat.weekly"),
    (Repeat::Biweekly, "calendar.repeat.biweekly"),
    (Repeat::WeeklyOn(0), "calendar.pattern.weekly"),
    (Repeat::MonthlyOn(0, 0), "calendar.pattern.monthly"),
    (Repeat::Monthly, "calendar.repeat.monthly"),
    (Repeat::Yearly, "calendar.repeat.yearly"),
];

impl Repeat {
    /// The `RRULE` of an event that starts on `day`.
    fn rule(self, day: Date) -> Option<String> {
        const CODES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
        match self {
            Self::Never | Self::Kept => None,
            Self::Daily => Some("FREQ=DAILY".to_owned()),
            Self::Weekdays => Some("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".to_owned()),
            Self::Weekly | Self::Biweekly => {
                let code = usize::try_from(day.weekday().to_monday_zero_offset())
                    .ok()
                    .and_then(|index| CODES.get(index))?;
                let interval = if self == Self::Biweekly {
                    ";INTERVAL=2"
                } else {
                    ""
                };
                Some(format!("FREQ=WEEKLY{interval};BYDAY={code}"))
            }
            Self::WeeklyOn(_) | Self::MonthlyOn(..) => pattern::custom_rule(self),
            Self::Monthly => Some(format!("FREQ=MONTHLY;BYMONTHDAY={}", day.day())),
            Self::Yearly => Some(format!(
                "FREQ=YEARLY;BYMONTH={};BYMONTHDAY={}",
                day.month(),
                day.day()
            )),
        }
    }

    fn of(event: &CalendarEvent, day: Option<Date>) -> (Self, String, Option<i64>) {
        let Some(rule) = event.recurrence.as_deref() else {
            return (Self::Never, String::new(), None);
        };
        // Recognize only rules the form can reproduce. In particular, an
        // imported custom UNTIL or a different BYDAY must stay intact.
        let (rule, until) = match rule.rsplit_once(";UNTIL=") {
            Some((base, raw)) => {
                let Some(date) = pattern::parse_until(&event.start, raw) else {
                    return (Self::Kept, String::new(), None);
                };
                (base, Some(date))
            }
            None => (rule, None),
        };
        let (base, count) = rule
            .rsplit_once(";COUNT=")
            .filter(|(_, count)| {
                count
                    .parse::<u32>()
                    .is_ok_and(|n| n > 0 && n.to_string() == *count)
            })
            .unwrap_or((rule, ""));
        let repeat = REPEATS
            .iter()
            .map(|(repeat, _)| *repeat)
            .find(|repeat| {
                if *repeat == Self::Weekdays
                    && day.is_some_and(|date| date.weekday().to_monday_zero_offset() >= 5)
                {
                    return false;
                }
                day.and_then(|day| repeat.rule(day))
                    .is_some_and(|offered| offered == base)
            })
            .or_else(|| pattern::parse(base, day?))
            .unwrap_or(Self::Kept);
        if repeat == Self::Kept || (!count.is_empty() && until.is_some()) {
            (Self::Kept, String::new(), None)
        } else {
            (repeat, count.to_owned(), until)
        }
    }

    fn limited(self, day: Date, count: &str) -> Result<Option<String>, &'static str> {
        if self == Self::Weekdays && day.weekday().to_monday_zero_offset() >= 5 {
            return Err("calendar.repeat.weekday_start");
        }
        if !pattern::accepts(self, day) {
            return Err("calendar.pattern.first_error");
        }
        let Some(mut rule) = self.rule(day) else {
            return Ok(None);
        };
        let text = count.trim();
        if !text.is_empty() {
            let count = text
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0 && text.bytes().all(|c| c.is_ascii_digit()))
                .ok_or("calendar.repeat.invalid_count")?;
            rule.push_str(&format!(";COUNT={count}"));
        }
        Ok(Some(rule))
    }
}

/// The form's fields as they stand; an edit is lost when they differ from
/// the ones it opened with.
#[derive(Clone, PartialEq)]
struct Fields {
    title: String,
    location: String,
    description: String,
    attendees: Rc<Vec<Participant>>,
    /// Instants. Of a whole-day event only the days count, the end's being
    /// its last day.
    start: Option<i64>,
    end: Option<i64>,
    all_day: bool,
    calendar: Option<CalendarId>,
    transparent: bool,
    reminders: Rc<Vec<EventReminder>>,
    repeat: Repeat,
    count: String,
    until: Option<i64>,
}

/// The instant of an event's time here; a floating one is this zone's.
pub(super) fn instant(time: &EventTime) -> Option<i64> {
    match time.zone {
        EventZone::Floating => Timestamp::from_second(time.seconds)
            .ok()?
            .to_zoned_datetime(TimeZone::UTC)
            .datetime()
            .to_zoned_datetime(ui::local_zone())
            .ok()
            .map(|at| at.timestamp().as_second()),
        EventZone::Utc | EventZone::Named(_) => Some(time.seconds),
    }
}

fn local_date(seconds: i64) -> Option<Date> {
    model::date_in(seconds, ui::local_zone())
}

/// The zone whose clocks `time` goes by, as the engine reads it.
fn zone_of(time: &EventTime) -> TimeZone {
    match &time.zone {
        _ if time.all_day => ui::local_zone(),
        EventZone::Floating => ui::local_zone(),
        EventZone::Utc => TimeZone::UTC,
        EventZone::Named(name) => TimeZone::get(name).unwrap_or(TimeZone::UTC),
    }
}

/// How many seconds later in its day `to` is than `from` in its own, by the
/// clocks here.
fn later_in_day(from: i64, to: i64) -> Option<i64> {
    let time = |seconds| {
        let at = Timestamp::from_second(seconds).ok()?;
        Some(at.to_zoned_datetime(ui::local_zone()).time())
    };
    Some(time(to)?.duration_since(time(from)?).as_secs())
}

/// The day an event that starts at `start` starts on by its own clocks,
/// which its rule goes by: elsewhere it can be another than here.
fn own_day(start: &EventTime) -> Option<Date> {
    if start.all_day {
        return model::date_in(start.seconds, TimeZone::UTC);
    }
    model::date_in(instant(start)?, zone_of(start))
}

/// How often `event` repeats, as the form's menu calls it.
pub(super) fn repeat_text(event: &CalendarEvent) -> String {
    let fields = Fields::of(event);
    let repeat = fields.repeat;
    let name = REPEATS
        .iter()
        .find(|(offered, _)| *offered == pattern::family(repeat))
        .map_or_else(
            || nsh_core::t!("calendar.repeat.custom"),
            |(_, key)| nsh_core::t!(*key),
        );
    let name = pattern::summary(repeat).unwrap_or(name);
    if let Some(day) = fields.until.and_then(local_date) {
        return nsh_core::t!(
            "calendar.pattern.through",
            repeat = name,
            date = model::day_title(day)
        );
    }
    if fields.count.is_empty() {
        name
    } else if fields.count.trim() == "1" {
        nsh_core::t!("calendar.repeat.finite_one", repeat = name)
    } else {
        nsh_core::t!(
            "calendar.repeat.finite",
            repeat = name,
            count = fields.count
        )
    }
}

/// Whether `occurrence` of the series `event` can only go to `when` by
/// itself: moved with it, the series would not have an instance there.
pub(super) fn moves_alone(
    event: &CalendarEvent,
    occurrence: &CalendarOccurrence,
    when: When,
) -> bool {
    let instance = occurrence_instance(event, occurrence);
    // It has a time or a text of its own already.
    let changed = event
        .overrides
        .iter()
        .any(|change| !change.cancelled && change.recurrence_id.seconds == instance.seconds);
    if changed {
        return true;
    }
    let from = When::of(occurrence);
    let (Some((old, _)), Some((new, _))) = (from.days(), when.days()) else {
        return true;
    };
    // By another zone's clocks its instances have other hours here in summer
    // than in winter: this one's new hour says nothing of theirs.
    if !is_local(&event.start) {
        return true;
    }
    let series = Fields::of(event);
    match series.repeat {
        // The rule names its days itself: a move to another day leaves it
        // behind.
        Repeat::Kept | Repeat::Weekdays | Repeat::WeeklyOn(_) | Repeat::MonthlyOn(..) => old != new,
        // The rule takes the day of the month its series starts on, which
        // is not `new` where a month's end lies between them; between `old`
        // and `new`, the others would not all go as far.
        Repeat::Monthly | Repeat::Yearly => {
            let start = series_time(&series, from, when).and_then(When::days);
            old.first_of_month() != new.first_of_month()
                || start.is_none_or(|(start, _)| {
                    start.day() != new.day()
                        || series.repeat == Repeat::Yearly && start.month() != new.month()
                })
        }
        Repeat::Never | Repeat::Daily | Repeat::Weekly | Repeat::Biweekly => false,
    }
}

/// Whether `time` is by the clocks here.
fn is_local(time: &EventTime) -> bool {
    let here = ui::local_zone();
    match &time.zone {
        _ if time.all_day => true,
        EventZone::Floating => true,
        EventZone::Utc => here == TimeZone::UTC,
        EventZone::Named(name) => here.iana_name() == Some(name),
    }
}

/// What saves `title` in `calendar` as a new event at `when`.
pub(super) fn new_event(
    title: String,
    calendar: Option<CalendarId>,
    when: When,
) -> Result<CalendarEventDraft, &'static str> {
    let edit = Edit::New {
        when,
        title: title.clone(),
        message: None,
        calendar,
        failed: None,
    };
    let empty = Fields::new(&edit, calendar);
    let fields = Fields {
        title,
        ..empty.clone()
    };
    fields.draft(&edit, &empty, Scope::Series)
}

/// What moves `occurrence` of `event` to `when`, or with it the whole
/// series: each instance as far from its old time, and as long, as this one.
pub(super) fn moved(
    event: &CalendarEvent,
    occurrence: &Rc<CalendarOccurrence>,
    when: When,
    scope: Scope,
) -> Result<CalendarEventDraft, &'static str> {
    let edit = Edit::Event {
        event: Box::new(event.clone()),
        occurrence: Rc::clone(occurrence),
    };
    let initial = match scope {
        Scope::Occurrence => Fields::occurrence(&edit, None),
        Scope::Series => Fields::of(event),
    };
    let to = if event.recurrence.is_some() && scope == Scope::Series {
        series_time(&initial, When::of(occurrence), when).ok_or("calendar.end_after_start")?
    } else {
        when
    };
    let mut fields = initial.clone();
    fields.take(to);
    fields.draft(&edit, &initial, scope)
}

/// Where a series starts when its instance at `from` goes to `to`: as many
/// days before it as now, from the same time of day, as long.
fn series_time(series: &Fields, from: When, to: When) -> Option<When> {
    let (instance, _) = from.days()?;
    let start = series.start.and_then(local_date)?;
    to.moved_days(model::days_between(instance, start))
}

/// `start`, typed for `occurrence` or its series `event`, on the days of the
/// other one, `next`: at the same time of day by the clocks it goes by.
fn carried_start(
    event: &CalendarEvent,
    occurrence: &CalendarOccurrence,
    next: Scope,
    start: i64,
    all_day: bool,
) -> Option<i64> {
    let zone = zone_of(&event.start);
    let instance = if occurrence.all_day {
        model::date_in(occurrence.start, TimeZone::UTC)
    } else {
        model::date_in(occurrence.start, zone.clone())
    }?;
    let first = own_day(&event.start)?;
    let days = match next {
        Scope::Series => model::days_between(instance, first),
        Scope::Occurrence => model::days_between(first, instance),
    };
    let zone = if all_day { ui::local_zone() } else { zone };
    model::days_later(start, days, zone)
}

/// Returns a move or a change to one occurrence to its previous state.
pub(super) fn restored(event: &CalendarEvent) -> CalendarEventDraft {
    CalendarEventDraft {
        transparent: None,
        id: Some(event.id),
        recurrence_id: None,
        calendar: event.calendar,
        summary: event.summary.clone(),
        description: event.description.clone(),
        location: event.location.clone(),
        start: event.start.clone(),
        end: Some(event.end.clone()),
        recurrence: event.recurrence.clone(),
        exdates: event.exdates.clone(),
        overrides: event.overrides.clone(),
        reminders: event.reminders.clone(),
        attendees: event.attendees.clone(),
        message: event.message,
    }
}

impl Fields {
    /// What the form compares with to know whether something would be lost: a
    /// title typed before it opened would. A new event with no calendar of
    /// its own goes to `calendar`.
    fn new(edit: &Edit, calendar: Option<CalendarId>) -> Self {
        match edit {
            Edit::New {
                when,
                calendar: chosen,
                ..
            }
            | Edit::Reuse {
                when,
                calendar: chosen,
                ..
            } => {
                let mut fields = Self {
                    title: String::new(),
                    location: String::new(),
                    description: String::new(),
                    attendees: Rc::default(),
                    start: None,
                    end: None,
                    all_day: false,
                    calendar: chosen.or(calendar),
                    transparent: false,
                    reminders: Rc::new(vec![EventReminder { minutes_before: 10 }]),
                    repeat: Repeat::Never,
                    count: String::new(),
                    until: None,
                };
                if let Edit::Reuse {
                    title,
                    location,
                    transparent,
                    description,
                    reminders,
                    ..
                } = edit
                {
                    fields.title.clone_from(title);
                    fields.location.clone_from(location);
                    fields.description.clone_from(description);
                    fields.transparent = *transparent;
                    fields.reminders = Rc::new(reminders.clone());
                }
                fields.take(*when);
                fields
            }
            Edit::Event { event, .. } => Self::of(event),
        }
    }

    /// The whole event as it is saved.
    fn of(event: &CalendarEvent) -> Self {
        let mut fields = Self {
            title: event.summary.clone(),
            location: event.location.clone().unwrap_or_default(),
            description: event.description.clone().unwrap_or_default(),
            attendees: Rc::new(event.attendees.clone()),
            start: instant(&event.start),
            end: instant(&event.end),
            all_day: false,
            calendar: Some(event.calendar),
            transparent: event.transparent,
            reminders: Rc::new(event.reminders.clone()),
            repeat: Repeat::Never,
            count: String::new(),
            until: None,
        };
        if event.start.all_day {
            fields.take(When {
                start: event.start.seconds,
                end: event.end.seconds,
                all_day: true,
            });
        }
        (fields.repeat, fields.count, fields.until) = Repeat::of(event, own_day(&event.start));
        fields
    }

    /// Takes place at `when`. A whole-day event keeps hours too, for when it
    /// stops being one.
    fn take(&mut self, when: When) {
        self.all_day = when.all_day;
        (self.start, self.end) = if when.all_day {
            when.days().map_or((None, None), |(first, last)| {
                (model::at_hour(first, 9), model::at_hour(last, 10))
            })
        } else {
            (Some(when.start), Some(when.end))
        };
    }

    /// What the form opens with when one instance of a repeating event is
    /// edited: its own times and text, not the series'.
    fn occurrence(edit: &Edit, calendar: Option<CalendarId>) -> Self {
        let Edit::Event { event, occurrence } = edit else {
            return Self::new(edit, calendar);
        };
        if event.recurrence.is_none() {
            return Self::new(edit, calendar);
        }
        let mut fields = Self {
            title: occurrence.summary.clone(),
            location: occurrence.location.clone().unwrap_or_default(),
            description: occurrence.description.clone().unwrap_or_default(),
            attendees: Rc::new(occurrence.attendees.clone()),
            transparent: occurrence.transparent,
            reminders: Rc::new(occurrence.reminders.clone()),
            ..Self::of(event)
        };
        fields.take(When::of(occurrence));
        fields
    }

    /// What the form holds as it turns from `old` to `next`: what was
    /// changed stays, the rest is `next`'s. `carry` takes a start to the days
    /// of `next`. Its calendar and rule are always `next`'s: only a series
    /// has them.
    fn carried(self, old: &Self, next: &Self, carry: impl FnOnce(i64) -> Option<i64>) -> Self {
        let same = (self.start, self.end, self.all_day) == (old.start, old.end, old.all_day);
        let (start, end, all_day) = if same {
            (next.start, next.end, next.all_day)
        } else {
            let start = if self.start == old.start {
                next.start
            } else {
                self.start.and_then(carry)
            };
            (start, self.end_from(start), self.all_day)
        };
        Self {
            title: kept(self.title, &old.title, &next.title),
            location: kept(self.location, &old.location, &next.location),
            description: kept(self.description, &old.description, &next.description),
            // A guest of this occurrence must never silently become a
            // participant of the entire series, or vice versa.
            attendees: Rc::clone(&next.attendees),
            start,
            end,
            all_day,
            calendar: next.calendar,
            transparent: kept(self.transparent, &old.transparent, &next.transparent),
            reminders: Rc::clone(&next.reminders),
            repeat: next.repeat,
            count: next.count.clone(),
            until: next.until,
        }
    }

    /// What the person changed since `base`, over the event as it is in
    /// `latest`.
    fn rebased(&self, base: &Self, latest: &Self) -> Result<Self, &'static str> {
        // Unlike a switch of scope, a refresh keeps edits to the guest list,
        // alerts and rule. Don't lose an answer or combine unrelated edits to
        // the same list or recurrence rule.
        fn reconcile<T: PartialEq>(mine: T, old: T, next: T) -> Result<T, &'static str> {
            if mine == old {
                Ok(next)
            } else if next == old || next == mine {
                Ok(mine)
            } else {
                Err("calendar.team.changed")
            }
        }
        let (repeat, count, until) = reconcile(
            (self.repeat, &self.count, self.until),
            (base.repeat, &base.count, base.until),
            (latest.repeat, &latest.count, latest.until),
        )?;
        let carried = self.clone().carried(base, latest, Some);
        // An end changed on its own is what the person chose: it does not move
        // along with a start that changed elsewhere.
        let end_alone =
            self.end != base.end && (self.start, self.all_day) == (base.start, base.all_day);
        Ok(Self {
            end: if end_alone { self.end } else { carried.end },
            calendar: kept(self.calendar, &base.calendar, &latest.calendar),
            attendees: Rc::clone(reconcile(
                &self.attendees,
                &base.attendees,
                &latest.attendees,
            )?),
            reminders: Rc::clone(reconcile(
                &self.reminders,
                &base.reminders,
                &latest.reminders,
            )?),
            repeat,
            count: count.clone(),
            until,
            ..carried
        })
    }

    /// Its end once it starts at `start`, as long as it is.
    fn end_from(&self, start: Option<i64>) -> Option<i64> {
        let (from, until, to) = (self.start?, self.end?, start?);
        if self.all_day {
            let days = model::days_between(local_date(from)?, local_date(to)?);
            return model::days_later(until, days, ui::local_zone());
        }
        until.checked_add(to.checked_sub(from)?)
    }

    /// How much of its end goes as its hours become whole days: those are
    /// the day it starts on where it is shorter than one, else the days it
    /// touches. An end at midnight is no day more.
    fn overhang(&self) -> i64 {
        const MINUTE: i64 = 60;
        let over = || {
            let (start, end) = self.interval()?;
            let when = When {
                start,
                end,
                all_day: false,
            };
            let (first, last) = when.days()?;
            let length = end.saturating_sub(start);
            let (last, over) = if length < DAY {
                (first, length)
            } else {
                (last, MINUTE)
            };
            (local_date(end)? != last).then_some(over)
        };
        over().unwrap_or(0)
    }

    /// The first and last day of a whole-day event.
    fn days(&self) -> Option<(Date, Date)> {
        let days = (local_date(self.start?)?, local_date(self.end?)?);
        (days.0 <= days.1).then_some(days)
    }

    /// The time taken, `None` while it ends before it starts, or a whole day
    /// with it.
    fn interval(&self) -> Option<(i64, i64)> {
        if self.all_day {
            let (first, last) = self.days()?;
            return Some((
                model::at_hour(first, 0)?,
                model::at_hour(model::add_days(last, 1), 0)?,
            ));
        }
        let (start, end) = (self.start?, self.end?);
        (start <= end).then_some((start, end))
    }

    /// The rule and exceptions of a timed series use the series' own clocks.
    fn times(&self, event: Option<&CalendarEvent>) -> Option<(EventTime, EventTime)> {
        self.interval()?;
        if self.all_day {
            let (first, last) = self.days()?;
            let zone = ui::local_zone()
                .iana_name()
                .map_or(EventZone::Utc, |name| EventZone::Named(name.to_owned()));
            let day = |seconds| EventTime {
                seconds,
                zone: zone.clone(),
                all_day: true,
            };
            return Some((
                day(model::utc_midnight(first)?),
                day(model::utc_midnight(model::add_days(last, 1))?),
            ));
        }
        let (start, end) = (self.start?, self.end?);
        // A floating series follows the displayed wall clock. On a device
        // with only a fixed offset, the UTC fallback below could otherwise
        // shift its weekday even when the writer only changes the title.
        if let Some(event) = event
            && event.recurrence.is_some()
            && !event.start.all_day
            && (event.start.zone == EventZone::Floating || !is_local(&event.start))
        {
            return Some((
                occurrence_time(start, false, &event.start.zone),
                occurrence_time(end, false, &event.end.zone),
            ));
        }
        let zone = ui::local_zone()
            .iana_name()
            .map_or(EventZone::Utc, |name| EventZone::Named(name.to_owned()));
        let at = |seconds| EventTime {
            seconds,
            zone: zone.clone(),
            all_day: false,
        };
        Some((at(start), at(end)))
    }

    /// The event to save, or the key of what is missing. `initial` is what
    /// the form opened with: what the person left alone is saved as it was.
    fn draft(
        &self,
        edit: &Edit,
        initial: &Self,
        scope: Scope,
    ) -> Result<CalendarEventDraft, &'static str> {
        if self.title.trim().is_empty() {
            return Err("calendar.title_required");
        }
        self.build_draft(edit, initial, scope)
    }

    fn build_draft(
        &self,
        edit: &Edit,
        initial: &Self,
        scope: Scope,
    ) -> Result<CalendarEventDraft, &'static str> {
        let calendar = self.calendar.ok_or("calendar.calendar_required")?;
        let event = edit.event();
        // Only an event that came without length is saved without one.
        if !self.all_day
            && self.start == self.end
            && (event.is_none() || initial.start != initial.end)
        {
            return Err("calendar.end_after_start");
        }
        let (mut start, mut end) = self.times(event).ok_or("calendar.end_after_start")?;
        let day = own_day(&start).ok_or("calendar.end_after_start")?;
        if scope == Scope::Occurrence
            && let Some(event) = event
            && event.recurrence.is_some()
            && let Edit::Event { occurrence, .. } = edit
        {
            let unchanged = (self.start, self.end, self.all_day)
                == (initial.start, initial.end, initial.all_day);
            let (single_start, single_end) = if unchanged {
                // A moved meeting can name different zones from the series.
                // Editing its notes must not rewrite those original times.
                let change = occurrence_override(event, occurrence);
                let moved = change.and_then(|change| change.start.as_ref());
                let start = moved.cloned().unwrap_or_else(|| {
                    occurrence_time(occurrence.start, occurrence.all_day, &event.start.zone)
                });
                let end = change
                    .and_then(|change| change.end.clone())
                    .unwrap_or_else(|| {
                        let zone = moved.map_or(&event.end.zone, |start| &start.zone);
                        occurrence_time(occurrence.end, occurrence.all_day, zone)
                    });
                (start, end)
            } else {
                (start.clone(), end.clone())
            };
            let text = |value: &str| {
                let value = value.trim();
                (!value.is_empty()).then(|| value.to_owned())
            };
            let instance = occurrence_instance(event, occurrence);
            let mut overrides = Vec::new();
            if self.attendees != initial.attendees {
                overrides.push(EventOverride {
                    transparent: None,
                    recurrence_id: instance.clone(),
                    start: None,
                    end: None,
                    summary: None,
                    location: None,
                    description: None,
                    reminders: None,
                    cancelled: false,
                    attendees: self.attendees.as_ref().clone(),
                    replace_attendees: true,
                    inherit_answers: false,
                    invited_addresses: Vec::new(),
                    message: None,
                });
            }
            return Ok(CalendarEventDraft {
                transparent: (self.transparent != initial.transparent).then_some(self.transparent),
                id: Some(event.id),
                recurrence_id: Some(instance),
                calendar: event.calendar,
                summary: self.title.trim().to_owned(),
                description: text(&self.description),
                location: text(&self.location),
                start: single_start,
                end: Some(single_end),
                recurrence: event.recurrence.clone(),
                exdates: Vec::new(),
                overrides,
                reminders: self.reminders.as_ref().clone(),
                attendees: event.attendees.clone(),
                message: event.message,
            });
        }
        let mut exdates = Vec::new();
        let mut overrides = Vec::new();
        let mut recurrence = self.repeat.limited(day, &self.count)?;
        if let Some(event) = event {
            if self.repeat == Repeat::Kept {
                recurrence.clone_from(&event.recurrence);
            }
            let moved = (self.start, self.all_day) != (initial.start, initial.all_day);
            // One that begins to repeat does so by the clocks here, as the
            // form shows it.
            let settles =
                event.recurrence.is_none() && recurrence.is_some() && !is_local(&event.start);
            if !moved && self.end == initial.end && !settles {
                start = event.start.clone();
                end = event.end.clone();
            }
            // The exceptions name instances by their start, so they move
            // with it; an event that no longer repeats has none.
            if recurrence.is_some() {
                exdates.clone_from(&event.exdates);
                overrides.clone_from(&event.overrides);
                if moved {
                    let shift = |time: &mut EventTime| {
                        if let Some(next) = moved_instance(time, &event.start, &start) {
                            *time = next;
                        }
                    };
                    exdates.iter_mut().for_each(shift);
                    overrides.iter_mut().for_each(|change| {
                        let old = change.recurrence_id.clone();
                        if let Some(next) = moved_instance(&old, &event.start, &start) {
                            let delta = next.seconds.saturating_sub(old.seconds);
                            change.recurrence_id = next;
                            if self.all_day != initial.all_day {
                                // Hours say nothing about whole days, nor
                                // the other way: it takes the series' time.
                                change.start = None;
                                change.end = None;
                            }
                            for time in [&mut change.start, &mut change.end].into_iter().flatten() {
                                time.seconds = time.seconds.saturating_add(delta);
                            }
                        }
                    });
                }
            }
        }
        if self.repeat != Repeat::Kept
            && let (Some(rule), Some(cutoff)) = (&mut recurrence, self.until)
        {
            let until = local_date(cutoff)
                .filter(|date| *date >= day)
                .ok_or("calendar.pattern.until_error")?;
            if !self.count.trim().is_empty() {
                return Err("calendar.pattern.one_limit");
            }
            rule.push_str(";UNTIL=");
            rule.push_str(&pattern::until(&start, until).ok_or("calendar.pattern.until_error")?);
        }

        let text = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        Ok(CalendarEventDraft {
            transparent: Some(self.transparent),
            id: event.map(|event| event.id),
            recurrence_id: None,
            calendar,
            summary: self.title.trim().to_owned(),
            description: text(&self.description),
            location: text(&self.location),
            start,
            end: Some(end),
            recurrence,
            exdates,
            overrides,
            reminders: self.reminders.as_ref().clone(),
            attendees: self.attendees.as_ref().clone(),
            message: match edit {
                Edit::New { message, .. } => *message,
                Edit::Reuse { .. } => None,
                Edit::Event { event, .. } => event.message,
            },
        })
    }
}

/// `now`, unless it was left as `old`: then `next`.
fn kept<T: PartialEq + Clone>(now: T, old: &T, next: &T) -> T {
    if now == *old { next.clone() } else { now }
}

/// The instance `pressed` was of, as `event` has it now. A series that no
/// longer has it takes no change of it: saved anyway, the change would bring
/// back a deleted instance or reach none.
pub(super) async fn instance_now(
    store: Store,
    event: &CalendarEvent,
    pressed: &CalendarOccurrence,
) -> Result<CalendarOccurrence, Message> {
    // It may have been moved far from where the rule puts it.
    let named = occurrence_instance(event, pressed).seconds;
    let at = event
        .overrides
        .iter()
        .find(|change| change.recurrence_id.seconds == named)
        .and_then(|change| change.start.as_ref())
        .map_or(named, |start| start.seconds);
    // Floating times and whole days are written as if UTC: two days around
    // cover every zone.
    let zone = ui::calendar_zone(&ui::local_zone());
    let found = store
        .calendar_events(at.saturating_sub(2 * DAY), at.saturating_add(2 * DAY), zone)
        .await?
        .into_iter()
        .find(|other| {
            other.event == event.id && other.recurring && other.instance == pressed.instance
        });
    found.ok_or_else(|| {
        // Deleted, or the series is still there and goes by other times now.
        let deleted = event.exdates.iter().any(|time| time.seconds == named)
            || event
                .overrides
                .iter()
                .any(|change| change.cancelled && change.recurrence_id.seconds == named);
        Message::Label(if deleted {
            "calendar.event_gone"
        } else {
            "calendar.occurrence_moved"
        })
    })
}

/// `draft`, made of the event as the form opened, or, where a sync or an
/// answer changed that event since, of what the person changed over what it,
/// or the one instance being saved, holds now.
async fn over_latest(
    store: Store,
    edit: &Edit,
    base: &Fields,
    mine: &Fields,
    scope: Scope,
    draft: CalendarEventDraft,
) -> Result<CalendarEventDraft, Message> {
    let Edit::Event { event, occurrence } = edit else {
        return Ok(draft);
    };
    let current = store
        .calendar_event(event.id)
        .await?
        .ok_or(Message::Label("calendar.event_gone"))?;
    if current == **event {
        return Ok(draft);
    }
    let one = draft.recurrence_id.is_some();
    let occurrence = if one {
        Rc::new(instance_now(store, &current, occurrence).await?)
    } else {
        Rc::clone(occurrence)
    };
    let edit = Edit::Event {
        event: Box::new(current),
        occurrence,
    };
    let latest = if one {
        Fields::occurrence(&edit, None)
    } else {
        Fields::new(&edit, None)
    };
    mine.rebased(base, &latest)
        .and_then(|fields| fields.draft(&edit, &latest, scope))
        .map_err(Message::Label)
}

/// The event time of an occurrence's instant in the zone its series uses.
fn occurrence_time(seconds: i64, all_day: bool, zone: &EventZone) -> EventTime {
    let seconds = match zone {
        EventZone::Floating if !all_day => Timestamp::from_second(seconds)
            .ok()
            .and_then(|at| {
                at.to_zoned_datetime(ui::local_zone())
                    .datetime()
                    .to_zoned_datetime(TimeZone::UTC)
                    .ok()
            })
            .map_or(seconds, |at| at.timestamp().as_second()),
        _ => seconds,
    };
    EventTime {
        seconds,
        zone: zone.clone(),
        all_day,
    }
}

/// The start of the instance a recurring occurrence names.
pub(super) fn occurrence_instance(
    event: &CalendarEvent,
    occurrence: &CalendarOccurrence,
) -> EventTime {
    occurrence_override(event, occurrence).map_or_else(
        || occurrence_time(occurrence.instance, event.start.all_day, &event.start.zone),
        |change| change.recurrence_id.clone(),
    )
}

/// The original recurrence id identifies the exception, even when it
/// moved to another date or the file wrote the id in a different zone.
pub(super) fn occurrence_override<'a>(
    event: &'a CalendarEvent,
    item: &CalendarOccurrence,
) -> Option<&'a EventOverride> {
    event.overrides.iter().find(|change| {
        let id = &change.recurrence_id;
        if id.all_day {
            id.seconds == item.instance
        } else {
            instant(id) == Some(item.instance)
        }
    })
}

/// The start of `instance` once its series starts at `to` instead of `from`:
/// as far from it on the series' wall clock as before.
fn moved_instance(instance: &EventTime, from: &EventTime, to: &EventTime) -> Option<EventTime> {
    let wall = |time: &EventTime, zone: TimeZone| {
        let (seconds, zone) = if time.all_day {
            (time.seconds, TimeZone::UTC)
        } else {
            (instant(time)?, zone)
        };
        Some(
            Timestamp::from_second(seconds)
                .ok()?
                .to_zoned_datetime(zone)
                .datetime(),
        )
    };
    let (instance, from, start) = (
        wall(instance, zone_of(from))?,
        wall(from, zone_of(from))?,
        wall(to, zone_of(to))?,
    );
    // Whole days between the starts, then the new time of day: a series
    // turned from a day into hours keeps its instances' days.
    let days = instance.date().duration_since(from.date()).as_hours() / 24;
    let moved = model::add_days(start.date(), days).to_datetime(start.time());
    let zone = if to.all_day {
        TimeZone::UTC
    } else {
        zone_of(to)
    };
    Some(EventTime {
        seconds: moved.to_zoned_datetime(zone).ok()?.timestamp().as_second(),
        zone: to.zone.clone(),
        all_day: to.all_day,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Idle,
    Confirming,
    Saving,
}

#[derive(Clone, PartialEq)]
enum Feedback {
    Invalid(&'static str),
    Failed(Message),
}

impl Feedback {
    fn text(&self) -> String {
        match self {
            Self::Invalid(key) => nsh_core::t!(*key),
            Self::Failed(message) => message.text(),
        }
    }
}

/// An occurrence can move independently of the rest of its series. The
/// other occurrences must still reserve their time when it does.
#[derive(Clone, Copy)]
pub(super) struct Editing {
    id: CalendarEventId,
    instance: i64,
    scope: Signal<Scope>,
}

impl Editing {
    pub(super) fn single(occurrence: &CalendarOccurrence) -> Self {
        Self {
            id: occurrence.event,
            instance: occurrence.instance,
            scope: signal(Scope::Occurrence),
        }
    }
}

fn blocks(planner: Planner, own: Option<Editing>, event: &CalendarOccurrence) -> bool {
    let same = own.is_some_and(|own| {
        event.event == own.id
            && (own.scope.get() == Scope::Series || event.instance == own.instance)
    });
    !same && event.blocks_time(planner.answer(event))
}

#[derive(PartialEq)]
struct Availability {
    events: Vec<CalendarOccurrence>,
    holds: Vec<fluxmail_proto::CalendarHold>,
}

impl Availability {
    fn reserved(&self, now: i64) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.holds
            .iter()
            .filter(move |hold| hold.expires > now)
            .flat_map(|hold| hold.slots.iter().map(|slot| slot.span()))
    }
}

/// The clock, visible calendars and events can all change while the form
/// is open. Only display the answer for the current range and revision.
#[derive(Clone, PartialEq)]
struct Window {
    from: i64,
    to: i64,
    zone: Option<String>,
    revision: u64,
}

impl Window {
    fn new(store: Store, (from, to): (i64, i64)) -> Self {
        Self {
            from,
            to,
            zone: ui::calendar_zone(&ui::local_zone()),
            revision: store.calendar_revision(),
        }
    }

    async fn events(&self, store: Store) -> Result<Rc<Availability>, Message> {
        // All-day dates use UTC midnight, so fetch a day beyond either edge
        // and compare their actual local midnights when checking overlap.
        let events = store
            .calendar_events(
                self.from.saturating_sub(DAY),
                self.to.saturating_add(DAY),
                self.zone.clone(),
            )
            .await?;
        let holds = store.calendar_holds().await?;
        Ok(Rc::new(Availability { events, holds }))
    }
}

/// What `interval` (tracked) overlaps in the calendars that show, but for
/// the event `own` and what the person declined: a sentence naming the
/// first, `None` where it is free.
pub(super) fn conflicts(
    planner: Planner,
    interval: Memo<Option<(i64, i64)>>,
    own: Option<Editing>,
) -> Memo<Option<String>> {
    let store = planner.store;
    let window = computed(move || interval.get().map(|span| Window::new(store, span)));
    let found = resource(
        move || window.get(),
        move |window, _| async move {
            let events = window.events(store).await?;
            Ok::<_, Message>((window, events))
        },
    );
    computed(move || {
        let (range, events) = found.get()?;
        if found.loading() || found.error().is_some() || range != window.get()? {
            return None;
        }
        if events
            .reserved(planner.now())
            .any(|(from, to)| from < range.to && to > range.from)
        {
            return Some(nsh_core::t!("calendar.hold.overlap"));
        }
        let mut over = events.events.iter().filter(|event| {
            blocks(planner, own, event)
                && When::of(event)
                    .instants()
                    .is_some_and(|(start, end)| start < range.to && end > range.from)
        });
        let first = over.next()?;
        let time = When::of(first).text();
        let others = over.count();
        Some(if others == 0 {
            nsh_core::t!("calendar.conflict", name = &first.summary, time = time)
        } else {
            nsh_core::t!(
                "calendar.conflict_more",
                name = &first.summary,
                time = time,
                count = others
            )
        })
    })
}

fn form(planner: Planner, edit: Rc<Edit>) -> impl IntoElement {
    let store = planner.store;
    store.notifications().defer_sync();
    let owner = Owner::current();
    let first_calendar = planner.usual_calendar();
    let recurring = edit.event().is_some_and(|event| event.recurrence.is_some());
    let series_base = Rc::new(Fields::new(&edit, first_calendar));
    let occurrence_base = Rc::new(Fields::occurrence(&edit, first_calendar));
    let scope = signal(if recurring {
        Scope::Occurrence
    } else {
        Scope::Series
    });
    let opening: &Fields = if recurring {
        &occurrence_base
    } else {
        &series_base
    };
    let (typed, failed) = match edit.as_ref() {
        Edit::New { title, failed, .. } => (title.clone(), failed.clone()),
        Edit::Event { .. } | Edit::Reuse { .. } => (opening.title.clone(), None),
    };
    let title = signal(typed);
    let location = signal(opening.location.clone());
    let description = signal(opening.description.clone());
    let attendees = signal(Rc::clone(&opening.attendees));
    let roster = participants::Manager::new(store, attendees);
    let start = signal(opening.start);
    let end = signal(opening.end);
    let all_day = signal(opening.all_day);
    let transparent = signal(opening.transparent);
    let calendar = signal(opening.calendar);
    let reminders = signal(Rc::clone(&opening.reminders));
    let alarms = reminders::Panel::new(reminders);
    let repeat = signal(opening.repeat);
    let count = signal(opening.count.clone());
    let until = signal(opening.until);
    let fields = move || Fields {
        title: title.get(),
        location: location.get(),
        description: description.get(),
        attendees: attendees.get(),
        start: start.get(),
        end: end.get(),
        all_day: all_day.get(),
        calendar: calendar.get(),
        transparent: transparent.get(),
        reminders: reminders.get(),
        repeat: repeat.get(),
        count: count.get(),
        until: until.get(),
    };
    let work = signal(Work::Idle);
    let locked = move || work.get() != Work::Idle;
    let feedback = signal(failed.map(Feedback::Failed));
    let edited = move || feedback.set(None);

    // Moving the start keeps the event's length.
    let held_start = signal(opening.start);
    // The calendar and the rule chosen for the series, while the form is
    // about one instance, which has neither of its own.
    let held_series = stored((
        series_base.calendar,
        series_base.repeat,
        series_base.count.clone(),
        series_base.until,
    ));
    // What the end is short of while whole days are on, which the hours get
    // back.
    let trimmed = stored(0_i64);
    let apply_scope = {
        let edit = Rc::clone(&edit);
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
        move |next: Scope| {
            let Edit::Event { event, occurrence } = edit.as_ref() else {
                return;
            };
            if scope.get_untracked() == next {
                return;
            }
            let now = untracked(fields);
            let (whole, from) = (now.all_day, now.start);
            let carry = |start| carried_start(event, occurrence, next, start, whole);
            let fields = if next == Scope::Occurrence {
                held_series.replace((now.calendar, now.repeat, now.count.clone(), now.until));
                now.carried(&series_base, &occurrence_base, carry)
            } else {
                let (calendar, repeat, count, until) = held_series.get();
                Fields {
                    calendar,
                    repeat,
                    count,
                    until,
                    ..now.carried(&occurrence_base, &series_base, carry)
                }
            };
            // Whole days keep how many they are; the hours under them go as
            // far as their start.
            trimmed.replace(if whole && fields.all_day {
                let later = from
                    .zip(fields.start)
                    .and_then(|(from, to)| later_in_day(from, to));
                trimmed.get().saturating_add(later.unwrap_or_default())
            } else {
                0
            });
            batch(|| {
                title.set(fields.title);
                location.set(fields.location);
                description.set(fields.description);
                attendees.set(fields.attendees);
                start.set(fields.start);
                end.set(fields.end);
                all_day.set(fields.all_day);
                calendar.set(fields.calendar);
                transparent.set(fields.transparent);
                reminders.set(fields.reminders);
                repeat.set(fields.repeat);
                count.set(fields.count);
                until.set(fields.until);
                held_start.set(fields.start);
                scope.set(next);
                feedback.set(None);
            });
        }
    };
    let apply_scope = {
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
        move |next| {
            let current = scope.get_untracked();
            if current == next || work.get_untracked() != Work::Idle {
                return;
            }
            let base = match current {
                Scope::Series => &series_base,
                Scope::Occurrence => &occurrence_base,
            };
            let people_changed = attendees.get_untracked() != base.attendees;
            let alerts_changed = reminders.get_untracked() != base.reminders;
            if !people_changed && !alerts_changed {
                apply_scope(next);
                return;
            }
            work.set(Work::Confirming);
            let apply_scope = apply_scope.clone();
            store.run_operation(async move {
                let change = ui::confirm_destructive(
                    nsh_core::t!(if alerts_changed && people_changed {
                        "calendar.team.reminders.both"
                    } else if alerts_changed {
                        "calendar.team.reminders.switch_title"
                    } else {
                        "calendar.team.roster.switch_title"
                    }),
                    if alerts_changed {
                        "calendar.team.reminders.switch_hint"
                    } else {
                        "calendar.team.roster.switch_hint"
                    },
                    "calendar.discard",
                )
                .await;
                if owner.is_live() {
                    work.set(Work::Idle);
                    match change {
                        Ok(true) => apply_scope(next),
                        Ok(false) => {}
                        Err(error) => feedback.set(Some(Feedback::Failed(error))),
                    }
                }
            });
        }
    };
    let turn_all_day = move |next: bool| {
        let by = if next {
            let over = untracked(fields).overhang();
            trimmed.replace(over);
            -over
        } else {
            trimmed.replace(0)
        };
        batch(|| {
            if let Some(until) = end.get_untracked().filter(|_| by != 0) {
                end.set(Some(until.saturating_add(by)));
            }
            all_day.set(next);
            edited();
        });
    };
    let start_edited = move || {
        let next = start.get_untracked();
        if let (Some(from), Some(to), Some(until)) =
            (held_start.get_untracked(), next, end.get_untracked())
        {
            end.set(Some(until.saturating_add(to.saturating_sub(from))));
        }
        held_start.set(next);
        edited();
    };

    let is_open = {
        let edit = Rc::clone(&edit);
        move || {
            owner.is_live()
                && planner.editor.with_untracked(|open| {
                    open.as_ref().is_some_and(|open| Rc::ptr_eq(open, &edit))
                })
        }
    };
    let dismiss = {
        let is_open = is_open.clone();
        move || {
            if is_open() {
                planner.editor.set(None);
            }
        }
    };
    let settle = {
        let is_open = is_open.clone();
        let dismiss = dismiss.clone();
        move |title: &'static str, result: Result<(), Message>| match result {
            Ok(()) => dismiss(),
            Err(error) if is_open() => batch(|| {
                work.set(Work::Idle);
                feedback.set(Some(Feedback::Failed(error)));
            }),
            Err(error) => store.report(title, error),
        }
    };
    let request_close = {
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
        let dismiss = dismiss.clone();
        let settle = settle.clone();
        move || {
            if work.get_untracked() != Work::Idle {
                return;
            }
            let base = if scope.get_untracked() == Scope::Occurrence {
                &occurrence_base
            } else {
                &series_base
            };
            if untracked(fields) == **base {
                dismiss();
                return;
            }
            work.set(Work::Confirming);
            let settle = settle.clone();
            store.run_operation(async move {
                match ui::confirm_destructive(
                    nsh_core::t!("calendar.discard_title"),
                    "calendar.discard_hint",
                    "calendar.discard",
                )
                .await
                {
                    Ok(true) => settle("calendar.discard_title", Ok(())),
                    Ok(false) => {
                        work.try_set(Work::Idle);
                    }
                    Err(error) => settle("calendar.discard_title", Err(error)),
                }
            });
        }
    };
    let picked_time = signal(matches!(edit.as_ref(), Edit::Reuse { .. }));
    let submit = {
        let edit = Rc::clone(&edit);
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
        let settle = settle.clone();
        move || {
            if work.get_untracked() != Work::Idle {
                return;
            }
            let about = scope.get_untracked();
            let base = Rc::clone(if about == Scope::Occurrence {
                &occurrence_base
            } else {
                &series_base
            });
            let mine = untracked(fields);
            let draft = match untracked(|| mine.draft(&edit, &base, about)) {
                Ok(draft) => draft,
                Err(key) => {
                    feedback.set(Some(Feedback::Invalid(key)));
                    return;
                }
            };
            batch(|| {
                feedback.set(None);
                work.set(Work::Saving);
            });
            let settle = settle.clone();
            let event = draft.id;
            let reveal = picked_time
                .get_untracked()
                .then(|| start.get_untracked().and_then(local_date))
                .flatten();
            let edit = Rc::clone(&edit);
            store.run_operation(async move {
                let saved = match over_latest(store, &edit, &base, &mine, about, draft).await {
                    Ok(draft) => store.save_calendar_event(draft).await,
                    Err(error) => Err(error),
                };
                if let Some(event) = event.filter(|_| saved.is_ok()) {
                    planner.withdraw_undo(event);
                }
                if let Some(date) = reveal.filter(|_| saved.is_ok() && owner.is_live()) {
                    planner.go_to(date);
                }
                settle("calendar.save_failed", saved);
            });
        }
    };
    let delete = {
        let edit = Rc::clone(&edit);
        let dismiss = dismiss.clone();
        move |scope: Scope| {
            let Edit::Event { occurrence, .. } = edit.as_ref() else {
                return;
            };
            if work.get_untracked() == Work::Idle {
                dismiss();
                // It reads the event again: an Undo brings back what it is
                // now, not what the form opened with.
                moves::delete(planner, Rc::clone(occurrence), scope);
            }
        }
    };

    let event_id = edit.event().map(|event| event.id);
    let interval = computed(move || {
        Fields {
            title: String::new(),
            location: String::new(),
            description: String::new(),
            attendees: Rc::default(),
            start: start.get(),
            end: end.get(),
            all_day: all_day.get(),
            calendar: None,
            transparent: transparent.get(),
            reminders: Rc::default(),
            repeat: Repeat::Never,
            count: String::new(),
            until: None,
        }
        .interval()
    });
    let own = match edit.as_ref() {
        Edit::Event { event, occurrence } => Some(Editing {
            id: event.id,
            instance: occurrence.instance,
            scope,
        }),
        Edit::New { .. } | Edit::Reuse { .. } => None,
    };
    let conflict = conflicts(planner, interval, own);

    let heading = tr(if event_id.is_some() {
        "calendar.edit_event"
    } else {
        "calendar.new_event"
    });
    let removal = event_id.map(|_| {
        if recurring {
            let (one, all) = (delete.clone(), delete.clone());
            ui::menu(
                ui::menu_button(ButtonSize::Md, tr("calendar.delete"), tr("calendar.delete")),
                true,
            )
            .child(
                ui::danger_menu_item(None, tr("calendar.delete_occurrence"), move || {
                    one(Scope::Occurrence);
                })
                .disabled(locked),
            )
            .child(
                ui::danger_menu_item(None, tr("calendar.delete_series"), move || {
                    all(Scope::Series);
                })
                .disabled(locked),
            )
            .into_element()
        } else {
            let delete = delete.clone();
            ui::button(Variant::Danger, tr("calendar.delete"))
                .disabled(locked)
                .on_press(move || delete(Scope::Series))
                .into_element()
        }
    });
    let series_zone = {
        let event_zone = edit
            .event()
            .filter(|event| event.recurrence.is_some() && !is_local(&event.start))
            .map(|event| {
                zone_of(&event.start)
                    .iana_name()
                    .unwrap_or("UTC")
                    .to_owned()
            });
        computed(move || {
            if all_day.get() {
                None
            } else {
                event_zone.clone()
            }
        })
    };
    let first_day = {
        let edit = Rc::clone(&edit);
        computed(move || {
            fields()
                .times(edit.event())
                .and_then(|(from, _)| own_day(&from))
        })
    };
    let align = {
        let zone = edit
            .event()
            .filter(|event| event.recurrence.is_some())
            .map(|event| zone_of(&event.start));
        let zone = stored(zone);
        move |day: Date| {
            let Some(current) = first_day.get_untracked() else {
                return;
            };
            let days = model::days_between(current, day);
            let zone = if all_day.get_untracked() {
                ui::local_zone()
            } else {
                zone.get().unwrap_or_else(ui::local_zone)
            };
            if let Some(value) = start
                .get_untracked()
                .and_then(|value| model::days_later(value, days, zone))
            {
                start.set(Some(value));
                start_edited();
            }
        }
    };
    let preview = pattern::preview(
        planner,
        scope,
        fields,
        Rc::clone(&edit),
        Rc::clone(&series_base),
    );
    let kept_repeat = series_base.repeat == Repeat::Kept;
    let content = ui::dialog_body()
        .gap_4()
        .child(
            matches!(
                edit.as_ref(),
                Edit::New {
                    message: Some(_),
                    ..
                }
            )
            .then(|| ui::note(tr("calendar.from_mail.hint"))),
        )
        .child(
            matches!(edit.as_ref(), Edit::Reuse { .. })
                .then(|| ui::note(tr("calendar.reuse.hint"))),
        )
        .child(
            ui::text_field("calendar.field.title", title)
                .placeholder("calendar.field.title_placeholder")
                .auto_focus()
                .disabled(locked)
                .on_edit(edited)
                .on_submit(submit.clone()),
        )
        .child(when(
            move || recurring,
            move || {
                let one = apply_scope.clone();
                let all = apply_scope.clone();
                choice_field(
                    element_ref(),
                    "calendar.field.edit_scope",
                    move || {
                        if scope.get() == Scope::Occurrence {
                            nsh_core::t!("calendar.scope.occurrence")
                        } else {
                            nsh_core::t!("calendar.scope.series")
                        }
                    },
                    locked,
                    vec![
                        ui::check_menu_item(
                            tr("calendar.scope.occurrence"),
                            move || scope.get() == Scope::Occurrence,
                            move || one(Scope::Occurrence),
                        ),
                        ui::check_menu_item(
                            tr("calendar.scope.series"),
                            move || scope.get() == Scope::Series,
                            move || all(Scope::Series),
                        ),
                    ],
                )
            },
        ))
        .child(
            ui::switch_row(
                "calendar.all_day",
                None,
                move || all_day.get(),
                turn_all_day,
            )
            .disabled(locked),
        )
        .child(
            view()
                .flex_row()
                .gap_3()
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        ui::date_time_field("calendar.field.start", start, "calendar.pick_time")
                            .past()
                            .date_only(move || all_day.get())
                            .disabled(locked)
                            .on_edit(start_edited),
                    ),
                )
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        ui::date_time_field("calendar.field.end", end, "calendar.pick_time")
                            .past()
                            .after(move || start.get())
                            .date_only(move || all_day.get())
                            .disabled(locked)
                            .on_edit(edited),
                    ),
                ),
        )
        .child(when(
            move || !transparent.get() && conflict.with(Option::is_some),
            move || ui::caution(move || conflict.get().unwrap_or_default()),
        ))
        .child(when(
            move || {
                !all_day.get()
                    && (scope.get() == Scope::Occurrence || repeat.get() == Repeat::Never)
            },
            move || {
                free::finder(planner, own, start, interval, locked, move |when| {
                    batch(|| {
                        start.set(Some(when.start));
                        held_start.set(Some(when.start));
                        end.set(Some(when.end));
                        picked_time.set(true);
                        edited();
                    });
                })
            },
        ))
        .child(
            ui::text_field("mail.reader.invitation.location", location)
                .placeholder("calendar.field.location_placeholder")
                .optional()
                .disabled(locked)
                .on_edit(edited),
        )
        .child(
            ui::switch_row(
                "calendar.available.toggle",
                Some("calendar.available.hint"),
                move || transparent.get(),
                move |value| {
                    transparent.set(value);
                    edited();
                },
            )
            .disabled(locked),
        )
        .child(roster.button(locked))
        .child(calendar_select(planner, calendar, move || {
            locked() || scope.get() == Scope::Occurrence
        }))
        .child(when(
            move || scope.get() == Scope::Series,
            move || {
                let controls = pattern::Controls {
                    repeat,
                    count,
                    until,
                    series_zone,
                    kept: kept_repeat,
                };
                controls.options(first_day, locked, edited, align)
            },
        ))
        .child(preview)
        .child(alarms.field(store, work, feedback))
        .child(
            ui::text_field("calendar.field.description", description)
                .placeholder("calendar.field.description_placeholder")
                .optional()
                .multiline()
                .disabled(locked)
                .on_edit(edited),
        );
    let footer = ui::dialog_footer(
        view()
            .flex_1()
            .gap_2()
            .child(when(
                move || feedback.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        feedback
                            .with(|issue| issue.as_ref().map_or_else(String::new, Feedback::text))
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(removal)
                    .child(view().flex_1())
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(locked)
                            .on_press(request_close.clone()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("calendar.save_event"))
                            .busy(move || work.get() == Work::Saving)
                            .disabled(locked)
                            .on_press(submit),
                    ),
            ),
    );
    framed(heading, request_close, content, footer, roster, alarms)
}

/// The dialog around a scrolling body.
fn framed(
    title: impl Fn() -> String + Copy + 'static,
    on_close: impl Fn() + Clone + 'static,
    content: impl IntoElement,
    footer: impl IntoElement,
    roster: participants::Manager,
    alarms: reminders::Panel,
) -> impl IntoElement {
    let dismiss = on_close.clone();
    ui::modal(
        move || {
            if roster.open.get() {
                nsh_core::t!("calendar.team.roster.title")
            } else if alarms.open.get() {
                nsh_core::t!("calendar.team.reminders.title")
            } else {
                title()
            }
        },
        EDITOR_WIDTH,
        ModalPlacement::Adaptive,
        move || {
            if roster.open.get_untracked() {
                roster.close();
            } else if alarms.open.get_untracked() {
                alarms.close();
            } else {
                dismiss();
            }
        },
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
            )
            .child(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .style_when(
                        move || roster.open.get() || alarms.open.get(),
                        |s| s.hidden(),
                    )
                    .child(ui::dialog_title(title, on_close))
                    .child(
                        scroll()
                            .flex_1()
                            .min_h(px(0.0))
                            .keyboard_taps(KeyboardTaps::Handled)
                            .child(content),
                    )
                    .child(footer),
            )
            .child(when(move || roster.open.get(), move || roster.form()))
            .child(when(move || alarms.open.get(), move || alarms.form())),
    )
}

pub(super) fn calendar_select(
    planner: Planner,
    value: Signal<Option<CalendarId>>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let shown = move || {
        value
            .get()
            .and_then(|id| planner.calendar(id))
            .map(|calendar| calendar.name)
            .unwrap_or_default()
    };
    let own = planner.calendars.with_untracked(|calendars| {
        calendars
            .iter()
            .filter(|calendar| calendar.kind == CalendarKind::Local)
            .map(|calendar| (calendar.id, calendar.name.clone()))
            .collect::<Vec<_>>()
    });
    let items = own.into_iter().map(move |(id, name)| {
        ui::check_menu_item(
            move || name.clone(),
            move || value.get() == Some(id),
            move || value.set(Some(id)),
        )
    });
    choice_field(
        element_ref(),
        "calendar.field.calendar",
        shown,
        disabled,
        items.collect(),
    )
}

fn choice_field(
    trigger: ElementRef,
    label: &'static str,
    shown: impl Fn() -> String + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    items: Vec<nsh_base::MenuItemElement>,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .child(ui::caption(tr(label)))
        .child(
            ui::trailing_menu(
                ui::menu_button(ButtonSize::Md, shown, move || {
                    nsh_core::t!(
                        "calendar.field_value",
                        field = nsh_core::t!(label),
                        value = shown()
                    )
                })
                .element_ref(&trigger),
            )
            .children(items.into_iter().map(move |item| item.disabled(disabled))),
        )
}

#[test]
fn rebasing_keeps_guest_alert_and_count_edits_without_overwriting_a_new_answer() {
    use fluxmail_proto::{ParticipantRole, ParticipationStatus};

    let guest = Participant {
        address: "pat@example.org".into(),
        name: None,
        role: ParticipantRole::Required,
        status: ParticipationStatus::NeedsAction,
        rsvp: true,
    };
    let base = Fields {
        title: "Design sync".into(),
        location: String::new(),
        description: String::new(),
        attendees: Rc::new(vec![guest.clone()]),
        start: None,
        end: None,
        all_day: false,
        calendar: None,
        transparent: false,
        reminders: Rc::default(),
        repeat: Repeat::Weekly,
        count: "3".into(),
        until: None,
    };
    let mine = Fields {
        attendees: Rc::new(vec![Participant {
            role: ParticipantRole::Optional,
            ..guest.clone()
        }]),
        reminders: Rc::new(vec![EventReminder { minutes_before: 15 }]),
        count: "5".into(),
        ..base.clone()
    };
    let renamed = Fields {
        title: "Product sync".into(),
        ..base.clone()
    };
    let expected = Fields {
        title: renamed.title.clone(),
        ..mine.clone()
    };
    assert!(mine.rebased(&base, &renamed).unwrap() == expected);
    assert!(renamed.rebased(&base, &mine).unwrap() == expected);
    let answered = Fields {
        attendees: Rc::new(vec![Participant {
            status: ParticipationStatus::Accepted,
            ..guest
        }]),
        ..base.clone()
    };
    assert!(matches!(
        mine.rebased(&base, &answered),
        Err("calendar.team.changed")
    ));
    let rescheduled = Fields {
        repeat: Repeat::Monthly,
        ..base.clone()
    };
    assert!(matches!(
        mine.rebased(&base, &rescheduled),
        Err("calendar.team.changed")
    ));
}
