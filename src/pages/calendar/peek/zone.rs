//! The clocks used by an imported event or invitation, alongside local time.

use fluxmail_proto::{CalendarEvent, CalendarOccurrence, EventZone};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

use super::{editor, model};
use crate::ui;

/// Unknown TZIDs must not acquire a made-up offset. Floating events
/// deliberately follow the reader, so there is no other clock to show.
fn clock(zone: &EventZone, at: i64) -> Option<ZonedDateTime> {
    let zone = match zone {
        EventZone::Utc => TimeZone::UTC,
        EventZone::Named(name) => TimeZone::get(name).ok()?,
        EventZone::Floating => return None,
    };
    Some(Timestamp::from_second(at).ok()?.to_zoned_datetime(zone))
}

fn named(at: &ZonedDateTime, time: String) -> Option<String> {
    let zone = at.time_zone().iana_name()?;
    Some(nsh_core::t!(
        "calendar.zone.clock",
        zone = zone,
        time = time
    ))
}

fn stamp(at: &ZonedDateTime, date: bool, offset: bool) -> String {
    let mut time = ui::wall_time(at.time());
    if offset {
        time = nsh_core::t!(
            "calendar.zone.offset",
            time = time,
            offset = at.strftime("%:z").to_string()
        );
    }
    if date {
        time = nsh_core::t!(
            "calendar.zone.date",
            date = model::day_title(at.date()),
            time = time
        );
    }
    time
}

pub(super) fn other_clock(event: &CalendarEvent, item: &CalendarOccurrence) -> Option<String> {
    if event.uid != item.uid || event.calendar != item.calendar || item.all_day {
        return None;
    }
    let changed = event.overrides.iter().find(|change| {
        let id = &change.recurrence_id;
        if id.all_day {
            id.seconds == item.instance
        } else {
            editor::instant(id) == Some(item.instance)
        }
    });
    let moved = changed.and_then(|change| change.start.as_ref());
    let from = moved.unwrap_or(&event.start);
    // With only a new start, the series supplies elapsed duration. Its
    // original end zone does not describe the moved meeting.
    let to = changed
        .and_then(|change| change.end.as_ref())
        .or(moved)
        .unwrap_or(&event.end);
    let from = clock(&from.zone, item.start)?;
    let to = clock(&to.zone, item.end)?;
    let same = from.time_zone() == to.time_zone();
    if same && *from.time_zone() == ui::local_zone() {
        return None;
    }
    // Include both offsets across a clock change, even if the same wall
    // time appears twice. An overnight event names both dates.
    let offsets = from.offset() != to.offset();
    let start = stamp(&from, true, offsets);
    let end = stamp(&to, !same || from.date() != to.date(), offsets);
    if same {
        named(
            &from,
            nsh_core::t!("calendar.range", start = start, end = end),
        )
    } else {
        let start = named(&from, start)?;
        let end = named(&to, end)?;
        Some(nsh_core::t!("calendar.range", start = start, end = end))
    }
}
