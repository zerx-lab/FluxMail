//! cargo test --release -p fluxmail-store-sqlite --lib attachment_results::benchmark::catalog_pages -- --exact --ignored --nocapture
//! Warm Storage calls (including worker dispatch and summary hydration), not MIME indexing or cold I/O.

use std::time::{Duration, Instant};

use fluxmail_engine::Storage;
use fluxmail_proto::{
    AccountId, AttachmentCategory, AttachmentFilter, AttachmentLocation, AttachmentOrder,
    AttachmentResults,
};
use rusqlite::Connection;

use super::{Statements, page_statement};
use crate::db::{column, query};
use crate::{SchemaMode, SqliteStorage, Worker, migrate};

const PAGE: u32 = 50;

// Seed the migrated tables in one transaction. Keep the real visibility triggers,
// date ties, mixed mailbox roles, sibling expansion and decoded cache joins.
fn seed(db: &Connection, rows: u32) {
    db.execute_batch(&format!(
        r#"BEGIN;
        INSERT INTO accounts (id, display_name, address) VALUES
            (1, 'Work', 'work@example.org'), (2, 'Home', 'home@example.org');
        INSERT INTO mailboxes (id, account_id, remote, path, role) VALUES
            (1, 1, 'Inbox', '["Inbox"]', 'inbox'), (2, 2, 'Inbox', '["Inbox"]', 'inbox'),
            (3, 1, 'Sent', '["Sent"]', 'sent'), (4, 2, 'Sent', '["Sent"]', 'sent');
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n < {rows})
        INSERT INTO messages (id, mailbox_id, uid, subject, sender, recipients, date,
                              seen, flagged, answered, draft, size, has_attachments)
        SELECT n, (n-1)%4+1, n, 'Quarterly review ' || n,
               json_object('address', CASE WHEN n%5=1 THEN 'finance@example.org' ELSE 'team@example.org' END),
               '[{{"address":"review@example.org"}}]', 1700000000 + (n/3)*600,
               n%2, 0, 0, 0, 50000 + ({rows}+1-n)*1024, 1 FROM ids;
        UPDATE attachment_index SET pending = 0, listed = 1, file_count = 1 + (message_id%3=0),
            context = (SELECT lower(subject) || char(10) || json_extract(sender,'$.address')
                       || char(10) || 'review@example.org' FROM messages WHERE id = attachment_index.message_id);
        INSERT INTO attachment_files (message_id, ordinal, part, name, mime_type, size,
                                      inline, local, category, search)
        SELECT id, 0, '2', 'Report-' || id || '.pdf', 'application/pdf', 4096 + ({rows}+1-id)*1024,
               0, id%7=0, 1, 'report-' || id || '.pdf' FROM messages
        UNION ALL
        SELECT id, 1, '3', 'Chart.png', 'image/png', 32768,
               0, id%7=0, 2, 'chart.png' FROM messages WHERE id%3=0;
        INSERT INTO message_parts (message_id, part, data)
            SELECT id, '2', zeroblob(2048) FROM messages WHERE id%10=0;
        INSERT INTO attachment_pins (message_id, part)
            SELECT id, '2' FROM messages WHERE id%20=0;
        INSERT INTO attachment_recent (message_id, part, sequence)
            SELECT id, '3', (SELECT revision FROM attachment_revision) - id/3
            FROM messages WHERE id%3=0 AND id<=150;"#
    ))
    .unwrap();
    crate::attachment_index::backfill_contacts(db).unwrap();
    db.execute_batch("COMMIT").unwrap();
}

// Derive expected matches independently of the SQL, including files vs groups.
fn check(page: &AttachmentResults, rows: u32, filter: &AttachmentFilter, offset: u32) {
    let matches = |id: u32| {
        let sibling = id.is_multiple_of(3);
        if filter.recent {
            (false, sibling && id <= 150)
        } else if filter.local_only {
            let local = id.is_multiple_of(7);
            (local || id.is_multiple_of(10), sibling && local)
        } else if filter.account.is_some() {
            (id % 20 == 1, false)
        } else {
            (true, sibling)
        }
    };
    let mut total = 0;
    let mut groups = 0;
    let mut actual = page.groups.iter();
    for n in 1..=rows {
        let id = if filter.recent || filter.sort == AttachmentOrder::Largest {
            n
        } else {
            rows + 1 - n
        };
        let (pdf, image) = matches(id);
        if !pdf && !image {
            continue;
        }
        total += u32::from(pdf) + u32::from(image);
        groups += 1;
        if groups <= offset || groups > offset + PAGE {
            continue;
        }
        let hit = actual.next().unwrap();
        assert_eq!(hit.group.message.id.get(), i64::from(id));
        assert_eq!(hit.sent, matches!(id % 4, 0 | 3));
        assert_eq!(
            hit.group.attachments.len(),
            1 + usize::from(id.is_multiple_of(3))
        );
        let parts = hit.matched.iter().map(|p| p.0.as_str());
        assert!(parts.eq(pdf.then_some("2").into_iter().chain(image.then_some("3"))));
        assert_eq!(!hit.retained.is_empty(), id.is_multiple_of(20));
        if id.is_multiple_of(10) {
            let cached = hit.group.attachments.first().unwrap();
            assert_eq!(cached.location, AttachmentLocation::Cached);
            assert_eq!(cached.size, 2048);
        }
    }
    assert!(actual.next().is_none());
    assert_eq!(page.total, total);
    assert_eq!(page.next, (groups > offset + PAGE).then_some(offset + PAGE));
    assert_eq!(page.incomplete, 0);
}

fn plan(store: &SqliteStorage, filter: &AttachmentFilter, offset: u32) -> String {
    let Statements {
        page: sql, values, ..
    } = page_statement(filter, offset, PAGE, None).unwrap();
    store
        .worker
        .run(move |db| {
            let rows = query(db, &format!("EXPLAIN QUERY PLAN {sql}"), values)?;
            let mut details = Vec::new();
            for row in rows {
                let detail = column::<String>(&row, "detail")?;
                if detail.starts_with("SCAN ")
                    || detail.starts_with("MATERIALIZE ")
                    || detail.starts_with("USE TEMP ")
                    || detail.contains("attachment_ready")
                {
                    details.push(detail);
                }
            }
            Ok(details.join("; "))
        })
        .unwrap()
}

#[test]
#[ignore = "opt-in catalog query timings and query plans"]
#[expect(
    clippy::disallowed_methods,
    reason = "measure elapsed time only in this benchmark"
)]
fn catalog_pages() {
    for rows in [1_000, 10_000] {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Connection::open(dir.path().join("catalog.sqlite")).unwrap();
        migrate::prepare(&mut db, migrate::MIGRATIONS, None).unwrap();
        seed(&db, rows);
        let store = SqliteStorage {
            restored_alarm: false,
            worker: Worker::start(db, SchemaMode::Migrate).unwrap(),
        };
        let filtered = AttachmentFilter {
            account: Some(AccountId::new(1)),
            sent: Some(false),
            from: Some("Finance@".into()),
            query: "quarterly report".into(),
            kind: AttachmentCategory::Document,
            extension: Some("pdf".into()),
            min_size: Some(4096),
            sort: AttachmentOrder::Largest,
            ..Default::default()
        };
        let local = AttachmentFilter {
            local_only: true,
            ..Default::default()
        };
        let recent = AttachmentFilter {
            recent: true,
            ..Default::default()
        };
        for (case, filter, offset) in [
            ("first", AttachmentFilter::default(), 0),
            ("deep", AttachmentFilter::default(), rows - PAGE),
            ("filtered-largest", filtered, 0),
            ("local", local, 0),
            ("recent", recent, 0),
        ] {
            let read = || store.attachment_results(&filter, offset, PAGE).unwrap();
            let warm = read();
            check(&warm, rows, &filter, offset);
            let mut samples = [Duration::ZERO; 7];
            for sample in &mut samples {
                let start = Instant::now();
                let result = read();
                *sample = start.elapsed();
                assert_eq!(result, warm);
            }
            samples.sort_unstable();
            eprintln!(
                "messages={rows} case={case} offset={offset} total={} warm_median_7={:?} plan={}",
                warm.total,
                samples[3],
                plan(&store, &filter, offset)
            );
        }
    }
}
