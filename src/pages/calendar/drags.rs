//! What the pointer holds in the calendar, and where letting go puts it: an
//! event moved to another day or hour, one of its ends, or free room that
//! becomes a new event.

use std::rc::Rc;

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::model::{self, DAY_MINUTES, Entry, Key, LEAST_LENGTH, When};
use crate::ui;

/// The steps a drag over the hours takes, in minutes.
const STEP: u16 = 15;

/// What a press took hold of. A drag may follow; a press that does not move
/// leaves it unused.
#[derive(Clone, PartialEq)]
pub(super) enum Hold {
    /// An event, on `day`; `grab` is how much of a day the pointer is after
    /// its start.
    Event {
        entry: Rc<Entry>,
        day: Date,
        grab: f32,
    },
    /// The start or the end of an event.
    Start(Rc<Entry>),
    End(Rc<Entry>),
    /// Free room of a day, from a minute of it or the whole of it.
    Room {
        day: Date,
        minute: Option<u16>,
    },
}

impl Hold {
    pub(super) fn entry(&self) -> Option<&Rc<Entry>> {
        match self {
            Self::Event { entry, .. } | Self::Start(entry) | Self::End(entry) => Some(entry),
            Self::Room { .. } => None,
        }
    }

    /// Whether free room let go at `when` got no further than a press that
    /// slid: its one day, or the least of its hours.
    pub(super) fn slid(&self, when: When) -> bool {
        match self {
            Self::Room { minute: None, .. } => {
                when.days().is_some_and(|(first, last)| first == last)
            }
            Self::Room { .. } => {
                when.end.saturating_sub(when.start) <= i64::from(LEAST_LENGTH) * 60
            }
            Self::Event { .. } | Self::Start(_) | Self::End(_) => false,
        }
    }

    /// Where it goes over `date` as a whole, in a month, the band of whole
    /// days or the small month.
    fn over_day(&self, date: Date) -> Option<When> {
        match self {
            Self::Event { entry, day, .. } => {
                entry.when().moved_days(model::days_between(*day, date))
            }
            Self::Start(_) | Self::End(_) => None,
            Self::Room { day, .. } => When::whole_days((*day).min(date), (*day).max(date)),
        }
    }

    /// Where it goes over the band of whole days: hours become a day.
    fn over_band(&self, date: Date) -> Option<When> {
        match self {
            Self::Event { entry, .. } if !entry.banner() => entry.when().moved_into_days(date),
            _ => self.over_day(date),
        }
    }

    /// Where it goes at `share` of the hours of `date`.
    fn over_hours(&self, date: Date, share: f32) -> Option<When> {
        match self {
            Self::Event { entry, grab, .. } => {
                if entry.when().all_day {
                    return entry
                        .when()
                        .moved_into_hours(date, ui::step_at(share, 2 * STEP));
                }
                let start = share - grab;
                let (date, start) = if start < 0.0 {
                    (model::add_days(date, -1), start + 1.0)
                } else {
                    (date, start)
                };
                entry
                    .when()
                    .moved_into_hours(date, ui::step_near(start, STEP))
            }
            Self::Start(entry) => {
                let when = entry.when();
                let start = model::at_minute(date, ui::step_near(share, STEP))?;
                let latest = when.end.saturating_sub(i64::from(LEAST_LENGTH) * 60);
                Some(When {
                    start: start.min(latest),
                    ..when
                })
            }
            Self::End(entry) => {
                let when = entry.when();
                let end = model::at_minute(date, ui::step_near(share, STEP))?;
                let earliest = when.start.saturating_add(i64::from(LEAST_LENGTH) * 60);
                Some(When {
                    end: end.max(earliest),
                    ..when
                })
            }
            Self::Room {
                day,
                minute: Some(from),
            } => {
                let to = ui::step_near(share, STEP);
                let (start, end) = ((*from).min(to), (*from).max(to));
                let end = end.max(start + LEAST_LENGTH).min(DAY_MINUTES);
                When::hours(*day, start.min(end - LEAST_LENGTH), end)
            }
            Self::Room { minute: None, .. } => None,
        }
    }
}

/// Where what is held would go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Landing {
    pub(super) when: When,
    /// Over the hours, which show it as a block of its own.
    pub(super) hours: bool,
    /// Let go there: it stays until the calendar shows the event at its new
    /// place.
    settling: bool,
}

/// The drags of the calendar: at most one at a time.
#[derive(Clone, Copy)]
pub(super) struct Drags {
    hold: Signal<Option<Hold>>,
    landing: Signal<Option<Landing>>,
}

impl Drags {
    pub(super) fn new() -> Self {
        Self {
            hold: signal(None),
            landing: signal(None),
        }
    }

    /// Nothing is held any more: another tab came to the front, or a press
    /// begins, until what it is on says so. What takes a press and is not
    /// dragged itself (an invitation, a day's number) lies in a day that is.
    pub(super) fn clear(self) {
        batch(|| {
            if self.hold.with_untracked(Option::is_some) {
                self.hold.set(None);
            }
            if self.landing.with_untracked(Option::is_some) {
                self.landing.set(None);
            }
        });
    }

    pub(super) fn take(self, hold: Hold) {
        self.hold.set(Some(hold));
    }

    /// Whether the event `key` is held and moving (tracked): it leaves its
    /// place.
    pub(super) fn lifts(self, key: Key) -> bool {
        self.landing.with(Option::is_some)
            && self.hold.with(|hold| {
                hold.as_ref()
                    .and_then(Hold::entry)
                    .is_some_and(|entry| entry.key() == key)
            })
    }

    /// Whether the event `key` follows the pointer on a chip (tracked): over
    /// the hours its block says more.
    pub(super) fn carries(self, key: Key) -> bool {
        self.hold
            .with(|hold| matches!(hold, Some(Hold::Event { entry, .. }) if entry.key() == key))
            && self
                .landing
                .with(|landing| landing.is_none_or(|landing| !landing.hours))
    }

    /// The event that is held, if it is one (tracked).
    pub(super) fn held(self) -> Option<Rc<Entry>> {
        self.hold
            .with(|hold| hold.as_ref().and_then(Hold::entry).cloned())
    }

    /// Where what is held would go (tracked).
    pub(super) fn landing(self) -> Option<Landing> {
        self.landing.get()
    }

    /// Whether what is held would take `date` whole (tracked).
    pub(super) fn covers(self, date: Date) -> bool {
        self.landing.with(|landing| {
            landing
                .filter(|landing| !landing.hours)
                .and_then(|landing| landing.when.days())
                .is_some_and(|(first, last)| first <= date && date <= last)
        })
    }

    fn over(self, hours: bool, when: impl FnOnce(&Hold) -> Option<When>) {
        let next = self
            .hold
            .with_untracked(|hold| hold.as_ref().and_then(when))
            .map(|when| Landing {
                when,
                hours,
                settling: false,
            });
        if self.landing.get_untracked() != next {
            self.landing.set(next);
        }
    }

    pub(super) fn over_day(self, date: Option<Date>) {
        self.over(false, |hold| hold.over_day(date?));
    }

    /// Over a day of the small month, where events go and nothing is made.
    pub(super) fn over_far_day(self, date: Option<Date>) {
        self.over(false, |hold| {
            hold.entry()?;
            hold.over_day(date?)
        });
    }

    pub(super) fn over_band(self, date: Option<Date>) {
        self.over(false, |hold| hold.over_band(date?));
    }

    pub(super) fn over_hours(self, at: Option<(Date, f32)>) {
        self.over(true, |hold| {
            let (date, share) = at?;
            hold.over_hours(date, share)
        });
    }

    /// It was let go: what was held and where it goes, which stays shown
    /// until [`Self::settle`]. `None` where nothing takes it.
    pub(super) fn drop(self) -> Option<(Hold, When)> {
        let landing = self.landing.get_untracked()?;
        let hold = self.hold.get_untracked()?;
        self.landing.set(Some(Landing {
            settling: true,
            ..landing
        }));
        Some((hold, landing.when))
    }

    /// Clears the place an event was let go at: it is there now, or never
    /// will be.
    pub(super) fn settle(self) {
        if self
            .landing
            .with_untracked(|landing| landing.is_some_and(|landing| landing.settling))
        {
            self.landing.set(None);
        }
    }
}
