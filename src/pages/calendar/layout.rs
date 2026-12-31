//! Where events go: side by side in a day's hours, and in lanes across a
//! row of days (a week of the month, the whole-day band over the hours).

use std::{cmp::Reverse, rc::Rc};

use jiff::civil::Date;

use super::model::{self, Entry, Schedule};
use crate::ui;

/// A timed event where one day's hour grid shows it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Placed {
    pub(super) entry: Rc<Entry>,
    pub(super) slot: ui::TimeSlot,
}

/// The timed events of `date`, cut at its midnights, those that overlap
/// side by side.
pub(super) fn place(date: Date, entries: &[Rc<Entry>]) -> Vec<Placed> {
    let mut held: Vec<_> = entries
        .iter()
        .filter(|entry| !entry.banner())
        .filter_map(|entry| Some((model::drawn(entry.when().minutes(date)?), entry)))
        .collect();
    held.sort_by_key(|((start, end), entry)| (*start, Reverse(*end), entry.key()));
    let spans: Vec<_> = held.iter().map(|(span, _)| *span).collect();
    held.into_iter()
        .zip(lanes(&spans))
        .map(|((_, entry), slot)| Placed {
            entry: Rc::clone(entry),
            slot,
        })
        .collect()
}

/// The slot of each span. `spans` go by start; those that overlap directly
/// or through others share their lanes, and each grows over the lanes after
/// its own that are free as long as it lasts.
fn lanes(spans: &[(u16, u16)]) -> Vec<ui::TimeSlot> {
    let mut placed: Vec<ui::TimeSlot> = Vec::with_capacity(spans.len());
    let mut ends: Vec<u16> = Vec::new();
    let mut group = 0;
    let mut group_end = 0;
    for &(start, end) in spans {
        if start >= group_end {
            grow(placed.get_mut(group..).unwrap_or_default(), ends.len());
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
        placed.push(ui::TimeSlot {
            start,
            end,
            lane: u16::try_from(lane).unwrap_or(u16::MAX),
            width: 1,
            lanes: 1,
        });
    }
    grow(placed.get_mut(group..).unwrap_or_default(), ends.len());
    placed
}

/// Gives the slots of one group its `count` lanes, and each the free ones
/// after its own.
fn grow(group: &mut [ui::TimeSlot], count: usize) {
    let count = u16::try_from(count).unwrap_or(u16::MAX);
    let taken = group.to_vec();
    for slot in group {
        slot.lanes = count;
        let next = taken
            .iter()
            .filter(|other| {
                other.lane > slot.lane && other.start < slot.end && slot.start < other.end
            })
            .map(|other| other.lane)
            .min()
            .unwrap_or(count);
        slot.width = next - slot.lane;
    }
}

/// An event's line across a row of days.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bar {
    pub(super) entry: Rc<Entry>,
    pub(super) place: ui::BarPlace,
}

impl Bar {
    fn covers(&self, day: usize) -> bool {
        let day = u16::try_from(day).unwrap_or(u16::MAX);
        let first = self.place.column;
        first <= day && day < first + self.place.columns
    }
}

/// The lines of the events on `days`, a row of days in order (a week
/// without its weekend has a gap): those of several or whole days first,
/// longest on top, then by their start, each in the highest lane free on
/// all its days. `keep` says which events have a line here.
pub(super) fn bars(days: &[Date], schedule: &Schedule, keep: impl Fn(&Entry) -> bool) -> Vec<Bar> {
    let mut lines: Vec<(Rc<Entry>, u16, u16)> = Vec::new();
    for (column, date) in days.iter().enumerate() {
        for entry in schedule.lines(*date).filter(|entry| keep(entry)) {
            // Its line is made on the first of its days that shows.
            if lines.iter().any(|(held, ..)| Rc::ptr_eq(held, entry)) {
                continue;
            }
            let last = entry.last_line();
            let columns = days
                .iter()
                .skip(column)
                .take_while(|date| **date <= last)
                .count();
            if let (Ok(column), Ok(columns)) = (u16::try_from(column), u16::try_from(columns)) {
                lines.push((Rc::clone(entry), column, columns));
            }
        }
    }
    lines.sort_by_key(|(entry, column, columns)| {
        (
            !entry.banner(),
            *column,
            Reverse(*columns),
            entry.event.start,
            entry.key(),
        )
    });
    let mut taken: Vec<Vec<bool>> = Vec::new();
    lines
        .into_iter()
        .map(|(entry, column, columns)| {
            let span = usize::from(column)..usize::from(column + columns);
            let free = |lane: &Vec<bool>| {
                lane.get(span.clone())
                    .is_some_and(|days| days.iter().all(|taken| !taken))
            };
            let lane = taken.iter().position(free).unwrap_or(taken.len());
            if lane == taken.len() {
                taken.push(vec![false; days.len()]);
            }
            if let Some(days) = taken.get_mut(lane).and_then(|lane| lane.get_mut(span)) {
                days.fill(true);
            }
            let before = days.first().is_some_and(|first| entry.first < *first);
            let after = days.last().is_some_and(|last| *last < entry.last_line());
            Bar {
                entry,
                place: ui::BarPlace {
                    column,
                    columns,
                    lane: u16::try_from(lane).unwrap_or(u16::MAX),
                    before,
                    after,
                },
            }
        })
        .collect()
}

/// How many lanes `bars` take.
pub(super) fn lane_count(bars: &[Bar]) -> u16 {
    bars.iter().map(|bar| bar.place.lane + 1).max().unwrap_or(0)
}

/// The bars that have room in `room` lanes, and how many each of the row's
/// `days` leaves out. A day that leaves some out says so in its last lane,
/// so nothing else is drawn there.
pub(super) fn fit(bars: Vec<Bar>, days: usize, room: u16) -> (Vec<Bar>, Vec<usize>) {
    let last = room.saturating_sub(1);
    let crowded: Vec<bool> = (0..days)
        .map(|day| {
            bars.iter()
                .any(|bar| bar.place.lane > last && bar.covers(day))
        })
        .collect();
    let fits = |bar: &Bar| {
        bar.place.lane < last
            || bar.place.lane == last
                && crowded
                    .iter()
                    .enumerate()
                    .all(|(day, crowded)| !crowded || !bar.covers(day))
    };
    let (shown, hidden): (Vec<Bar>, Vec<Bar>) = bars.into_iter().partition(fits);
    let left = (0..days)
        .map(|day| hidden.iter().filter(|bar| bar.covers(day)).count())
        .collect();
    (shown, left)
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{CalendarEventId, CalendarId, CalendarOccurrence, EventStatus};

    use super::*;

    /// Lane, width and lanes of each span.
    fn shares(spans: &[(u16, u16)]) -> Vec<(u16, u16, u16)> {
        lanes(spans)
            .iter()
            .map(|slot| (slot.lane, slot.width, slot.lanes))
            .collect()
    }

    #[test]
    fn spans_that_only_touch_keep_the_full_width() {
        assert_eq!(shares(&[(540, 600), (600, 660)]), [(0, 1, 1), (0, 1, 1)]);
    }

    #[test]
    fn a_chain_of_overlaps_shares_its_lanes_and_reuses_a_free_one() {
        // The third overlaps only the second, so it takes the first's lane;
        // the last stands alone.
        assert_eq!(
            shares(&[(540, 600), (570, 690), (600, 660), (700, 760)]),
            [(0, 1, 2), (1, 1, 2), (0, 1, 2), (0, 1, 1)]
        );
    }

    #[test]
    fn a_span_grows_over_the_lanes_free_beside_it() {
        // Three start together; once the third is over, the fourth has its
        // lane and the second's. The first is beside them all day.
        assert_eq!(
            shares(&[(540, 720), (540, 600), (540, 570), (600, 660)]),
            [(0, 1, 3), (1, 1, 3), (2, 1, 3), (1, 2, 3)]
        );
    }

    #[test]
    fn no_spans_take_no_lanes() {
        assert!(lanes(&[]).is_empty());
    }

    fn day(day: i8) -> Date {
        Date::constant(2030, 1, day)
    }

    /// An event of the whole days `first` to `last` of January 2030, or on
    /// its first at an hour.
    fn entry(id: i64, first: i8, last: i8, hour: Option<i64>) -> Rc<Entry> {
        let event = CalendarOccurrence {
            transparent: false,
            event: CalendarEventId::new(id),
            calendar: CalendarId::new(1),
            uid: id.to_string(),
            summary: id.to_string(),
            description: None,
            location: None,
            start: hour.unwrap_or_default(),
            end: hour.unwrap_or_default() + 1,
            all_day: hour.is_none(),
            recurring: false,
            instance: 0,
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            message: None,
            reminders: Vec::new(),
        };
        Rc::new(Entry {
            event: Rc::new(event),
            first: day(first),
            last: day(last),
        })
    }

    fn bar(entry: Rc<Entry>, column: u16, columns: u16, lane: u16) -> Bar {
        Bar {
            entry,
            place: ui::BarPlace {
                column,
                columns,
                lane,
                before: false,
                after: false,
            },
        }
    }

    #[test]
    fn a_day_with_as_many_lines_as_lanes_hides_none() {
        let bars = vec![
            bar(entry(1, 7, 7, Some(1)), 0, 1, 0),
            bar(entry(2, 7, 7, Some(2)), 0, 1, 1),
        ];
        let (shown, left) = fit(bars, 7, 2);
        assert_eq!(shown.len(), 2);
        assert_eq!(left, [0; 7]);
    }

    #[test]
    fn one_line_too_many_gives_the_last_lane_to_the_count() {
        let bars = (0..3)
            .map(|lane| bar(entry(i64::from(lane), 7, 7, Some(1)), 0, 1, lane))
            .collect();
        let (shown, left) = fit(bars, 7, 2);
        assert_eq!(shown.len(), 1);
        assert_eq!(left, [2, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_long_line_in_the_last_lane_gives_way_on_all_its_days() {
        // Monday is crowded; the line below it runs to Wednesday, so every
        // one of those days counts it.
        let bars = vec![
            bar(entry(1, 7, 7, Some(1)), 0, 1, 0),
            bar(entry(2, 7, 9, None), 0, 3, 1),
            bar(entry(3, 7, 7, Some(3)), 0, 1, 2),
        ];
        let (shown, left) = fit(bars, 7, 2);
        assert_eq!(shown.len(), 1);
        assert_eq!(left, [2, 1, 1, 0, 0, 0, 0]);
    }
}
