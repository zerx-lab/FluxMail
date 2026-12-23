//! The dialog of one event: a form for the person's own events, a card with
//! the answers for one that follows mail.

use std::rc::Rc;

use fluxmail_proto::{
    CalendarEvent, CalendarEventDraft, CalendarId, CalendarKind, CalendarOccurrence, EventReminder,
    EventTime, EventZone, InvitationResponse, Participant, ParticipationStatus,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

use super::{Planner, model};
use crate::{
    i18n::tr,
    store::{Message, Store, use_store},
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

const EDITOR_WIDTH: Points = px(520.0);

/// Whether saving a repeating event changes one instance or the series.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Occurrence,
    Series,
}

const DAY: i64 = 86_400;

/// What the dialog opens on.
#[derive(Clone, PartialEq)]
pub(super) enum Edit {
    New {
        start: i64,
        end: i64,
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
            Self::New { .. } => None,
            Self::Event { event, .. } => Some(event),
        }
    }
}

pub(super) fn overlay(planner: Planner) -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        let edit = planner.editor.get()?;
        Some(untracked(|| {
            let followed = match edit.as_ref() {
                Edit::New { .. } => None,
                Edit::Event { event, occurrence } => planner
                    .calendar(event.calendar)
                    .is_none_or(|calendar| calendar.read_only)
                    .then(|| (event.clone(), Rc::clone(occurrence))),
            };
            match followed {
                Some((event, occurrence)) => {
                    details(store, planner, &event, &occurrence).into_element()
                }
                None => form(store, planner, edit).into_element(),
            }
        }))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reminder {
    None,
    Before(u32),
    /// Several, or a time this menu does not offer: kept as they are.
    Kept,
}

const REMINDERS: [(Reminder, &str); 7] = [
    (Reminder::None, "calendar.reminder.none"),
    (Reminder::Before(0), "calendar.reminder.start"),
    (Reminder::Before(5), "calendar.reminder.5"),
    (Reminder::Before(10), "calendar.reminder.10"),
    (Reminder::Before(15), "calendar.reminder.15"),
    (Reminder::Before(30), "calendar.reminder.30"),
    (Reminder::Before(60), "calendar.reminder.60"),
];

impl Reminder {
    fn of(event: &CalendarEvent) -> Self {
        Self::from_list(&event.reminders)
    }

    fn from_list(reminders: &[EventReminder]) -> Self {
        match reminders {
            [] => Self::None,
            [one] => {
                let choice = Self::Before(one.minutes_before);
                if REMINDERS.iter().any(|(offered, _)| *offered == choice) {
                    choice
                } else {
                    Self::Kept
                }
            }
            _ => Self::Kept,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Never,
    Daily,
    Weekly,
    Monthly,
    Yearly,
    /// A rule this menu does not offer: kept as it is.
    Kept,
}

const REPEATS: [(Repeat, &str); 5] = [
    (Repeat::Never, "calendar.repeat.none"),
    (Repeat::Daily, "calendar.repeat.daily"),
    (Repeat::Weekly, "calendar.repeat.weekly"),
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
            Self::Weekly => {
                let code = usize::try_from(day.weekday().to_monday_zero_offset())
                    .ok()
                    .and_then(|index| CODES.get(index))?;
                Some(format!("FREQ=WEEKLY;BYDAY={code}"))
            }
            Self::Monthly => Some(format!("FREQ=MONTHLY;BYMONTHDAY={}", day.day())),
            Self::Yearly => Some(format!(
                "FREQ=YEARLY;BYMONTH={};BYMONTHDAY={}",
                day.month(),
                day.day()
            )),
        }
    }

    fn of(event: &CalendarEvent, day: Option<Date>) -> Self {
        let Some(rule) = event.recurrence.as_deref() else {
            return Self::Never;
        };
        REPEATS
            .iter()
            .map(|(repeat, _)| *repeat)
            .find(|repeat| {
                day.and_then(|day| repeat.rule(day))
                    .is_some_and(|offered| offered == rule)
            })
            .unwrap_or(Self::Kept)
    }
}

/// The form's fields as they stand; an edit is lost when they differ from
/// the ones it opened with.
#[derive(Clone, PartialEq)]
struct Fields {
    title: String,
    location: String,
    description: String,
    /// Instants. Of a whole-day event only the days count, the end's being
    /// its last day.
    start: Option<i64>,
    end: Option<i64>,
    all_day: bool,
    calendar: Option<CalendarId>,
    reminder: Reminder,
    repeat: Repeat,
}

/// The instant of an event's time here; a floating one is this zone's.
fn instant(time: &EventTime) -> Option<i64> {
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

impl Fields {
    fn new(edit: &Edit, calendar: Option<CalendarId>) -> Self {
        match edit {
            Edit::New { start, end } => Self {
                title: String::new(),
                location: String::new(),
                description: String::new(),
                start: Some(*start),
                end: Some(*end),
                all_day: false,
                calendar,
                reminder: Reminder::Before(10),
                repeat: Repeat::Never,
            },
            Edit::Event { event, .. } => {
                let all_day = event.start.all_day;
                let (start, end) = if all_day {
                    model::span_days(event.start.seconds, event.end.seconds, true)
                        .map_or((None, None), |(first, last)| {
                            (model::at_hour(first, 9), model::at_hour(last, 10))
                        })
                } else {
                    (instant(&event.start), instant(&event.end))
                };
                Self {
                    title: event.summary.clone(),
                    location: event.location.clone().unwrap_or_default(),
                    description: event.description.clone().unwrap_or_default(),
                    start,
                    end,
                    all_day,
                    calendar: Some(event.calendar),
                    reminder: Reminder::of(event),
                    repeat: Repeat::of(event, start.and_then(local_date)),
                }
            }
        }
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
        let all_day = occurrence.all_day;
        let (start, end) = if all_day {
            model::span_days(occurrence.start, occurrence.end, true)
                .map_or((None, None), |(first, last)| {
                    (model::at_hour(first, 9), model::at_hour(last, 10))
                })
        } else {
            (Some(occurrence.start), Some(occurrence.end))
        };
        Self {
            title: occurrence.summary.clone(),
            location: occurrence.location.clone().unwrap_or_default(),
            description: occurrence.description.clone().unwrap_or_default(),
            start,
            end,
            all_day,
            calendar: Some(event.calendar),
            reminder: Reminder::from_list(&occurrence.reminders),
            repeat: Repeat::of(event, start.and_then(local_date)),
        }
    }

    /// The first and last day of a whole-day event.
    fn days(&self) -> Option<(Date, Date)> {
        let days = (local_date(self.start?)?, local_date(self.end?)?);
        (days.0 <= days.1).then_some(days)
    }

    /// The time taken, `None` while it does not end after it starts.
    fn interval(&self) -> Option<(i64, i64)> {
        if self.all_day {
            let (first, last) = self.days()?;
            return Some((
                model::at_hour(first, 0)?,
                model::at_hour(model::add_days(last, 1), 0)?,
            ));
        }
        let (start, end) = (self.start?, self.end?);
        (start < end).then_some((start, end))
    }

    fn times(&self) -> Option<(EventTime, EventTime)> {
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
        let zone = ui::local_zone()
            .iana_name()
            .map_or(EventZone::Utc, |name| EventZone::Named(name.to_owned()));
        let at = |seconds| EventTime {
            seconds,
            zone: zone.clone(),
            all_day: false,
        };
        Some((at(self.start?), at(self.end?)))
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
        let calendar = self.calendar.ok_or("calendar.calendar_required")?;
        let (mut start, mut end) = self.times().ok_or("calendar.end_after_start")?;
        let day = self
            .start
            .and_then(local_date)
            .ok_or("calendar.end_after_start")?;
        let event = edit.event();
        if scope == Scope::Occurrence
            && let Some(event) = event
            && event.recurrence.is_some()
            && let Edit::Event { occurrence, .. } = edit
        {
            let unchanged = (self.start, self.end, self.all_day)
                == (initial.start, initial.end, initial.all_day);
            let (single_start, single_end) = if unchanged {
                (
                    occurrence_time(occurrence.start, occurrence.all_day, &event.start.zone),
                    occurrence_time(occurrence.end, occurrence.all_day, &event.end.zone),
                )
            } else {
                (start.clone(), end.clone())
            };
            let text = |value: &str| {
                let value = value.trim();
                (!value.is_empty()).then(|| value.to_owned())
            };
            return Ok(CalendarEventDraft {
                id: Some(event.id),
                recurrence_id: Some(occurrence_instance(event, occurrence)),
                calendar: event.calendar,
                summary: self.title.trim().to_owned(),
                description: text(&self.description),
                location: text(&self.location),
                start: single_start,
                end: Some(single_end),
                recurrence: event.recurrence.clone(),
                exdates: Vec::new(),
                overrides: Vec::new(),
                reminders: match self.reminder {
                    Reminder::None => Vec::new(),
                    Reminder::Before(minutes_before) => {
                        vec![EventReminder { minutes_before }]
                    }
                    Reminder::Kept => occurrence.reminders.clone(),
                },
                attendees: event.attendees.clone(),
                message: event.message,
            });
        }
        let mut exdates = Vec::new();
        let mut overrides = Vec::new();
        let mut recurrence = self.repeat.rule(day);
        if let Some(event) = event {
            if self.repeat == Repeat::Kept {
                recurrence.clone_from(&event.recurrence);
            }
            let moved = (self.start, self.all_day) != (initial.start, initial.all_day);
            if !moved && self.end == initial.end {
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
                            for time in [&mut change.start, &mut change.end].into_iter().flatten() {
                                time.seconds = time.seconds.saturating_add(delta);
                            }
                        }
                    });
                }
            }
        }
        let text = |value: &str| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        Ok(CalendarEventDraft {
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
            reminders: match self.reminder {
                Reminder::None => Vec::new(),
                Reminder::Before(minutes_before) => vec![EventReminder { minutes_before }],
                Reminder::Kept => event.map(|e| e.reminders.clone()).unwrap_or_default(),
            },
            attendees: event.map(|e| e.attendees.clone()).unwrap_or_default(),
            message: event.and_then(|e| e.message),
        })
    }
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
fn occurrence_instance(event: &CalendarEvent, occurrence: &CalendarOccurrence) -> EventTime {
    occurrence_time(occurrence.instance, event.start.all_day, &event.start.zone)
}

/// The start of `instance` once its series starts at `to` instead of `from`:
/// as far from it on the wall clock as before.
fn moved_instance(instance: &EventTime, from: &EventTime, to: &EventTime) -> Option<EventTime> {
    let wall = |time: &EventTime| {
        let zone = if time.all_day {
            TimeZone::UTC
        } else {
            ui::local_zone()
        };
        let seconds = if time.all_day {
            time.seconds
        } else {
            instant(time)?
        };
        Some(
            Timestamp::from_second(seconds)
                .ok()?
                .to_zoned_datetime(zone)
                .datetime(),
        )
    };
    let (instance, from, start) = (wall(instance)?, wall(from)?, wall(to)?);
    // Whole days between the starts, then the new time of day: a series
    // turned from a day into hours keeps its instances' days.
    let days = instance.date().duration_since(from.date()).as_hours() / 24;
    let moved = model::add_days(start.date(), days).to_datetime(start.time());
    let zone = if to.all_day {
        TimeZone::UTC
    } else {
        ui::local_zone()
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

/// What the conflict check found for one interval.
#[derive(Clone, PartialEq)]
struct Conflicts {
    interval: (i64, i64),
    first: Option<Rc<CalendarOccurrence>>,
    others: usize,
}

fn form(store: Store, planner: Planner, edit: Rc<Edit>) -> impl IntoElement {
    let owner = Owner::current();
    let first_calendar = planner.calendars.with_untracked(|calendars| {
        let own = || {
            calendars
                .iter()
                .filter(|calendar| calendar.kind == CalendarKind::Local)
        };
        own()
            .find(|calendar| calendar.enabled)
            .or_else(|| own().next())
            .map(|calendar| calendar.id)
    });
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
    let title = signal(opening.title.clone());
    let location = signal(opening.location.clone());
    let description = signal(opening.description.clone());
    let start = signal(opening.start);
    let end = signal(opening.end);
    let all_day = signal(opening.all_day);
    let calendar = signal(opening.calendar);
    let reminder = signal(opening.reminder);
    let repeat = signal(opening.repeat);
    let fields = move || Fields {
        title: title.get(),
        location: location.get(),
        description: description.get(),
        start: start.get(),
        end: end.get(),
        all_day: all_day.get(),
        calendar: calendar.get(),
        reminder: reminder.get(),
        repeat: repeat.get(),
    };
    let work = signal(Work::Idle);
    let locked = move || work.get() != Work::Idle;
    let feedback = signal(None::<Feedback>);
    let edited = move || feedback.set(None);

    // Moving the start keeps the event's length.
    let held_start = signal(opening.start);
    let apply_scope = {
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
        move |next: Scope| {
            if scope.get_untracked() == next {
                return;
            }
            let target = if next == Scope::Occurrence {
                &occurrence_base
            } else {
                &series_base
            };
            batch(|| {
                title.set(target.title.clone());
                location.set(target.location.clone());
                description.set(target.description.clone());
                start.set(target.start);
                end.set(target.end);
                all_day.set(target.all_day);
                calendar.set(target.calendar);
                reminder.set(target.reminder);
                repeat.set(target.repeat);
                held_start.set(target.start);
                scope.set(next);
                feedback.set(None);
            });
        }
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
    let submit = {
        let edit = Rc::clone(&edit);
        let series_base = Rc::clone(&series_base);
        let occurrence_base = Rc::clone(&occurrence_base);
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
            let draft = match untracked(|| fields().draft(&edit, base, scope.get_untracked())) {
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
            store.run_operation(async move {
                let saved = store.save_calendar_event(draft).await;
                settle("calendar.save_failed", saved);
            });
        }
    };
    let delete = {
        let edit = Rc::clone(&edit);
        move |only_this: bool| {
            let Edit::Event { event, occurrence } = edit.as_ref() else {
                return;
            };
            if work.get_untracked() != Work::Idle {
                return;
            }
            batch(|| {
                feedback.set(None);
                work.set(Work::Confirming);
            });
            let id = event.id;
            let instance = only_this.then(|| EventTime {
                // A floating occurrence's instance is an instant in this
                // zone; the engine matches it against the floating wall clock
                // it was expanded from.
                seconds: match &event.start.zone {
                    EventZone::Floating if !event.start.all_day => {
                        Timestamp::from_second(occurrence.instance)
                            .ok()
                            .and_then(|at| {
                                at.to_zoned_datetime(ui::local_zone())
                                    .datetime()
                                    .to_zoned_datetime(TimeZone::UTC)
                                    .ok()
                            })
                            .map_or(occurrence.instance, |at| at.timestamp().as_second())
                    }
                    _ => occurrence.instance,
                },
                zone: event.start.zone.clone(),
                all_day: event.start.all_day,
            });
            let question = nsh_core::t!("calendar.delete_title", name = &event.summary);
            let consequence = if only_this {
                "calendar.delete_occurrence_hint"
            } else if event.recurrence.is_some() {
                "calendar.delete_series_hint"
            } else {
                "calendar.delete_hint"
            };
            let settle = settle.clone();
            store.run_operation(async move {
                let result =
                    match ui::confirm_destructive(question, consequence, "calendar.delete").await {
                        Ok(true) => {
                            work.try_set(Work::Saving);
                            store.delete_calendar_event(id, instance).await
                        }
                        Ok(false) => {
                            work.try_set(Work::Idle);
                            return;
                        }
                        Err(error) => Err(error),
                    };
                settle("calendar.delete_failed", result);
            });
        }
    };

    let event_id = edit.event().map(|event| event.id);
    let interval = computed(move || {
        Fields {
            title: String::new(),
            location: String::new(),
            description: String::new(),
            start: start.get(),
            end: end.get(),
            all_day: all_day.get(),
            calendar: None,
            reminder: Reminder::None,
            repeat: Repeat::Never,
        }
        .interval()
    });
    let conflicts = resource(
        move || interval.get(),
        move |(from, to), _| async move {
            let zone = untracked(ui::local_zone).iana_name().map(str::to_owned);
            // Whole days are kept as UTC dates: a day more on each side
            // finds them in every zone.
            let near = store
                .calendar_events(from.saturating_sub(DAY), to.saturating_add(DAY), zone)
                .await?;
            let mut over = near.into_iter().filter(|other| {
                Some(other.event) != event_id
                    && model::instants(other).is_some_and(|(start, end)| start < to && end > from)
            });
            let first = over.next().map(Rc::new);
            Ok::<_, Message>(Conflicts {
                interval: (from, to),
                first,
                others: over.count(),
            })
        },
    );
    let conflict = computed(move || {
        let found = conflicts.get()?;
        if interval.get() != Some(found.interval) {
            return None;
        }
        let first = found.first?;
        Some(if found.others == 0 {
            nsh_core::t!(
                "calendar.conflict",
                name = &first.summary,
                time = model::hours(&first)
            )
        } else {
            nsh_core::t!(
                "calendar.conflict_more",
                name = &first.summary,
                time = model::hours(&first),
                count = found.others
            )
        })
    });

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
                ui::danger_menu_item(None, tr("calendar.delete_occurrence"), move || one(true))
                    .disabled(locked),
            )
            .child(
                ui::danger_menu_item(None, tr("calendar.delete_series"), move || all(false))
                    .disabled(locked),
            )
            .into_element()
        } else {
            let delete = delete.clone();
            ui::button(Variant::Danger, tr("calendar.delete"))
                .disabled(locked)
                .on_press(move || delete(false))
                .into_element()
        }
    });
    let kept_reminder =
        occurrence_base.reminder == Reminder::Kept || series_base.reminder == Reminder::Kept;
    let kept_repeat = series_base.repeat == Repeat::Kept;
    let content = ui::dialog_body()
        .gap_4()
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
                move |next| {
                    all_day.set(next);
                    edited();
                },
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
            move || conflict.with(Option::is_some),
            move || ui::caution(move || conflict.get().unwrap_or_default()),
        ))
        .child(
            ui::text_field("mail.reader.invitation.location", location)
                .placeholder("calendar.field.location_placeholder")
                .optional()
                .disabled(locked)
                .on_edit(edited),
        )
        .child(calendar_select(planner, calendar, move || {
            locked() || scope.get() == Scope::Occurrence
        }))
        .child(when(
            move || scope.get() == Scope::Series,
            move || {
                select(
                    "calendar.field.repeat",
                    REPEATS
                        .into_iter()
                        .chain(kept_repeat.then_some((Repeat::Kept, "calendar.repeat.custom")))
                        .collect(),
                    repeat,
                    locked,
                )
            },
        ))
        .child(select(
            "calendar.field.reminder",
            REMINDERS
                .into_iter()
                .chain(kept_reminder.then_some((Reminder::Kept, "calendar.reminder.custom")))
                .collect(),
            reminder,
            locked,
        ))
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
                        ui::button(Variant::Ghost, tr("common.cancel"))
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
    framed(heading, request_close, content, footer)
}

/// The dialog around a scrolling body.
fn framed(
    title: impl Fn() -> String + Copy + 'static,
    on_close: impl Fn() + Clone + 'static,
    content: impl IntoElement,
    footer: impl IntoElement,
) -> impl IntoElement {
    ui::modal(
        title,
        EDITOR_WIDTH,
        ModalPlacement::Adaptive,
        on_close.clone(),
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
            )
            .child(ui::dialog_header(title, on_close))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(content),
            )
            .child(footer),
    )
}

/// A labelled menu of choices; its button says the label and the choice.
fn select<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: Vec<(T, &'static str)>,
    value: Signal<T>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let named = options.clone();
    let shown = computed(move || {
        let current = value.get();
        named
            .iter()
            .find(|(option, _)| *option == current)
            .map(|(_, key)| nsh_core::t!(*key))
            .unwrap_or_default()
    });
    let items = options.into_iter().map(move |(option, key)| {
        ui::check_menu_item(
            tr(key),
            move || value.get() == option,
            move || value.set(option),
        )
    });
    choice_field(label, move || shown.get(), disabled, items.collect())
}

fn calendar_select(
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
    choice_field("calendar.field.calendar", shown, disabled, items.collect())
}

fn choice_field(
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
            ui::trailing_menu(ui::menu_button(ButtonSize::Md, shown, move || {
                nsh_core::t!(
                    "calendar.field_value",
                    field = nsh_core::t!(label),
                    value = shown()
                )
            }))
            .children(items.into_iter().map(move |item| item.disabled(disabled))),
        )
}

fn person(participant: &Participant) -> String {
    match participant
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{name} <{}>", participant.address),
        None => participant.address.clone(),
    }
}

fn status_key(status: ParticipationStatus) -> &'static str {
    match status {
        ParticipationStatus::NeedsAction => "calendar.status.pending",
        ParticipationStatus::Accepted => "mail.reader.invitation.accepted",
        ParticipationStatus::Declined => "mail.reader.invitation.declined",
        ParticipationStatus::Tentative => "mail.reader.invitation.tentatively_accepted",
        ParticipationStatus::Delegated => "calendar.status.delegated",
    }
}

fn fact(label: &'static str, value: String) -> impl IntoElement {
    view()
        .gap_1()
        .child(ui::caption(tr(label)))
        .child(ui::note(value))
}

/// An event that follows mail: what it says, and the answers its message
/// takes.
fn details(
    store: Store,
    planner: Planner,
    event: &CalendarEvent,
    occurrence: &CalendarOccurrence,
) -> impl IntoElement {
    let owner = Owner::current();
    let close = move || planner.editor.set(None);
    let days = model::span_days(occurrence.start, occurrence.end, occurrence.all_day);
    let when_text = match days {
        Some((first, last)) if first == last => {
            format!("{} · {}", model::day_title(first), model::hours(occurrence))
        }
        Some((first, last)) if occurrence.all_day => nsh_core::t!(
            "calendar.range",
            start = model::day_title(first),
            end = model::day_title(last)
        ),
        Some(_) => nsh_core::t!(
            "calendar.range",
            start = ui::message_date(occurrence.start).unwrap_or_default(),
            end = ui::message_date(occurrence.end).unwrap_or_default()
        ),
        None => String::new(),
    };
    let own_address = planner
        .calendar(event.calendar)
        .and_then(|calendar| calendar.account)
        .and_then(|id| {
            store
                .accounts()
                .into_iter()
                .find(|account| account.id == id)
        })
        .map(|account| account.address.to_string());
    let answered = signal(own_address.and_then(|own| {
        event
            .attendees
            .iter()
            .find(|attendee| attendee.address.trim().eq_ignore_ascii_case(&own))
            .map(|attendee| attendee.status)
    }));
    let sending = signal(false);
    let failure = signal(None::<Message>);
    let answers = event.message.map(|message| {
        let respond = move |response: InvitationResponse| {
            batch(|| {
                failure.set(None);
                sending.set(true);
            });
            store.run_operation(async move {
                let sent = store.respond_to_invitation(message, response).await;
                if !owner.is_live() {
                    if let Err(error) = sent {
                        store.report("mail.reader.invitation.reply_failed", error);
                    }
                    return;
                }
                batch(|| {
                    sending.set(false);
                    match sent {
                        Ok(()) => answered.set(Some(response.into())),
                        Err(error) => failure.set(Some(error)),
                    }
                });
            });
        };
        view().flex_row().flex_wrap().gap_2().children(
            [
                (
                    InvitationResponse::Accepted,
                    "mail.reader.invitation.accept",
                ),
                (
                    InvitationResponse::Tentative,
                    "mail.reader.invitation.tentative",
                ),
                (
                    InvitationResponse::Declined,
                    "mail.reader.invitation.decline",
                ),
            ]
            .into_iter()
            .map(move |(response, key)| {
                ui::button(Variant::Outline, tr(key))
                    .disabled(move || sending.get() || answered.get() == Some(response.into()))
                    .on_press(move || respond(response))
            }),
        )
    });
    let attendees = (!event.attendees.is_empty()).then(|| {
        view()
            .gap_1()
            .child(ui::caption(tr("calendar.field.attendees")))
            .children(event.attendees.iter().map(|attendee| {
                let (name, status) = (person(attendee), status_key(attendee.status));
                ui::note(move || {
                    nsh_core::t!(
                        "calendar.field_value",
                        field = &name,
                        value = nsh_core::t!(status)
                    )
                })
            }))
    });
    let summary: SharedString = occurrence.summary.clone().into();
    let content = ui::dialog_body()
        .gap_4()
        .child(
            text(summary)
                .role(AccessibilityRole::Header)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(fact("calendar.field.time", when_text))
        .child(
            occurrence
                .location
                .clone()
                .map(|place| fact("mail.reader.invitation.location", place)),
        )
        .child(
            occurrence
                .organizer
                .as_ref()
                .map(|organizer| fact("mail.reader.invitation.organizer", person(organizer))),
        )
        .child(attendees)
        .child(
            occurrence
                .description
                .clone()
                .map(|text| fact("calendar.field.description", text)),
        );
    let footer = ui::dialog_footer(
        view()
            .flex_1()
            .gap_2()
            .child(when(
                move || failure.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        failure.with(|error| error.as_ref().map_or_else(String::new, Message::text))
                    })
                },
            ))
            .child(ui::note(move || {
                if sending.get() {
                    nsh_core::t!("mail.reader.invitation.replying")
                } else {
                    answered.get().map_or_else(
                        || nsh_core::t!("calendar.read_only"),
                        |status| nsh_core::t!(status_key(status)),
                    )
                }
            }))
            .child(answers),
    );
    framed(tr("mail.reader.invitation.event"), close, content, footer)
}
