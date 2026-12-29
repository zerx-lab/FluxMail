use super::*;
use fluxmail_proto::{Account, EmailAddress, MailTask, MessageRecord, TaskStatus};
use jiff::Timestamp;

fn instant(value: &str) -> i64 {
    value.parse::<Timestamp>().unwrap().as_second()
}

#[test]
fn project_weeks_start_on_the_local_monday_and_allow_short_and_long_days() {
    for (day, zone, start, end) in [
        (
            "2026-03-08",
            "America/New_York",
            "2026-03-02T05:00:00Z",
            "2026-03-09T04:00:00Z",
        ),
        (
            "2026-10-26",
            "America/New_York",
            "2026-10-26T04:00:00Z",
            "2026-11-02T05:00:00Z",
        ),
        (
            "2026-03-02",
            "Asia/Shanghai",
            "2026-03-01T16:00:00Z",
            "2026-03-08T16:00:00Z",
        ),
    ] {
        let zone = TimeZone::get(zone).unwrap();
        let date = day.parse().unwrap();
        let week = Week::from(date, false, zone.clone()).unwrap();
        let previous = Week::from(date, true, zone).unwrap();
        assert_eq!((week.start, week.end), (instant(start), instant(end)));
        assert_eq!(previous.end, week.start);
        assert_eq!(week.first.weekday().to_monday_zero_offset(), 0);
        assert_eq!(week.last.weekday().to_monday_zero_offset(), 6);
    }
}

fn report() -> Report {
    let account = Account {
        id: AccountId::new(1),
        address: EmailAddress::parse("ada@example.org").unwrap(),
        display_name: String::new(),
        settings: None,
        sync_interval_secs: None,
    };
    Report {
        account: account.id,
        key: MailboxKey::of(&account),
        project: "Work".into(),
        person: None,
        week: Week::from("2026-03-02".parse().unwrap(), false, TimeZone::UTC).unwrap(),
    }
}

fn page(id: i64, more: bool) -> OrganizerPage {
    let mut message = crate::store::security_tests::setup_message();
    message.date = instant("2026-03-02T08:00:00Z");
    message.id = MessageId::new(id);
    let next = more.then_some(OrganizerCursor {
        rank: message.date,
        id: message.id,
    });
    OrganizerPage {
        rows: 2,
        messages: 2,
        next,
        items: vec![OrganizerItem {
            message,
            record: MessageRecord {
                task: Some(MailTask {
                    status: TaskStatus::Done,
                    project: "work".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            expense_matches: 0,
            reminder: None,
            unsubscribe_requested_at: None,
            count: 1,
            unread: 0,
            bytes: 0,
            unknown_sizes: 0,
            file: None,
        }],
        ..Default::default()
    }
}

#[test]
fn project_reports_refuse_partial_failed_repeated_and_cross_account_pages() {
    let report = report();
    let head = || {
        let mut pages = Pages::default();
        assert!(pages.accept(&report, Ok(page(2, true))).unwrap().is_some());
        pages
    };
    assert_eq!(
        head().accept(&report, Err(Message::NotReady)),
        Err(INCOMPLETE)
    );
    assert_eq!(
        head().accept(&report, Ok(OrganizerPage::default())),
        Err(INCOMPLETE)
    );
    assert_eq!(head().accept(&report, Ok(page(2, false))), Err(CHANGED));
    assert_eq!(
        Pages::default().accept(&report, Ok(page(2, false))),
        Err(INCOMPLETE)
    );
    let mut other = page(1, false);
    other.items.first_mut().unwrap().message.account = AccountId::new(42);
    assert_eq!(head().accept(&report, Ok(other)), Err(CHANGED));
    let mut week = head();
    assert_eq!(week.accept(&report, Ok(page(1, false))), Ok(None));
    assert_eq!(week.items.len(), 2);
}
