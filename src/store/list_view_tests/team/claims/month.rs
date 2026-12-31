//! Interleave a local update with a real, paginated SQLite read. The
//! second page has the same contents, cursor and count after this change.
use super::*;
use fluxmail_proto::{ExpenseFilter, OrganizerQuery, OrganizerView};

thread_local! {
    static CHANGE: RefCell<Option<Change>> = const { RefCell::new(None) };
}

struct Change {
    store: Store,
    path: std::path::PathBuf,
    edit_on: usize,
    announce: bool,
    target: MessageId,
    reads: usize,
}

pub(in super::super) fn before_page(query: &OrganizerQuery) {
    if query.limit != 250
        || query.after.is_none()
        || query.dated.is_none()
        || query.view != OrganizerView::Expenses(ExpenseFilter::All)
    {
        return;
    }
    CHANGE.with_borrow_mut(|change| {
        let Some(change) = change else { return };
        change.reads += 1;
        assert!(change.reads <= 2, "unbounded recheck");
        if change.edit_on == change.reads {
            let mut db = SqliteStorage::open(&change.path).unwrap();
            let id = change.target;
            let mut record = db.message_record(id).unwrap().unwrap();
            let receipt = record.expense.as_mut().unwrap();
            receipt.number = "R252".into();
            receipt.hundredths = Some(900);
            db.set_message_record(id, &record).unwrap();
            if change.announce {
                change
                    .store
                    .apply(Event::MessageRecordChanged { message: id });
            }
        } else {
            // A write unrelated to receipts can happen on both passes.
            if change.edit_on == 0 {
                let mut db = SqliteStorage::open(&change.path).unwrap();
                assert!(
                    db.set_message_record(
                        MESSAGE,
                        &MessageRecord {
                            task: Some(MailTask {
                                project: format!("Other {}", change.reads),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }
                    )
                    .unwrap()
                );
                change
                    .store
                    .apply(Event::MessageRecordChanged { message: MESSAGE });
            }
            change.store.renew_mail();
        }
    });
}

pub(super) fn fixture(store: Store) {
    CHANGE.replace(None);
    on_host_event("receipts-for-this-month", move |path| {
        let mut db = SqliteStorage::open(Path::new(path.as_str().unwrap())).unwrap();
        let now = crate::ui::now_seconds().unwrap();
        // 251 current receipts and one older receipt. Its invoice
        // number is still considered for duplicates across the account.
        let messages = (2..=253)
            .map(|uid| NewMessage {
                uid,
                date: if uid == 253 { now - 40 * 86400 } else { now },
                subject: format!("Receipt {uid}"),
                ..Default::default()
            })
            .collect();
        let inserted = db
            .insert_messages(fluxmail_proto::MailboxId::new(1), messages)
            .unwrap();
        let updates = inserted
            .added
            .iter()
            .map(|row| {
                (
                    row.id,
                    MessageRecord::default(),
                    MessageRecord {
                        expense: Some(Expense {
                            number: format!("R{}", row.id.get()),
                            currency: "USD".into(),
                            hundredths: Some(100),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 252);
        assert!(db.replace_message_records(&updates).unwrap());
    });
    on_host_event("refresh-between-receipt-pages", move |data| {
        let (path, edit_on, target, announce) = serde_json::from_value(data.clone()).unwrap();
        CHANGE.replace(Some(Change {
            store,
            path,
            edit_on,
            announce,
            target,
            reads: 0,
        }));
    });
}

#[test]
fn the_monthly_claim_rechecks_an_earlier_page_but_tolerates_unrelated_mail() {
    // Interleave an edit in the first check, then separately during
    // its retry. Also change an older receipt to use the same number.
    // In the last run unrelated mail arrives on both reads.
    for (edit_on, id) in [(1, 252), (2, 252), (2, 253), (1, 2), (0, 252)] {
        let target = MessageId::new(id);
        let dir = tempdir().unwrap();
        let path = dir.path().join("fluxmail.sqlite");
        let mut app = start(dir.path());
        update(&mut app, "first", "Ada");
        app.send_host_event("receipts-for-this-month", json!(path))
            .unwrap();
        app.press("role:button[Mail organizer]").unwrap();
        app.press("role:button[Receipts]").unwrap();
        app.wait_for("id:organizer-rows >> text:/R252/").unwrap();
        app.press("role:button[Review month]").unwrap();
        app.wait_for("All entries · 251").unwrap();
        let receipt = "id:finance-month-list >> label:Select R252";
        app.wait_for(receipt).unwrap();
        app.press(receipt).unwrap();
        app.press("role:button[Expense claim]").unwrap();
        app.wait_for("role:button[From ada@example.org]").unwrap();
        app.wait_for("text:/USD 1.00/").unwrap();
        app.send_host_event(
            "refresh-between-receipt-pages",
            json!((&path, edit_on, target, true)),
        )
        .unwrap();
        app.press("role:button[Open draft]").unwrap();
        if edit_on != 0 {
            app.wait_for(
                "Receipts or matching numbers changed. Review the refreshed list and try again.",
            )
            .unwrap();
            assert!(!app.screen().matches("label:To").unwrap());
            let updated = SqliteStorage::open(&path)
                .unwrap()
                .message_record(target)
                .unwrap()
                .unwrap();
            let receipt = updated.expense.unwrap();
            assert_eq!(receipt.hundredths, Some(900));
            assert_eq!(receipt.number, "R252");
        } else {
            app.wait_for("label:To").unwrap();
            assert_eq!(app.screen().input_text("label:To").unwrap(), Some(""));
        }
        assert!(
            SqliteStorage::open(&path)
                .unwrap()
                .outbox(None)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn opening_a_month_rechecks_changes_that_did_not_emit_an_event() {
    for id in [252, 253] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("fluxmail.sqlite");
        let mut app = start(dir.path());
        update(&mut app, "first", "Ada");
        app.send_host_event("receipts-for-this-month", json!(path))
            .unwrap();
        app.press("role:button[Mail organizer]").unwrap();
        app.press("role:button[Receipts]").unwrap();
        app.wait_for("id:organizer-rows >> text:/R252/").unwrap();
        app.send_host_event(
            "refresh-between-receipt-pages",
            json!((&path, 1, MessageId::new(id), false)),
        )
        .unwrap();
        app.press("role:button[Review month]").unwrap();
        app.wait_for(
            "Receipts or matching numbers changed. Review the refreshed list and try again.",
        )
        .unwrap();
        assert!(!app.screen().matches("id:finance-month-list").unwrap());
    }
}
