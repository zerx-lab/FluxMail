use super::*;

#[test]
fn editor_round_trip_does_not_turn_part_of_a_name_into_an_operator() {
    let mut fields = Terms::parse("contract type:tar.gz size:>=1KB size:<2MB is:local").unwrap();
    fields.from = r#"Sam "West" \ type:zip"#.to_owned();
    fields.to = "Team A".to_owned();
    fields.local = false;
    let text = fields.render();
    let filter = Terms::parse(&text)
        .unwrap()
        .resolve(TimeZone::UTC, None)
        .unwrap();
    assert_eq!(filter.from.as_deref(), Some(r#"Sam "West" \ type:zip"#));
    assert_eq!(filter.to.as_deref(), Some("Team A"));
    assert_eq!(filter.extension.as_deref(), Some("tar.gz"));
    assert_eq!(filter.query, "contract");
    assert_eq!(filter.min_size, Some(1024));
    assert_eq!(filter.max_size, Some(2 * 1024 * 1024 - 1));
    assert!(!filter.local_only);
}

#[test]
fn size_bounds_round_toward_matching_integer_bytes_only() {
    for (query, min, max) in [
        ("size:>1.5KB size:<=2KB", Some(1537), Some(2048)),
        ("size:>=0.1KB size:<1.1KB", Some(103), Some(1126)),
        ("size:0B", Some(0), Some(0)),
        ("size:<18446744073709551615", None, Some(u64::MAX - 1)),
    ] {
        let filter = Terms::parse(query)
            .unwrap()
            .resolve(TimeZone::UTC, None)
            .unwrap();
        assert_eq!((filter.min_size, filter.max_size), (min, max), "{query}");
    }
}

#[test]
fn invalid_predicates_never_fall_back_to_broader_results() {
    for query in [
        "type:",
        "type:../zip",
        "type:pdf type:doc",
        "is:online",
        "from:\"two words",
        "to:\"\"",
        "size:1MZ",
        "size:>18446744073709551615",
        "size:18446744073709551615GB",
        "size:<0",
        "size:-2",
        "size:>1.2.3MB",
        "size:>1KB size:<=1KB",
        "size:>=1KB size:>2KB",
    ] {
        assert!(
            Terms::parse(query)
                .and_then(|terms| terms.resolve(TimeZone::UTC, None))
                .is_err(),
            "{query}"
        );
    }
}

#[test]
fn inclusive_dates_cover_local_dst_days_and_open_ends() {
    let zone = TimeZone::get("America/New_York").unwrap();
    for (day, hours) in [("2025-03-09", 23), ("2025-11-02", 25)] {
        let (start, end) = calendar(day, day, &zone).unwrap();
        assert_eq!(end - start + 1, hours * 3600);
        assert_eq!(calendar(day, "", &zone), Ok((start, i64::MAX)));
        assert_eq!(calendar("", day, &zone), Ok((i64::MIN, end)));
    }
    assert_eq!(calendar("2025-03-02", "2025-03-01", &zone), Err(DateOrder));
    assert_eq!(calendar("2025-02-29", "", &zone), Err(InvalidDate));
}

#[test]
fn periods_intersect_inclusive_dates_across_clock_changes() {
    let zone = TimeZone::get("America/New_York").unwrap();
    for (date, shift) in [("2025-03-09", -1), ("2025-11-02", 1)] {
        let today = date.parse::<Date>().unwrap();
        let last_second = end_of_day(today, &zone).unwrap();
        let resolve = |query: &str, days| {
            Terms::parse(query)?
                .resolve(zone.clone(), Some(Window { today, days }))
                .map(|filter| filter.dates)
        };
        for days in [1, 7, 30] {
            let seconds = (24 * i64::from(days) + shift) * 3600;
            assert_eq!(
                resolve("", days),
                Ok(Some((last_second + 1 - seconds, last_second)))
            );
        }
        let first_second = last_second + 1 - (24 + shift) * 3600;
        assert_eq!(
            resolve(&format!("after:{date}"), 7),
            Ok(Some((first_second, last_second)))
        );
        let yesterday = today.yesterday().unwrap();
        let before = format!("before:{yesterday}");
        assert_eq!(resolve(&before, 1), Err(PeriodConflict));
        assert_eq!(
            resolve(&before, 7),
            Ok(Some((first_second - 6 * 86400, first_second - 1)))
        );
    }
}

#[test]
fn quoted_fields_and_extreme_bounds_survive_editing() {
    let input = r#"PO:42 from:"采购　\"甲\" \\" to:"is:local type:pdf" size:>18446744073709551614 size:<=18446744073709551615 after:2024-02-29 before:2024-02-29"#;
    let rendered = Terms::parse(input).unwrap().render();
    let terms = Terms::parse(&rendered).unwrap();
    assert_eq!(terms.from, "采购　\"甲\" \\");
    assert_eq!(terms.to, "is:local type:pdf");
    assert!(!terms.local);
    let filter = terms.resolve(TimeZone::UTC, None).unwrap();
    assert_eq!(filter.min_size, Some(u64::MAX));
    assert_eq!(filter.max_size, Some(u64::MAX));
    assert_eq!(filter.dates, Some((1_709_164_800, 1_709_251_199)));
}
