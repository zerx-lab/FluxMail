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
            additional_matches: Vec::new(),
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
fn organizer_rechecks_ignore_only_newly_indexed_cache_fields() {
    let mut reviewed = page(7, false).items.remove(0);
    reviewed.message.preview = None;
    reviewed.message.has_attachments = None;
    let mut indexed = reviewed.clone();
    indexed.message.preview = Some("Newly indexed".into());
    indexed.message.has_attachments = Some(false);
    assert!(model::same_record(&reviewed, &indexed));
    assert!(!model::same_record(&indexed, &reviewed));
    let mut changed = indexed.clone();
    changed.message.preview = Some("Replacement".into());
    assert!(!model::same_record(&indexed, &changed));
    changed = indexed.clone();
    changed.message.has_attachments = Some(true);
    assert!(!model::same_record(&indexed, &changed));
    let changes: [fn(&mut OrganizerItem); 6] = [
        |item| item.message.account = AccountId::new(2),
        |item| item.message.subject.push('!'),
        |item| item.file = Some("new.pdf".into()),
        |item| item.expense_matches += 1,
        |item| item.record.task.as_mut().unwrap().note.push('!'),
        |item| {
            item.record
                .task
                .as_mut()
                .unwrap()
                .steps
                .push(fluxmail_proto::TaskStep {
                    title: "New action".into(),
                    ..Default::default()
                })
        },
    ];
    for edit in changes {
        let mut edited = indexed.clone();
        edit(&mut edited);
        assert!(!model::same_record(&reviewed, &edited));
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

fn full_page(count: u32) -> OrganizerPage {
    OrganizerPage {
        rows: count,
        messages: count,
        items: (1..=count)
            .rev()
            .flat_map(|id| page(i64::from(id), false).items)
            .collect(),
        ..Default::default()
    }
}

#[test]
fn project_week_requests_the_full_report_bound_and_limits_unrelated_rechecks() {
    let report = report();
    assert_eq!(report.query().limit, 500);
    let mut read = Read::default();
    assert_eq!(
        read.accept(&report, Ok(full_page(500)), false),
        Ok(Step::Complete)
    );
    assert_eq!(read.pages.items.len(), 500);
    let mut pending = Read::default();
    assert_eq!(
        pending.accept(&report, Ok(full_page(52)), true),
        Ok(Step::Verify)
    );
    let mut stable = Read::default();
    assert_eq!(
        stable.accept(&report, Ok(full_page(52)), true),
        Ok(Step::Verify)
    );
    assert_eq!(
        stable.accept(&report, Ok(full_page(52)), false),
        Ok(Step::Complete)
    );
    assert_eq!(stable.pages.items.len(), 52);
    // A burst may outlast the first verification, but an unending stream
    // of updates still aborts even if every complete snapshot was equal.
    for _ in 1..MAX_RECHECKS {
        assert_eq!(
            pending.accept(&report, Ok(full_page(52)), true),
            Ok(Step::Verify)
        );
    }
    assert_eq!(
        pending.accept(&report, Ok(full_page(52)), true),
        Err(CHANGED)
    );
}

#[test]
fn a_weekly_report_can_finish_indexing_but_never_include_an_unreviewed_action() {
    let report = report();
    let mut original = full_page(52);
    let mail = &mut original.items.last_mut().unwrap().message;
    mail.preview = None;
    mail.has_attachments = None;
    let mut updated = original.clone();
    let last = updated.items.last_mut().unwrap();
    last.message.preview = Some("Filled by the index".into());
    last.message.has_attachments = Some(false);
    assert!(same_rows(&original.items, &updated.items));
    let mut read = Read::default();
    assert_eq!(
        read.accept(&report, Ok(original.clone()), true),
        Ok(Step::Verify)
    );
    assert_eq!(
        read.accept(&report, Ok(updated.clone()), false),
        Ok(Step::Complete)
    );
    let mut edited = updated.clone();
    edited
        .items
        .last_mut()
        .unwrap()
        .record
        .task
        .as_mut()
        .unwrap()
        .steps
        .push(fluxmail_proto::TaskStep {
            title: "Confidential action".into(),
            done: true,
            ..Default::default()
        });
    assert!(!same_rows(&original.items, &edited.items));
    let mut changed = Read::default();
    assert_eq!(
        changed.accept(&report, Ok(original.clone()), true),
        Ok(Step::Verify)
    );
    assert_eq!(changed.accept(&report, Ok(edited), false), Err(CHANGED));
    updated.items.reverse();
    assert!(!same_rows(&original.items, &updated.items));
    updated.items.pop();
    assert!(!same_rows(&original.items, &updated.items));
}

#[test]
fn project_week_waits_for_a_stable_snapshot_through_indexing_bursts() {
    let report = report();
    let mut original = full_page(52);
    let message = &mut original.items.last_mut().unwrap().message;
    message.preview = None;
    message.has_attachments = None;
    let mut read = Read::default();
    assert_eq!(
        read.accept(&report, Ok(original.clone()), true),
        Ok(Step::Verify)
    );
    original.items.last_mut().unwrap().message.preview = Some("Preview".into());
    assert_eq!(
        read.accept(&report, Ok(original.clone()), true),
        Ok(Step::Verify)
    );
    original.items.last_mut().unwrap().message.has_attachments = Some(false);
    assert_eq!(
        read.accept(&report, Ok(original.clone()), true),
        Ok(Step::Verify)
    );
    assert_eq!(
        read.accept(&report, Ok(original), false),
        Ok(Step::Complete)
    );
}

#[test]
fn project_week_rejects_an_edit_during_a_burst() {
    let report = report();
    let mut edited = Read::default();
    assert_eq!(
        edited.accept(&report, Ok(full_page(52)), true),
        Ok(Step::Verify)
    );
    let mut row_change = full_page(52);
    row_change
        .items
        .last_mut()
        .unwrap()
        .record
        .task
        .as_mut()
        .unwrap()
        .person = "New contact".into();
    assert_eq!(edited.accept(&report, Ok(row_change), true), Err(CHANGED));
}

#[test]
fn project_week_never_combines_revisions_or_accepts_a_changed_verification() {
    let report = report();
    let mut read = Read::default();
    assert_eq!(read.accept(&report, Ok(page(2, true)), true), Err(CHANGED));
    let mut split = Read::default();
    assert!(matches!(
        split.accept(&report, Ok(page(2, true)), false),
        Ok(Step::Next(_))
    ));
    assert_eq!(
        split.accept(&report, Ok(page(1, false)), true),
        Err(CHANGED)
    );
    let mut changed = full_page(52);
    changed
        .items
        .last_mut()
        .unwrap()
        .record
        .task
        .as_mut()
        .unwrap()
        .person = "New owner".into();
    for reply in [Ok(changed), Ok(full_page(51)), Err(Message::NotReady)] {
        let mut read = Read::default();
        assert_eq!(
            read.accept(&report, Ok(full_page(52)), true),
            Ok(Step::Verify)
        );
        assert!(read.accept(&report, reply, false).is_err());
    }
}
