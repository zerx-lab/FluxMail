use super::*;

#[test]
fn preparation_alerts_accept_exact_minutes_and_stop_at_four_weeks() {
    for (amount, unit, expected) in [
        ("0", Unit::Minutes, 0),
        (" 1 ", Unit::Minutes, 1),
        ("45", Unit::Minutes, 45),
        ("3", Unit::Hours, 180),
        ("28", Unit::Days, 40320),
        ("672", Unit::Hours, 40320),
        ("40320", Unit::Minutes, 40320),
    ] {
        assert_eq!(minutes(amount, unit), Some(expected));
    }
    for (amount, unit) in [
        ("", Unit::Minutes),
        ("-5", Unit::Minutes),
        ("+2", Unit::Minutes),
        ("1.5", Unit::Hours),
        ("29", Unit::Days),
        ("673", Unit::Hours),
        ("40321", Unit::Minutes),
        ("4294967295", Unit::Days),
    ] {
        assert_eq!(minutes(amount, unit), None);
    }
}

#[test]
fn multiple_reminders_stay_unique_across_equivalent_units_and_use_engine_order() {
    let mut rows = Vec::new();
    for (amount, unit) in [
        ("1", Unit::Days),
        ("10", Unit::Minutes),
        ("0", Unit::Minutes),
    ] {
        add(&mut rows, amount, unit).unwrap();
    }
    assert_eq!(
        add(&mut rows, "24", Unit::Hours),
        Err("calendar.team.reminders.duplicate")
    );
    assert_eq!(
        add(&mut rows, "29", Unit::Days),
        Err("calendar.team.reminders.invalid")
    );
    assert_eq!(
        rows.iter().map(|r| r.minutes_before).collect::<Vec<_>>(),
        [0, 10, 1440]
    );
    assert_eq!(preset(&rows), None);
    rows.retain(|r| r.minutes_before == 10);
    assert_eq!(preset(&rows), Some("calendar.reminder.10"));
}
