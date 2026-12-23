use super::super::{Direction, Filters, Kind, Sort, resolve};
use super::*;
use fluxmail_proto::AccountId;

#[test]
fn search_keeps_keywords_and_existing_controls_with_advanced_terms() {
    let account = Some(AccountId::new(7));
    let filters = Filters {
        query: r#" 报价 TYPE:.Pdf size:>10MB from:"Sam Lee" to:采购 is:local PO:42   "#.into(),
        direction: Direction::Sent,
        kind: Kind::Document,
        sort: Sort::Largest,
        recent: true,
        ..Default::default()
    };
    let filter = resolve(account, &filters).unwrap();
    assert_eq!(filter.account, account);
    assert_eq!(filter.query, "报价 PO:42");
    assert_eq!(filter.extension.as_deref(), Some("pdf"));
    assert_eq!(filter.from.as_deref(), Some("Sam Lee"));
    assert_eq!(filter.to.as_deref(), Some("采购"));
    assert_eq!(filter.sent, Some(true));
    assert_eq!(filter.kind, Kind::Document);
    assert_eq!(filter.sort, Sort::Largest);
    assert_eq!(filter.min_size, Some(10 * 1024 * 1024 + 1));
    assert!(filter.local_only && filter.recent);
}

#[test]
fn editor_round_trip_does_not_turn_part_of_a_name_into_an_operator() {
    let mut fields = Terms::parse("contract type:tar.gz size:>=1KB size:<2MB is:local").unwrap();
    fields.from = r#"Sam "West" \ type:zip"#.to_owned();
    fields.to = "Team A".to_owned();
    fields.local = false;
    let text = fields.render();
    let filter = Terms::parse(&text).unwrap().resolve(Period::All).unwrap();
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
        let filter = Terms::parse(query).unwrap().resolve(Period::All).unwrap();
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
                .and_then(|terms| terms.resolve(Period::All))
                .is_err(),
            "{query}"
        );
    }
}

#[test]
fn inclusive_dates_cover_local_dst_days_and_open_ends() {
    let zone = TimeZone::get("America/New_York").unwrap();
    for (day, hours) in [("2025-03-09", 23), ("2025-11-02", 25)] {
        let (start, end) = calendar(day, day, zone.clone()).unwrap();
        assert_eq!(end - start + 1, hours * 3600);
        assert_eq!(calendar(day, "", zone.clone()), Ok((start, i64::MAX)));
        assert_eq!(calendar("", day, zone.clone()), Ok((i64::MIN, end)));
    }
    assert_eq!(
        calendar("2025-03-02", "2025-03-01", zone.clone()),
        Err(ORDER)
    );
    assert_eq!(calendar("2025-02-29", "", zone), Err(DATE));
}
