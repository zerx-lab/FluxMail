//! The local day as a signal, so that texts that depend on it ("Yesterday",
//! "This week") follow midnight while nothing else changes.

use std::time::Duration;

use jiff::{ZonedDateTime, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

use super::date::{self, local_zone, now};

#[derive(Clone, Copy)]
struct Today(Signal<Option<Date>>);

/// Keeps the local day current for as long as the current owner lives.
/// Called once, at the app's root.
pub(crate) fn provide_today() {
    let today = signal(None);
    effect(move || {
        // Timers do not count the time a device slept or the app was
        // suspended: look at the clock again after either.
        let _awake = (lifecycle(), wake_count());
        let zone = local_zone();
        spawn(async move {
            while let Some(present) = now(zone.clone()) {
                today.set(Some(present.date()));
                let Some(rest) = rest_of_day(&present, zone.clone()) else {
                    return;
                };
                timer(rest).await;
            }
        });
    });
    provide_context(Today(today));
}

/// How long the day of `present` still lasts, up to a second more: never
/// zero, so waiting for it always moves on.
fn rest_of_day(present: &ZonedDateTime, zone: TimeZone) -> Option<Duration> {
    let midnight = present
        .date()
        .tomorrow()
        .ok()?
        .at(0, 0, 0, 0)
        .to_zoned_datetime(zone)
        .ok()?;
    let seconds = midnight
        .timestamp()
        .as_second()
        .checked_sub(present.timestamp().as_second())?;
    u64::try_from(seconds)
        .ok()
        .map(|seconds| Duration::from_secs(seconds.max(1)))
}

/// Runs what reads it again when the local day changes.
fn track() {
    if let Some(Today(today)) = use_context::<Today>() {
        today.get();
    }
}

/// The present system date. A time zone change can cross midnight
/// before the app's shared day signal has updated, so read the clock
/// in the current zone each time the tracked calculation runs.
pub(crate) fn local_today() -> Option<Date> {
    track();
    now(local_zone()).map(|at| at.date())
}

/// [`date::list_date`], tracked: it turns to "Yesterday" at midnight.
pub(crate) fn list_date(seconds: i64) -> SharedString {
    track();
    date::list_date(seconds)
}

/// [`date::date_group`], tracked as [`list_date`] is.
pub(crate) fn date_group(seconds: i64) -> Option<&'static str> {
    track();
    date::date_group(seconds)
}
