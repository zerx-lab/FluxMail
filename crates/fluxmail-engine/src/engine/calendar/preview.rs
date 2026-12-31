//! Read-only recurrence preview using the same expansion as the calendar.
use super::*;
use fluxmail_proto::{CalendarPattern, CalendarPreviewTime};
use jiff::Timestamp;

pub(in crate::engine) fn times(
    pattern: CalendarPattern,
    from: i64,
    zone: &str,
) -> Result<Vec<CalendarPreviewTime>, Error> {
    let reader = viewer_zone(zone).map_err(|_| invalid("unknown preview time zone"))?;
    let bad = || invalid("invalid date or rule in calendar preview");
    Timestamp::from_second(from).map_err(|_| bad())?;
    let all_day = pattern.start.all_day;
    if !recurrence::valid_file_rule(&pattern.rule)
        || pattern.end.seconds < pattern.start.seconds
        || (all_day && pattern.start.seconds == pattern.end.seconds)
        || pattern
            .exdates
            .len()
            .saturating_add(pattern.exceptions.len())
            > 100_000
    {
        return Err(bad());
    }
    let check = |time: &EventTime| {
        validate_time(time)?;
        if time.all_day != all_day {
            return Err(bad());
        }
        Ok(())
    };
    check(&pattern.start)?;
    check(&pattern.end)?;
    for time in &pattern.exdates {
        check(time)?;
    }
    let mut overrides = Vec::with_capacity(pattern.exceptions.len());
    for exception in pattern.exceptions {
        check(&exception.instance)?;
        for time in exception.start.iter().chain(exception.end.iter()) {
            check(time)?;
        }
        if exception.end.as_ref().is_some_and(|end| {
            end.seconds
                < exception
                    .start
                    .as_ref()
                    .unwrap_or(&exception.instance)
                    .seconds
        }) {
            return Err(bad());
        }
        overrides.push(EventOverride {
            start: exception.start,
            end: exception.end,
            cancelled: exception.cancelled,
            ..unchanged(exception.instance)
        });
    }
    let event = CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: CalendarId::new(0),
        uid: String::new(),
        summary: String::new(),
        location: None,
        description: None,
        start: pattern.start,
        end: pattern.end,
        recurrence: Some(pattern.rule),
        exdates: pattern.exdates,
        overrides,
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: vec![],
        reminders: vec![],
        message: None,
        created: 0,
        updated: 0,
    };
    // The first pass covers ordinary weeklies and most monthlies. A
    // February 29 yearly series can need decades for five future dates.
    let origin = from.max(recurrence::instant(&event.start, &reader));
    let mut times = Vec::new();
    for days in [62_i64, 366 * 3, 366 * 28] {
        let to = origin.saturating_add(days * 86_400);
        let cost = recurrence::cost(&event, from, to, 1_000_001);
        if cost.days > 1_000_000 || cost.bytes > 128 << 20 {
            return Err(bad());
        }
        times = recurrence::expand(&event, from, to, &reader)
            .into_iter()
            // Calendar expansion includes ongoing appointments. This preview
            // lists starts, including a moved instance at the exact cutoff.
            .filter(|item| item.start >= from && item.status != EventStatus::Cancelled)
            .take(5)
            .map(|item| CalendarPreviewTime {
                start: item.start,
                end: item.end,
                all_day: item.all_day,
            })
            .collect();
        if times.len() >= 5 {
            break;
        }
    }
    Ok(times)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::PatternException;

    fn utc(text: &str) -> EventTime {
        EventTime {
            zone: EventZone::Utc,
            seconds: text.parse::<Timestamp>().unwrap().as_second(),
            all_day: false,
        }
    }

    #[test]
    fn review_probe_next_starts_exclude_occurrences_already_underway() {
        let rule = CalendarPattern {
            rule: "FREQ=DAILY;COUNT=2".to_owned(),
            start: utc("2030-01-02T09:00Z"),
            end: utc("2030-01-02T10:00Z"),
            exdates: vec![],
            exceptions: vec![],
        };
        let from = utc("2030-01-03T09:30Z").seconds;
        let slots = times(rule, from, "UTC").unwrap();
        assert!(
            slots.is_empty(),
            "No future start after {from}, got {slots:?}"
        );
    }

    #[test]
    fn fixed_viewer_offsets_expand_floating_starts_before_testing_the_cutoff() {
        let floating = |time| EventTime {
            zone: EventZone::Floating,
            ..utc(time)
        };
        let rule = CalendarPattern {
            rule: "FREQ=DAILY;COUNT=2".to_owned(),
            start: floating("2030-01-02T09:00Z"),
            end: floating("2030-01-02T10:00Z"),
            exdates: vec![],
            exceptions: vec![],
        };
        for (zone, first) in [
            ("+05:30", "2030-01-02T03:30Z"),
            ("-03:30", "2030-01-02T12:30Z"),
            ("+08:00", "2030-01-02T01:00Z"),
        ] {
            let start = utc(first).seconds;
            let times = times(rule.clone(), start + 1_800, zone).unwrap();
            assert_eq!(times.len(), 1);
            assert_eq!(times.first().unwrap().start, start + 86_400);
        }
        for invalid in [
            "+05:60",
            "+01:15 extra",
            "-06:00[Europe/Paris]",
            "GMT+05:30",
        ] {
            assert!(times(rule.clone(), rule.start.seconds, invalid).is_err());
        }
    }

    #[test]
    fn preview_counts_five_actual_starts_including_a_move_to_the_cutoff() {
        let rule = CalendarPattern {
            rule: "FREQ=DAILY;COUNT=6".to_owned(),
            start: utc("2030-01-02T09:00Z"),
            end: utc("2030-01-02T10:00Z"),
            exdates: vec![],
            exceptions: vec![PatternException {
                instance: utc("2030-01-03T09:00Z"),
                start: Some(utc("2030-01-02T09:30Z")),
                end: None,
                cancelled: false,
            }],
        };
        let from = utc("2030-01-02T09:30Z").seconds;
        let slots = times(rule, from, "UTC").unwrap();
        assert_eq!(slots.len(), 5);
        assert_eq!(slots.first().unwrap().start, from);
        assert_eq!(
            slots.last().unwrap().start,
            utc("2030-01-07T09:00Z").seconds
        );
    }

    #[test]
    fn preview_applies_moved_cancelled_and_skipped_workdays_up_to_the_inclusive_end() {
        let start = utc("2030-01-02T09:00Z");
        let rule = CalendarPattern {
            rule: "FREQ=WEEKLY;BYDAY=MO,WE,FR;UNTIL=20300111T235959Z".to_owned(),
            start: start.clone(),
            end: utc("2030-01-02T10:00Z"),
            exdates: vec![utc("2030-01-07T09:00Z")],
            exceptions: vec![
                PatternException {
                    instance: utc("2030-01-04T09:00Z"),
                    start: Some(utc("2030-01-05T17:00Z")),
                    end: None,
                    cancelled: false,
                },
                PatternException {
                    instance: utc("2030-01-09T09:00Z"),
                    start: None,
                    end: None,
                    cancelled: true,
                },
            ],
        };
        let result = times(rule, start.seconds, "UTC").unwrap();
        assert_eq!(
            result.iter().map(|item| item.start).collect::<Vec<_>>(),
            vec![
                start.seconds,
                utc("2030-01-05T17:00Z").seconds,
                utc("2030-01-11T09:00Z").seconds
            ]
        );
        assert!(result.iter().all(|item| item.end - item.start == 3600));
    }

    #[test]
    fn a_monthly_last_friday_preview_keeps_berlin_wall_time_over_summer_time() {
        let stamp = |value| EventTime {
            zone: EventZone::Named("Europe/Berlin".to_owned()),
            ..utc(value)
        };
        let start = stamp("2030-03-29T08:00Z");
        let mut pattern = CalendarPattern {
            rule: "FREQ=MONTHLY;BYDAY=-1FR".to_owned(),
            start: start.clone(),
            end: stamp("2030-03-29T09:00Z"),
            exdates: vec![],
            exceptions: vec![],
        };
        let result = times(pattern.clone(), start.seconds, "UTC").unwrap();
        assert_eq!(result.len(), 5);
        assert_eq!(
            result.get(1).map(|slot| slot.start),
            Some(utc("2030-04-26T07:00Z").seconds)
        );
        assert!(times(pattern.clone(), start.seconds, "No/SuchZone").is_err());
        pattern.rule.push_str(";COUNT=4;UNTIL=20300401");
        assert!(times(pattern, start.seconds, "UTC").is_err());
    }
}
