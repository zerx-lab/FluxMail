//! The picker edits local instants and an inclusive last day. Only the
//! calendar part uses a floating date with an exclusive end.

use fluxmail_proto::{EventTime, EventZone, NewInvitation};
use jiff::{Timestamp, civil::Date, tz::TimeZone};

use super::ui;

fn date(at: i64, zone: TimeZone) -> Option<Date> {
    Some(
        Timestamp::from_second(at)
            .ok()?
            .to_zoned_datetime(zone)
            .date(),
    )
}

fn at_hour(day: Date, hour: i8, zone: TimeZone) -> Option<i64> {
    let at = day.at(hour, 0, 0, 0).to_zoned_datetime(zone).ok()?;
    // Some zones have skipped a civil day.
    (at.date() == day).then(|| at.timestamp().as_second())
}

pub(super) fn local_midnight(written: i64, zone: TimeZone) -> Option<i64> {
    at_hour(date(written, TimeZone::UTC)?, 0, zone)
}

pub(super) fn suggested() -> Option<i64> {
    let now = ui::now(ui::local_zone())?;
    // Keep at least 30 minutes to finish writing, including near midnight.
    let elapsed = i64::from(now.minute()) * 60 + i64::from(now.second());
    now.timestamp()
        .as_second()
        .checked_add(if elapsed > 1800 { 7200 } else { 3600 } - elapsed)
}

pub(super) fn event_times(
    start: i64,
    end: i64,
    all_day: bool,
    here: TimeZone,
) -> Option<(EventTime, EventTime)> {
    let (start, end, zone) = if all_day {
        let first = date(start, here.clone())?;
        let last = date(end, here)?;
        (
            at_hour(first, 0, TimeZone::UTC)?,
            at_hour(last.tomorrow().ok()?, 0, TimeZone::UTC)?,
            EventZone::Floating,
        )
    } else {
        (start, end, EventZone::Utc)
    };
    let time = |seconds| EventTime {
        seconds,
        zone: zone.clone(),
        all_day,
    };
    (start < end).then(|| (time(start), time(end)))
}

pub(super) fn picks(invite: &NewInvitation, here: TimeZone) -> Option<(i64, i64)> {
    let start = &invite.start;
    let end = invite.end.as_ref()?;
    if start.all_day != end.all_day || end.seconds <= start.seconds {
        return None;
    }
    let valid = |at: &EventTime| {
        date(at.seconds, TimeZone::UTC).is_some_and(|d| d.year() >= 0)
            && if at.all_day {
                matches!(at.zone, EventZone::Floating | EventZone::Utc)
                    && at.seconds.rem_euclid(86_400) == 0
            } else {
                at.zone == EventZone::Utc
            }
    };
    if !valid(start) || !valid(end) {
        return None;
    }
    if !start.all_day {
        return Some((start.seconds, end.seconds));
    }
    let first = date(start.seconds, TimeZone::UTC)?;
    let last = date(end.seconds.checked_sub(1)?, TimeZone::UTC)?;
    Some((at_hour(first, 9, here.clone())?, at_hour(last, 10, here)?))
}

/// A date-only invitation can still be sent on the day in question.
pub(super) fn in_time(invite: &NewInvitation, send_at: i64, here: TimeZone) -> bool {
    if !invite.start.all_day {
        return send_at < invite.start.seconds;
    }
    date(send_at, here)
        .zip(date(invite.start.seconds, TimeZone::UTC))
        .is_some_and(|(send, first)| send <= first)
}

pub(super) fn zone() -> String {
    let zone = ui::local_zone();
    if let Some(name) = zone.iana_name() {
        return name.to_owned();
    }
    ui::calendar_zone(&zone).map_or_else(
        || nsh_core::t!("office.meeting.local"),
        |offset| nsh_core::t!("calendar.zone.fixed", offset = offset),
    )
}

pub(super) fn preview(invite: &NewInvitation) -> String {
    let Some((start, end)) = picks(invite, ui::local_zone()) else {
        return nsh_core::t!("office.meeting.invalid");
    };
    let first = ui::full_date(start);
    let last = ui::full_date(end);
    if invite.start.all_day {
        let days = if first == last {
            first
        } else {
            format!("{first} – {last}")
        };
        return format!("{days} · {}", nsh_core::t!("calendar.all_day"));
    }
    let (from, until) = ui::clock_change_times(start, end)
        .unwrap_or_else(|| (ui::day_time(start), ui::day_time(end)));
    let until = if first == last {
        until
    } else {
        format!("{last} {until}")
    };
    let range = nsh_core::t!("calendar.range", start = from, end = until);
    format!("{first} {range} · {}", zone())
}
