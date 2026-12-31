//! Intersect two civil working days. The second calendar is never queried.
use super::{When, choices, model, ui};
use jiff::{
    Timestamp,
    civil::{Date, Time},
    tz::TimeZone,
};
use nsh_core::prelude::*;

#[derive(Clone, Copy, PartialEq)]
enum Days {
    Weekdays,
    SundayToThursday,
    MondayToSaturday,
    All,
}

impl Days {
    fn includes(self, day: Date) -> bool {
        let index = day.weekday().to_monday_zero_offset();
        match self {
            Self::Weekdays => index < 5,
            Self::SundayToThursday => index != 4 && index != 5,
            Self::MondayToSaturday => index < 6,
            Self::All => true,
        }
    }

    fn title(self) -> String {
        nsh_core::t!(match self {
            Self::Weekdays => "calendar.offices.weekdays",
            Self::SundayToThursday => "calendar.offices.sun_thu",
            Self::MondayToSaturday => "calendar.offices.mon_sat",
            Self::All => "calendar.offices.all",
        })
    }
}

#[derive(Clone, Copy)]
struct Entry {
    days: Signal<Days>,
    hours: Signal<String>,
}

impl Entry {
    fn new() -> Self {
        Self {
            days: signal(Days::Weekdays),
            hours: signal("09:00-12:00, 13:00-18:00".to_owned()),
        }
    }

    fn controls(self, local: bool, locked: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
        view()
            .gap_2()
            .child(choices(
                if local {
                    "calendar.offices.here_days"
                } else {
                    "calendar.offices.there_days"
                },
                [
                    Days::Weekdays,
                    Days::SundayToThursday,
                    Days::MondayToSaturday,
                    Days::All,
                ],
                self.days,
                Days::title,
                locked,
            ))
            .child(
                ui::text_field(
                    if local {
                        "calendar.offices.here_time"
                    } else {
                        "calendar.offices.there_time"
                    },
                    self.hours,
                )
                .disabled(locked),
            )
    }

    fn read(self, zone: TimeZone) -> Option<Office> {
        Some(Office {
            zone,
            days: self.days.get(),
            periods: periods(&self.hours.get())?,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Controls {
    pub(super) enabled: Signal<bool>,
    zone: Signal<String>,
    local: Entry,
    remote: Entry,
}

impl Controls {
    pub(super) fn new() -> Self {
        let initial = if ui::local_zone().iana_name() == Some("Europe/London") {
            "Asia/Shanghai"
        } else {
            "Europe/London"
        };
        Self {
            enabled: signal(false),
            zone: signal(initial.to_owned()),
            local: Entry::new(),
            remote: Entry::new(),
        }
    }

    pub(super) fn fields(self, locked: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
        view()
            .gap_2()
            .child(
                ui::switch_row(
                    "calendar.offices.toggle",
                    None,
                    move || self.enabled.get(),
                    move |on| self.enabled.set(on),
                )
                .disabled(locked),
            )
            .child(when(
                move || self.enabled.get(),
                move || {
                    view()
                        .gap_2()
                        .child(ui::note(move || {
                            nsh_core::t!(
                                "calendar.offices.help",
                                zone = model::zone_label(
                                    &ui::local_zone(),
                                    ui::now_seconds().unwrap_or_default()
                                )
                            )
                        }))
                        .child(self.local.controls(true, locked))
                        .child(
                            ui::text_field("calendar.offices.zone", self.zone)
                                .placeholder("calendar.offices.example")
                                .disabled(locked),
                        )
                        .child(self.remote.controls(false, locked))
                },
            ))
    }

    pub(super) fn read(self) -> Result<Option<Pair>, &'static str> {
        if !self.enabled.get() {
            return Ok(None);
        }
        let zone = TimeZone::get(self.zone.get().trim())
            .ok()
            .filter(|zone| zone.iana_name().is_some() && *zone != ui::local_zone())
            .ok_or("calendar.offices.unknown")?;
        Ok(Some(Pair {
            local: self
                .local
                .read(ui::local_zone())
                .ok_or("calendar.offices.local_error")?,
            remote: self
                .remote
                .read(zone)
                .ok_or("calendar.offices.remote_error")?,
        }))
    }
}

fn minute(value: &str) -> Option<u16> {
    let (hour, minute) = value.trim().split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|digit| digit.is_ascii_digit())
    {
        return None;
    }
    let hour: u16 = hour.parse().ok()?;
    let minute: u16 = minute.parse().ok()?;
    (minute < 60 && (hour < 24 || hour == 24 && minute == 0)).then_some(hour * 60 + minute)
}

/// Separate morning and afternoon ranges leave a lunch break. Adjacent
/// ranges are one continuous shift. Split overnights at 24:00 explicitly.
fn periods(value: &str) -> Option<Vec<(u16, u16)>> {
    let mut result: Vec<(u16, u16)> = Vec::new();
    for token in value.split([',', '，']) {
        let (from, to) = token.split_once(['-', '–'])?;
        let (start, end) = (minute(from)?, minute(to)?);
        if start >= end || result.len() >= 8 {
            return None;
        }
        if let Some(last) = result.last_mut() {
            if start < last.1 {
                return None;
            }
            if start == last.1 {
                last.1 = end;
                continue;
            }
        }
        result.push((start, end));
    }
    Some(result)
}

struct Office {
    zone: TimeZone,
    days: Days,
    periods: Vec<(u16, u16)>,
}

impl Office {
    fn at(&self, date: Date, minute: u16) -> Option<i64> {
        let (date, minute) = if minute == 1440 {
            (date.tomorrow().ok()?, 0)
        } else {
            (date, minute)
        };
        let time = Time::new(
            i8::try_from(minute / 60).ok()?,
            i8::try_from(minute % 60).ok()?,
            0,
            0,
        )
        .ok()?;
        // Never silently move a nonexistent boundary or guess which
        // repeated wall time the person meant.
        Some(
            self.zone
                .to_ambiguous_timestamp(date.to_datetime(time))
                .unambiguous()
                .ok()?
                .as_second(),
        )
    }

    fn spans(&self, date: Date) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.periods
            .iter()
            .filter(move |_| self.days.includes(date))
            .filter_map(move |&(start, end)| Some((self.at(date, start)?, self.at(date, end)?)))
    }
}

pub(super) struct Pair {
    local: Office,
    remote: Office,
}

impl Pair {
    pub(super) fn zone(&self) -> TimeZone {
        self.remote.zone.clone()
    }

    /// A search result belongs to the day it starts. A busy interval,
    /// prep time or a previous choice may move a start past midnight.
    pub(super) fn first_on(
        &self,
        date: Date,
        find: impl FnMut((i64, i64)) -> Option<When>,
    ) -> Option<When> {
        self.overlaps(date)
            .into_iter()
            .find_map(find)
            .filter(|when| model::date_in(when.start, self.local.zone.clone()) == Some(date))
    }

    fn overlaps(&self, date: Date) -> Vec<(i64, i64)> {
        let mut periods = self.within(date);
        // Continue only the final shift across local midnight. Resolve the
        // next day independently for both offices, including days off and
        // clock changes. A gap of even one minute ends the shift.
        if let Some((_, end)) = periods.last_mut()
            && self.local.at(date, 1440) == Some(*end)
            && let Ok(next) = date.tomorrow()
            && let Some((start, until)) = self.within(next).first()
            && *start == *end
        {
            *end = *until;
        }
        periods
    }

    fn within(&self, date: Date) -> Vec<(i64, i64)> {
        let mut result = Vec::new();
        for (start, end) in self.local.spans(date) {
            let Some(mut day) = model::date_in(start, self.zone()) else {
                continue;
            };
            let Some(last) = model::date_in(end.saturating_sub(1), self.zone()) else {
                continue;
            };
            while day <= last {
                for (other_start, other_end) in self.remote.spans(day) {
                    let range = (start.max(other_start), end.min(other_end));
                    if range.0 < range.1 {
                        result.push(range);
                    }
                }
                let Ok(next) = day.tomorrow() else {
                    break;
                };
                day = next;
            }
        }
        // A continuous shift may cross midnight in the other office. Join
        // adjacent instants before testing the duration, without bridging a
        // real gap such as a lunch break or the start of a non-working day.
        result.sort_unstable();
        let mut periods: Vec<(i64, i64)> = Vec::new();
        for (start, end) in result {
            if let Some(last) = periods.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
            } else {
                periods.push((start, end));
            }
        }
        periods
    }
}

pub(super) fn time(zone: &TimeZone, when: When) -> Option<String> {
    let clock = |stamp| {
        let date = Timestamp::from_second(stamp)
            .ok()?
            .to_zoned_datetime(zone.clone());
        Some(nsh_core::t!(
            "calendar.zone.date",
            date = model::day_title(date.date()),
            time = nsh_core::t!(
                "calendar.zone.offset",
                time = ui::wall_time(date.time()),
                offset = date.strftime("%:z").to_string()
            )
        ))
    };
    Some(nsh_core::t!(
        "calendar.offices.line",
        zone = model::zone_label(zone, when.start),
        start = clock(when.start)?,
        end = clock(when.end)?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn office(zone: &str, hours: &str) -> Office {
        Office {
            zone: TimeZone::get(zone).unwrap(),
            days: Days::Weekdays,
            periods: periods(hours).unwrap(),
        }
    }

    fn stamp(day: &str) -> i64 {
        day.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn review_probe_midnight_overlap() {
        let pair = Pair {
            local: office("Asia/Shanghai", "07:30-08:30"),
            remote: office("Europe/London", "00:00-02:00,22:00-24:00"),
        };
        let spans = pair.overlaps("2030-01-08".parse().unwrap());
        assert!(spans.iter().any(|&(a, b)| b - a >= 3600), "{spans:?}");
        assert_eq!(
            spans,
            vec![(stamp("2030-01-07T23:30Z"), stamp("2030-01-08T00:30Z"))]
        );
        // Monday here starts on a Sunday there.
        assert_eq!(
            pair.overlaps("2030-01-07".parse().unwrap()),
            vec![(stamp("2030-01-07T00:00Z"), stamp("2030-01-07T00:30Z"))]
        );
        let paused = Pair {
            local: pair.local,
            remote: office("Europe/London", "00:01-02:00,22:00-24:00"),
        };
        assert_eq!(
            paused.overlaps("2030-01-08".parse().unwrap()),
            vec![
                (stamp("2030-01-07T23:30Z"), stamp("2030-01-08T00:00Z")),
                (stamp("2030-01-08T00:01Z"), stamp("2030-01-08T00:30Z")),
            ]
        );
    }

    #[test]
    fn a_night_shift_can_start_today_and_finish_tomorrow_only_if_both_offices_stay_open() {
        let monday = "2030-01-07".parse().unwrap();
        let mut pair = Pair {
            local: office("Europe/London", "00:00-02:00,22:00-24:00"),
            remote: office("Asia/Shanghai", "07:30-08:30"),
        };
        let start = stamp("2030-01-07T23:30Z");
        assert_eq!(
            pair.overlaps(monday),
            vec![
                (stamp("2030-01-07T00:00Z"), stamp("2030-01-07T00:30Z")),
                (start, start + 3600)
            ]
        );
        let find = |span| super::super::first_free(span, 1800, start + 1800, &[], (0, 0));
        assert_eq!(pair.first_on(monday, find), None);
        assert_eq!(
            pair.first_on(monday.tomorrow().unwrap(), find)
                .map(|slot| slot.start),
            Some(start + 1800)
        );
        let friday = "2030-01-11".parse().unwrap();
        pair.remote.days = Days::All;
        assert_eq!(
            pair.overlaps(friday).last(),
            Some(&(stamp("2030-01-11T23:30Z"), stamp("2030-01-12T00:00Z")))
        );
        pair.local.periods = periods("00:01-02:00,22:00-24:00").unwrap();
        assert_eq!(pair.overlaps(monday).last(), Some(&(start, start + 1800)));
        pair.local.periods = periods("00:00-02:00,22:00-24:00").unwrap();
        pair.remote.periods = periods("07:30-08:00,08:01-08:30").unwrap();
        assert_eq!(pair.overlaps(monday).last(), Some(&(start, start + 1800)));
    }

    #[test]
    fn shanghai_and_london_follow_their_own_clock_and_lunch_break() {
        let pair = Pair {
            local: office("Asia/Shanghai", "09:00-12:00, 13:00-18:00"),
            remote: office("Europe/London", "09:00-09:30, 10:00-18:00"),
        };
        assert_eq!(
            pair.overlaps("2030-01-07".parse().unwrap()),
            vec![(stamp("2030-01-07T09:00:00Z"), stamp("2030-01-07T09:30:00Z"))]
        );
        assert_eq!(
            pair.overlaps("2030-07-01".parse().unwrap()),
            vec![
                (stamp("2030-07-01T08:00:00Z"), stamp("2030-07-01T08:30:00Z")),
                (stamp("2030-07-01T09:00:00Z"), stamp("2030-07-01T10:00:00Z")),
            ]
        );
        assert!(pair.overlaps("2030-07-06".parse().unwrap()).is_empty());
    }

    #[test]
    fn shifts_on_the_previous_day_use_that_offices_weekend() {
        let mut pair = Pair {
            local: office("Asia/Shanghai", "09:00-10:00"),
            remote: office("America/Los_Angeles", "16:00-18:00"),
        };
        let monday: Date = "2030-01-07".parse().unwrap();
        assert!(pair.overlaps(monday).is_empty());
        pair.remote.days = Days::SundayToThursday;
        assert_eq!(
            pair.overlaps(monday),
            vec![(stamp("2030-01-07T01:00:00Z"), stamp("2030-01-07T02:00:00Z"))]
        );
        assert!(pair.overlaps("2030-01-12".parse().unwrap()).is_empty());
        pair.local.days = Days::MondayToSaturday;
        assert!(pair.overlaps("2030-01-12".parse().unwrap()).is_empty());
    }

    #[test]
    fn shifts_validate_local_input_and_skip_ambiguous_boundaries() {
        for bad in [
            "",
            "09:00-25:00",
            "9:15-9:15",
            "12:30-10:00",
            "9:00-11:00, 10:00-13:00",
        ] {
            assert!(periods(bad).is_none());
        }
        assert_eq!(periods("9:00-12:00，12:00-24:00"), Some(vec![(540, 1440)]));
        let mut london = office("Europe/London", "01:30-02:30, 09:00-10:00");
        london.days = Days::All;
        for day in ["2030-03-31", "2030-10-27"] {
            assert_eq!(london.spans(day.parse().unwrap()).count(), 1);
        }
    }
}
