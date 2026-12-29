use fluxmail_proto::EventZone;
use jiff::{Timestamp, civil::date, tz::TimeZone};

use super::*;

fn invite(start: i64, end: i64, all_day: bool, zone: TimeZone) -> NewInvitation {
    let (start, end) = time::event_times(start, end, all_day, zone).unwrap();
    NewInvitation {
        method: InvitationMethod::Request,
        uid: None,
        sequence: 0,
        summary: None,
        location: None,
        description: None,
        start,
        end: Some(end),
        recurrence: None,
        attendees: vec![],
    }
}

#[test]
fn whole_day_dates_round_trip_across_the_clock_change_and_in_another_zone() {
    let west = TimeZone::get("America/Los_Angeles").unwrap();
    let east = TimeZone::get("Asia/Shanghai").unwrap();
    let local = |day, hour| {
        date(2026, 3, day)
            .at(hour, 0, 0, 0)
            .to_zoned_datetime(west.clone())
            .unwrap()
            .timestamp()
            .as_second()
    };
    let event = invite(local(7, 23), local(9, 1), true, west.clone());
    assert_eq!(event.start.zone, EventZone::Floating);
    assert_eq!(
        event.end.as_ref().unwrap().seconds - event.start.seconds,
        3 * 86_400
    );
    let (start, end) = time::picks(&event, east.clone()).unwrap();
    let day = |seconds| {
        Timestamp::from_second(seconds)
            .unwrap()
            .to_zoned_datetime(east.clone())
            .date()
    };
    assert_eq!(day(start), date(2026, 3, 7));
    assert_eq!(day(end), date(2026, 3, 9));
    assert!(time::in_time(&event, local(7, 23), west.clone()));
    assert!(!time::in_time(&event, local(8, 0), west));
    assert_eq!(invite(start, end, true, east), event);
}

#[test]
fn meetings_keep_instants_and_the_first_minute_is_already_too_late() {
    let start = 1_900_000_000;
    let end = start + 7200;
    let event = invite(start, end, false, TimeZone::get("Europe/Berlin").unwrap());
    assert_eq!(event.start.zone, EventZone::Utc);
    assert_eq!(time::picks(&event, TimeZone::UTC), Some((start, end)));
    assert!(!time::in_time(&event, start, TimeZone::UTC));
    assert!(time::in_time(&event, start - 1, TimeZone::UTC));
    assert!(time::event_times(end, start, false, TimeZone::UTC).is_none());
    assert!(time::event_times(start, start, false, TimeZone::UTC).is_none());
    assert!(time::event_times(start, start, true, TimeZone::UTC).is_some());
    assert!(time::event_times(start + 86_400, start, true, TimeZone::UTC).is_none());
}

#[test]
fn a_malformed_day_or_an_unresolved_clock_is_never_silently_shifted() {
    let mut event = invite(0, 3600, false, TimeZone::UTC);
    event.start.zone = EventZone::Floating;
    assert!(time::picks(&event, TimeZone::UTC).is_none());
    event.start.all_day = true;
    assert!(time::picks(&event, TimeZone::UTC).is_none());
    event.end.as_mut().unwrap().all_day = true;
    assert!(time::picks(&event, TimeZone::UTC).is_none());
    event.end = None;
    assert!(time::picks(&event, TimeZone::UTC).is_none());
}

#[test]
fn visible_aliases_and_international_domains_cannot_duplicate_guests() {
    assert_eq!(
        mailbox("Guest@bücher.de").unwrap(),
        mailbox("guest@XN--BCHER-KVA.DE").unwrap()
    );
    assert_ne!(
        mailbox("sales+east@example.com"),
        mailbox("Sales@example.com")
    );
    assert!(mailbox("two@example.org, one@example.org").is_none());
}
