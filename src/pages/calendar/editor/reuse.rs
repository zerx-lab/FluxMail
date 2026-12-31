//! Copy a single displayed occurrence into a fresh local draft. Never
//! transplant an invitation's participants, mail link, UID or repeat rule.

use super::{Edit, Planner, When, model};
use crate::{store::Message, ui};
use fluxmail_proto::{CalendarKind, CalendarOccurrence};
use jiff::{Timestamp, tz::TimeZone};
use nsh_core::prelude::untracked;

pub(in crate::pages::calendar) fn open(planner: Planner, event: &CalendarOccurrence) {
    let when = ui::now_seconds().and_then(|now| following(When::of(event), now, ui::local_zone()));
    let Some(when) = when else {
        planner.store.report(
            "calendar.open_failed",
            Message::Label("calendar.reuse.range"),
        );
        return;
    };
    let calendar = untracked(|| planner.calendar(event.calendar))
        .filter(|c| c.kind == CalendarKind::Local && c.enabled && !c.read_only)
        .map(|c| c.id)
        .or_else(|| planner.usual_calendar());
    planner.edit(Edit::Reuse {
        when,
        calendar,
        title: event.summary.clone(),
        location: event.location.clone().unwrap_or_default(),
        description: event.description.clone().unwrap_or_default(),
        transparent: event.transparent,
        reminders: event.reminders.clone(),
    });
}

/// Offer the same local start on a later day, after the source has ended
/// and no earlier than now. Whole days are dates, regardless of time zone.
fn following(original: When, now: i64, zone: TimeZone) -> Option<When> {
    let length = original.end.checked_sub(original.start)?;
    if length <= 0 {
        return None;
    }
    let start = if original.all_day {
        let until = model::date_in(original.end, TimeZone::UTC)?;
        let today = model::date_in(now, zone)?;
        model::utc_midnight(until.max(today))?
    } else {
        let source = Timestamp::from_second(original.start)
            .ok()?
            .to_zoned_datetime(zone.clone());
        let earliest = original.end.max(now);
        let first = model::date_in(earliest, zone.clone())?.max(source.date().tomorrow().ok()?);
        // A missing local time moves forward through the gap. On a repeated
        // hour, use the later instant so the end cannot read before the start.
        let at = |date: jiff::civil::Date| {
            zone.to_ambiguous_timestamp(date.to_datetime(source.time()))
                .later()
                .ok()
                .map(|stamp| stamp.as_second())
        };
        let candidate = at(first)?;
        if candidate < earliest {
            at(first.tomorrow().ok()?)?
        } else {
            candidate
        }
    };
    let end = start.checked_add(length)?;
    Timestamp::from_second(end).ok()?;
    Some(When {
        start,
        end,
        ..original
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instant(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn reuse_event_keeps_elapsed_time_through_a_clock_gap_and_fold() {
        let zone = TimeZone::get("America/New_York").unwrap();
        for (old, expected) in [
            // Local 02:30 on March 9 moves to 03:30 on March 10.
            ("2030-03-09T07:30:00Z", "2030-03-10T07:30:00Z"),
            // Local 01:30 on November 2 moves to the second 01:30.
            ("2030-11-02T05:30:00Z", "2030-11-03T06:30:00Z"),
        ] {
            let start = instant(old);
            let when = When {
                start,
                end: start + 3600,
                all_day: false,
            };
            let next = following(when, start - 3600, zone.clone()).unwrap();
            assert_eq!(next.start, instant(expected));
            assert_eq!(next.end, next.start + 3600);
        }
    }

    #[test]
    fn reuse_event_starts_after_the_original_and_never_in_the_past() {
        let start = instant("2030-01-01T23:00:00Z");
        let original = When {
            start,
            end: start + 7200,
            all_day: false,
        };
        for (now, expected) in [
            ("2030-01-01T10:00:00Z", "2030-01-02T23:00:00Z"),
            ("2030-02-01T22:59:00Z", "2030-02-01T23:00:00Z"),
            ("2030-02-01T23:01:00Z", "2030-02-02T23:00:00Z"),
        ] {
            let next = following(original, instant(now), TimeZone::UTC).unwrap();
            assert_eq!(next.start, instant(expected));
            assert_eq!(next.end, next.start + 7200);
        }
    }
}
