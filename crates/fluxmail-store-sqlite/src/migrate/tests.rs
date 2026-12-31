use std::fs;
use std::path::Path;

use fluxmail_engine::{InvitationRecord, Storage, StorageError};
use fluxmail_proto::{AccountId, Auth, Endpoint, ImapSettings, Security, ServerSettings};
use rusqlite::Connection;

use super::*;
use crate::SqliteStorage;
use crate::db::backend;
use crate::worker::Worker;

/// Tables, indexes and their SQL as the database holds them.
fn schema_of(worker: &Worker) -> BTreeMap<String, String> {
    worker.run(|db| snapshot(db).map_err(backend)).unwrap()
}

/// A file at schema version 1 as the released build wrote it, holding one
/// account.
fn version_one(path: &Path) {
    let connection = Connection::open(path).unwrap();
    connection.execute_batch(MIGRATIONS[0]).unwrap();
    connection
        .execute(
            "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
            [],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 1).unwrap();
}

#[test]
fn mail_sync_time_survives_reopening_and_clears_when_reconfiguring_the_account() {
    use fluxmail_proto::SearchScope;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    version_one(&path);
    let id = AccountId::new(1);
    let scope = SearchScope::Account(id);
    let mut db = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    assert_eq!(db.local_mail_coverage(scope).unwrap().last_sync, None);
    db.record_mail_sync(id, 1_800_000_000).unwrap();
    drop(db);
    let mut db = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    assert_eq!(
        db.local_mail_coverage(scope).unwrap().last_sync,
        Some(1_800_000_000)
    );
    assert_eq!(
        db.local_mail_coverage(SearchScope::All).unwrap().last_sync,
        None
    );
    db.set_account_settings(id, &imap_settings())
        .unwrap()
        .unwrap();
    assert_eq!(db.local_mail_coverage(scope).unwrap().last_sync, None);
}

fn user_version_of(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn object_exists(path: &Path, name: &str) -> bool {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        > 0
}

#[test]
fn office_upgrade_preserves_pending_and_parked_reminders_in_the_release_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("office.sqlite");
    let kept = MIGRATIONS
        .iter()
        .position(|&step| step == KEPT_RECORDS_STEP)
        .unwrap();
    {
        let mut db = Connection::open(&path).unwrap();
        db.pragma_update(None, "foreign_keys", "ON").unwrap();
        prepare(&mut db, MIGRATIONS.get(..=kept).unwrap(), Some(&path)).unwrap();
        db.execute_batch(
            r#"INSERT INTO accounts (id, display_name, address, opened_mailbox)
                   VALUES (1, 'Ada', 'ada@example.org', 'shared');
               INSERT INTO mailboxes (id, account_id, remote, path, role)
                   VALUES (1, 1, 'Sent', '["Sent"]', 'sent');
               INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen,
                                     flagged, answered, draft, size)
                   VALUES (1, 1, 1, 'Review', '[]', 10, 1, 0, 0, 0, 42);
               INSERT INTO reply_reminders (message_id, account_id, due, fired)
                   VALUES (1, 1, 7000, 0);
               INSERT INTO parked_messages
                   (account_id, opened, folder, remote_id, sender, date, tags, reminder_due, reminder_fired)
                   VALUES (1, 'other', 'Sent', 'old', 'ada@example.org', 2, '[]', 3000, 1);"#,
        )
        .unwrap();
    }
    // No debug schema sync. The second open exercises the already upgraded file.
    for _ in 0..2 {
        let db = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
        let pending = db.reply_reminders().unwrap();
        assert_eq!(pending.len(), 1);
        let reminder = pending.first().unwrap();
        assert_eq!(reminder.due, 7000);
        assert!(!reminder.fired);
        assert!(db.required_replies(reminder.message).unwrap().is_empty());
        drop(db);
        let sql = Connection::open(&path).unwrap();
        let parked: (i64, bool, Option<String>) = sql
            .query_row(
                "SELECT reminder_due, reminder_fired, required_replies
             FROM parked_messages WHERE opened = 'other'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(parked, (3000, true, None));
        assert_eq!(sql.query_row(
            "SELECT (SELECT count(*) FROM calendar_holds) + (SELECT count(*) FROM merge_deliveries)",
            [], |row| row.get::<_,i64>(0)
        ).unwrap(), 0);
    }
}

#[test]
fn calendars_from_the_kept_records_release_stay_opaque_on_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("calendar.sqlite");
    let last = MIGRATIONS
        .iter()
        .position(|&sql| sql == KEPT_RECORDS_STEP)
        .unwrap();
    let released = MIGRATIONS.get(..=last).unwrap_or_default();
    let mut db = Connection::open(&path).unwrap();
    prepare(&mut db, released, Some(&path)).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('calendar_events') WHERE name = 'transparent'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    db.execute(
        "INSERT INTO calendar_events (
        calendar_id, uid, summary, start_json, end_json, start_seconds, end_seconds,
        exdates, overrides, status, organizer, attendees, reminders, created, updated
    ) VALUES (1, 'legacy', 'Birthday', '{}', '{}', 0, 3600, '[]', '[]', 'confirmed',
        'null', '[]', '[]', 0, 0)",
        [],
    )
    .unwrap();
    prepare(&mut db, MIGRATIONS, Some(&path)).unwrap();
    let row: (String, bool) = db
        .query_row(
            "SELECT summary, transparent FROM calendar_events WHERE uid = 'legacy'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("Birthday".to_owned(), false));
}

/// Fails the build of anyone who edits an entity and forgets the migration
/// step that makes the same change: the entities are what the code reads
/// and writes, the steps are what ships.
#[test]
fn migrations_produce_the_entity_schema() {
    let storage = SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap();

    let (before, after) = storage
        .worker
        .run(|db| {
            let before = snapshot(db).map_err(backend)?;
            db.get_schema_registry(crate::ENTITY_PREFIX)
                .sync(db)
                .map_err(backend)?;
            Ok((before, snapshot(db).map_err(backend)?))
        })
        .unwrap();

    let changes = changes(&before, &after);
    assert!(
        changes.is_empty(),
        "the entities want a schema the migrations do not produce; append a step to \
         MIGRATIONS for: {changes:#?}"
    );
}

fn imap_settings() -> ServerSettings {
    ServerSettings::Imap(ImapSettings {
        incoming: Endpoint {
            host: "imap.example.com".to_owned(),
            port: 993,
            security: Security::Tls,
        },
        outgoing: Endpoint {
            host: "smtp.example.com".to_owned(),
            port: 587,
            security: Security::StartTls,
        },
        username: "ada".to_owned(),
        auth: Auth::Password,
        sieve: None,
    })
}

#[test]
fn mark_upgrade_preserves_unscoped_rows_without_assigning_them_to_a_delegate() {
    let step = MIGRATIONS
        .iter()
        .position(|sql| *sql == DELEGATED_MARKS_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.pragma_update(None, "foreign_keys", "ON").unwrap();
    prepare(&mut db, MIGRATIONS.split_at(step).0, None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address, opened_mailbox)
             VALUES (1, 'Ada', 'ada@example.org', 'team'), (2, 'Li', 'li@example.org', NULL);
         INSERT INTO kept_marks
             (account_id, link, sender, date, thread, pinned, set_aside, muted, screening)
             VALUES (1, 'old', 'eve@example.org', 3, 1, 1, 1, 1, 0),
                    (2, 'old', 'eve@example.org', 3, 2, 1, 1, 1, 0);
         INSERT INTO parked_messages
             (account_id, opened, folder, remote_id, sender, date, tags, reminder_due, reminder_fired)
             VALUES (1, 'other', 'Inbox', 'm1', 'eve@example.org', 3, '[]', 8000, 1);",
    )
    .unwrap();
    prepare(&mut db, MIGRATIONS, None).unwrap();
    db.execute_batch(
        "INSERT INTO kept_marks
             (account_id, link, sender, date, thread, pinned, set_aside, muted, screening)
             VALUES (1, 'new', 'eve@example.org', 6, 3, 1, 1, 1, 0),
                    (2, 'new', 'eve@example.org', 6, 4, 1, 1, 1, 0);",
    )
    .unwrap();
    let scoped = db
        .prepare("SELECT opened FROM kept_marks WHERE set_aside = 1 ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get::<_, Option<String>>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(scoped, [None, None, Some("team".to_owned()), None]);
    assert_eq!(
        db.query_row(
            "SELECT reminder_due FROM parked_messages
             WHERE opened = 'other' AND reminder_fired = 1
               AND pinned = 0 AND set_aside = 0 AND muted = 0 AND screening = 0",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        8000
    );
}

#[test]
fn calendar_parking_upgrade_preserves_the_current_mailbox_and_all_invitation_fields() {
    let step = MIGRATIONS
        .iter()
        .position(|s| *s == CALENDAR_PARKING_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.pragma_update(None, "foreign_keys", "ON").unwrap();
    prepare(&mut db, MIGRATIONS.split_at(step).0, None).unwrap();
    db.execute_batch(
        r#"INSERT INTO accounts (id, display_name, address, opened_mailbox)
              VALUES (1, 'Ada', 'ada@example.org', 'shared');
           INSERT INTO calendars (id, name, color, kind, account_id, enabled, read_only)
              VALUES (5, 'Shared', '"blue"', 'invitations', 1, 0, 1);
           INSERT INTO invitations
              (account_id, uid, instance, sequence, cancelled, organizer, response, attendees,
               sent_by, stamp, sender, organizer_proof)
              VALUES (1, 'recurring', 'second', 6, 0, 'ada@example.org', 'accepted', '[]',
                      'host@example.org', 100, 'calendar@example.org', '{"evidence":true}'),
                     (1, 'recurring', '', 5, 1, NULL, NULL, '[]', NULL, NULL, NULL, NULL);"#,
    )
    .unwrap();
    prepare(&mut db, MIGRATIONS, None).unwrap();
    let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(
        count(
            "SELECT count(*) FROM calendars WHERE id=5 AND parking=0 AND enabled=0 AND read_only=1"
        ),
        1
    );
    assert_eq!(
        count(
            r#"SELECT count(*) FROM invitations WHERE account_id=1 AND parking=0 AND uid='recurring'
               AND ((instance='second' AND sequence=6 AND cancelled=0 AND organizer='ada@example.org'
                       AND response='accepted' AND attendees='[]' AND sent_by='host@example.org'
                       AND stamp=100 AND sender='calendar@example.org' AND organizer_proof='{"evidence":true}')
                 OR (instance='' AND sequence=5 AND cancelled=1 AND organizer_proof IS NULL))"#
        ),
        2
    );
    db.execute_batch("DELETE FROM accounts WHERE id=1").unwrap();
    assert_eq!(count("SELECT count(*) FROM invitations"), 0);
}

#[test]
fn one_click_migration_keeps_latest_success_per_list_until_account_removal() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("CREATE TABLE subscription_requests"))
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.pragma_update(None, "foreign_keys", "ON").unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    db.execute_batch(
        r#"INSERT INTO accounts (id, display_name, address, opened_mailbox)
               VALUES (1, 'Ada', 'ada@example.org', 'shared'), (2, 'Bob', 'bob@example.org', NULL);
           INSERT INTO mailboxes (id, account_id, remote, path, role)
               VALUES (1, 1, 'Inbox', '["Inbox"]', 'inbox'), (2, 2, 'Inbox', '["Inbox"]', 'inbox');
           INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen, flagged,
                                 answered, draft, size, has_attachments, sender, list_id)
               VALUES (1, 1, 1, '', '[]', 1, 0, 0, 0, 0, 1, 0, '{"address":" News@EXAMPLE.ORG "}', ' Daily '),
                      (2, 1, 2, '', '[]', 2, 0, 0, 0, 0, 1, 0, '{"address":"news@example.org"}', 'daily'),
                      (3, 1, 3, '', '[]', 3, 0, 0, 0, 0, 1, 0, NULL, 'daily'),
                      (4, 2, 1, '', '[]', 4, 0, 0, 0, 0, 1, 0, '{"address":"news@example.org"}', NULL);
           INSERT INTO unsubscribe_requests (message_id, requested_at)
               VALUES (1, 52), (2, 46), (3, 90), (4, 74);"#,
    )
    .unwrap();
    prepare(&mut db, MIGRATIONS, None).unwrap();
    db.execute_batch("DELETE FROM messages").unwrap();
    let rows = db
        .prepare("SELECT account_id, opened, sender, list_id, requested_at FROM subscription_requests ORDER BY account_id")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                r.get::<_, String>(3)?, r.get::<_, i64>(4)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (
                1,
                "shared".into(),
                "news@example.org".into(),
                "daily".into(),
                52
            ),
            (
                2,
                String::new(),
                "news@example.org".into(),
                String::new(),
                74
            ),
        ]
    );
    db.execute_batch("DELETE FROM accounts").unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM subscription_requests", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn full_database_rolls_back_the_pin_together_with_its_bytes() {
    let mut storage = SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap();
    storage.worker.run(|db| {
        db.execute_unprepared(
            r#"INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
               INSERT INTO mailboxes (id, account_id, remote, path, role)
                 VALUES (1, 1, 'Inbox', '["Inbox"]', 'inbox');
               INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen, flagged,
                                     answered, draft, size, has_attachments)
                 VALUES (1, 1, 1, 'Document', '[]', 10, 0, 0, 0, 0, 8, 1);
               UPDATE attachment_index SET pending = 0, listed = 1, file_count = 1 WHERE message_id = 1;
               INSERT INTO attachment_files VALUES
                 (1, 0, '1', 'a.txt', 'text/plain', 3, NULL, 0, 0, 1, 'a.txt');
               PRAGMA max_page_count = 1;"#,
        ).map_err(backend)?;
        Ok(())
    }).unwrap();
    let message = fluxmail_proto::MessageId::new(1);
    let source = fluxmail_proto::AttachmentRef {
        message,
        generation: storage.attachment_generation(message).unwrap().unwrap(),
        part: fluxmail_proto::PartId("1".into()),
    };
    assert!(matches!(
        storage.retain_attachment(&source, Some(&vec![0; 1024 * 1024])),
        Err(StorageError::Full)
    ));
    assert!(!storage.part_cached(message, &source.part).unwrap());
    let pins = storage
        .worker
        .run(|db| {
            crate::db::query(db, "SELECT 1 FROM attachment_pins", vec![]).map(|rows| rows.len())
        })
        .unwrap();
    assert_eq!(pins, 0);
}

#[test]
fn attachment_catalog_upgrade_queues_only_visible_candidates_including_old_imap_negatives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let step = MIGRATIONS
        .iter()
        .position(|sql| sql.contains("CREATE TABLE attachment_index"))
        .unwrap();
    {
        let mut db = Connection::open(&path).unwrap();
        prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
        db.execute_batch(
            "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
             INSERT INTO mailboxes (id, account_id, remote, path, role)
                VALUES (1, 1, 'Inbox', '[\"Inbox\"]', 'inbox'), (2, 1, 'All', '[\"All\"]', 'all');
             INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen, flagged,
                                   answered, draft, size, has_attachments, email_id)
                VALUES (1, 1, 1, 'Unknown', '[]', 10, 0, 0, 0, 0, 8, NULL, 'x'),
                       (2, 1, 2, 'No files', '[]', 30, 0, 0, 0, 0, 4, 0, NULL),
                       (3, 1, 3, 'Old tree', '[]', 20, 0, 0, 0, 0, 5, 0, NULL),
                       (4, 2, 4, 'Duplicate', '[]', 40, 0, 0, 0, 0, 8, 1, 'x');
             UPDATE messages SET snoozed_until = 1000 WHERE id = 2;
             INSERT INTO message_structures (message_id, structure) VALUES (3, X'616263');
             INSERT INTO message_bodies (message_id, raw) VALUES (1, X'66696C65');",
        )
        .unwrap();
        db.execute(
            "UPDATE accounts SET settings = ? WHERE id = 1",
            [serde_json::to_string(&imap_settings()).unwrap()],
        )
        .unwrap();
    }
    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let old = fluxmail_proto::MessageId::new(2);
    assert!(
        storage
            .attachment_pending(None, None, 10)
            .unwrap()
            .iter()
            .all(|m| m.id != old)
    );
    storage.set_snoozed(&[old], None).unwrap();
    let pending = storage.attachment_pending(None, None, 10).unwrap();
    assert_eq!(
        pending.iter().map(|m| m.id.get()).collect::<Vec<_>>(),
        [2, 3, 1]
    );
    assert_eq!(storage.message_structure(pending[0].id).unwrap(), None);
    assert_eq!(
        storage.message_structure(pending[1].id).unwrap().unwrap(),
        b"abc"
    );
    assert_eq!(
        storage.message_body(pending[2].id).unwrap().unwrap(),
        b"file"
    );
}

#[test]
fn archive_releases_and_record_previews_at_overlapping_versions_keep_their_data() {
    let version = |step| MIGRATIONS.iter().position(|sql| *sql == step).unwrap() + 1;
    let release = version(ATTACHMENT_ARCHIVE_FILES_STEP);
    let last_preview = version(CALENDAR_SOURCE_LINKS_STEP) - 2;
    for (preview, count) in [
        (false, release),
        (true, release - 1),
        (true, release),
        (true, last_preview),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.sqlite");
        let steps: Vec<_> = MIGRATIONS
            .iter()
            .copied()
            .filter(|&sql| {
                !preview || !matches!(sql, ATTACHMENT_ARCHIVE_STEP | ATTACHMENT_ARCHIVE_FILES_STEP)
            })
            .take(count)
            .collect();
        let mut db = Connection::open(&path).unwrap();
        prepare(&mut db, &steps, None).unwrap();
        db.execute_batch(
            r#"INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
               INSERT INTO mailboxes (id, account_id, remote, path, role)
                   VALUES (1, 1, 'Inbox', '["Inbox"]', 'inbox');
               INSERT INTO messages (id, mailbox_id, uid, subject, recipients, cc,
                                     date, seen, flagged, answered, draft, size)
                   VALUES (1, 1, 1, 'Minutes', '[]', '[]', 20, 0, 0, 0, 0, 8);"#,
        )
        .unwrap();
        let (insert, read) = if preview {
            (
                r#"INSERT INTO message_records (message_id, record)
                   VALUES (1, '{"note":"Budget"}');"#,
                "SELECT json_extract(record, '$.note') FROM message_records WHERE message_id = 1",
            )
        } else {
            (
                "INSERT INTO attachment_archive (id, account_id, mailbox_id, remote, date, subject,
                        sender, recipients, context, sender_search, recipients_search, file_count)
                    VALUES (1, 1, 1, '2', 1, 'Budget', 'null', '[]', '', '', '', 1);
                 INSERT INTO attachment_archive_files VALUES
                    (1, 0, '1', 'report.txt', 'text/plain', 3, 0, 'report.txt');",
                "SELECT subject FROM attachment_archive AS a
                 JOIN attachment_archive_files AS f ON f.archive_id = a.id WHERE f.name = 'report.txt'",
            )
        };
        db.execute_batch(insert).unwrap();
        let original = user_version(&db).unwrap();
        assert_eq!(original, i64::try_from(count).unwrap());
        prepare(&mut db, MIGRATIONS, Some(&path)).unwrap();
        assert_eq!(
            user_version(&db).unwrap(),
            i64::try_from(MIGRATIONS.len()).unwrap()
        );
        for table in [
            "attachment_archive_files",
            "message_records",
            "calendar_source_links",
        ] {
            assert!(object_exists(&path, table), "{table}");
        }

        let backup = backup_path(&path, original);
        assert_eq!(user_version_of(&backup), original);
        assert_eq!(object_exists(&backup, "message_records"), preview);
        assert_eq!(object_exists(&backup, "attachment_archive_files"), !preview);
        for db in [db, Connection::open(&backup).unwrap()] {
            let value: String = db.query_row(read, [], |row| row.get(0)).unwrap();
            assert_eq!(value, "Budget");
            let subject: String = db
                .query_row("SELECT subject FROM messages WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(subject, "Minutes");
        }
    }
}

#[test]
fn attachment_usage_upgrade_preserves_reader_listings_and_backfills_contacts_without_rescan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let step = MIGRATIONS
        .iter()
        .position(|sql| *sql == ATTACHMENT_USAGE_STEP)
        .unwrap();
    {
        let mut db = Connection::open(&path).unwrap();
        prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
        db.execute_batch(
            r#"INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
               INSERT INTO mailboxes (id, account_id, remote, path, role)
                 VALUES (1, 1, 'Inbox', '["Inbox"]', 'inbox');
               INSERT INTO messages (id, mailbox_id, uid, remote_id, subject, sender, recipients, cc,
                                     date, seen, flagged, answered, draft, size, has_attachments)
                 VALUES (1, 1, 1, 'gmail-1', 'Document', '{"name":"ÉVA","address":"eva@example.com"}',
                         '[{"name":"Bob","address":"bob@example.com"}]',
                         '[{"name":"ÅSA","address":"asa@example.com"}]', 10, 0, 0, 0, 0, 8000000, 1),
                        (2, 1, 2, 'gmail-2', 'Pending', NULL, '[]', '[]', 20, 0, 0, 0, 0, 8, 1);
               INSERT INTO message_parts (message_id, part, data) VALUES (1, '1', X'616263');
               UPDATE attachment_index SET pending = 0, listed = 1, file_count = 1 WHERE message_id = 1;
               INSERT INTO attachment_files VALUES
                 (1, 0, '1', 'a.txt', 'text/plain', 3, NULL, 0, 0, 1, 'a.txt');"#,
        )
        .unwrap();
        let settings = ServerSettings::Gmail(fluxmail_proto::GmailSettings::default());
        db.execute(
            "UPDATE accounts SET settings = ? WHERE id = 1",
            [serde_json::to_string(&settings).unwrap()],
        )
        .unwrap();
    }
    let db = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let pending = db.attachment_pending(None, None, 10).unwrap();
    assert_eq!(pending.iter().map(|m| m.id.get()).collect::<Vec<_>>(), [2]);
    let message = fluxmail_proto::MessageId::new(1);
    let part = fluxmail_proto::PartId("1".into());
    assert_eq!(db.message_part(message, &part).unwrap().unwrap(), b"abc");
    for recipient in ["bob@example.com", "åsa"] {
        let filter = fluxmail_proto::AttachmentFilter {
            from: Some("éva".into()),
            to: Some(recipient.into()),
            local_only: true,
            ..Default::default()
        };
        let page = db.attachment_results(&filter, 0, 10).unwrap();
        assert_eq!(page.total, 1);
        assert!(page.groups[0].retained.is_empty());
    }
}

#[test]
fn the_sender_of_an_invitation_is_kept_whether_or_not_an_earlier_build_added_it() {
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == INVITATION_SENDER_STEP)
        .unwrap();
    for added in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fluxmail.sqlite");
        {
            let mut db = Connection::open(&path).unwrap();
            prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
            if added {
                db.execute_batch("ALTER TABLE invitations ADD COLUMN sender TEXT;")
                    .unwrap();
            }
            db.execute_batch(
                "INSERT INTO accounts (id, display_name, address)
                    VALUES (1, 'Ada', 'ada@example.com');",
            )
            .unwrap();
        }
        let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
        let record = InvitationRecord {
            account: AccountId::new(1),
            uid: "weekly@example.org".to_owned(),
            instance: String::new(),
            sequence: 1,
            cancelled: false,
            organizer: Some("grace@example.org".to_owned()),
            sent_by: None,
            sender: Some("calendar@example.net".to_owned()),
            stamp: Some(10),
            response: None,
            attendees: Vec::new(),
        };
        assert!(storage.put_invitation(&record).unwrap());
        assert_eq!(
            storage
                .invitation(record.account, &record.uid, "")
                .unwrap()
                .as_ref(),
            Some(&record)
        );
    }
}

#[test]
fn nullable_attachment_migration_preserves_legacy_bits_and_message_bodies() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == ATTACHMENT_FLAGS_STEP)
        .unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
         INSERT INTO mailboxes (id, account_id, remote, path, role)
            VALUES (1, 1, 'Inbox', '[\"Inbox\"]', 'inbox');
         INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date,
                               seen, flagged, answered, draft, size, has_attachments)
            VALUES (1, 1, 1, 'Has files', '[]', 1, 0, 0, 0, 0, 8, 1),
                   (2, 1, 2, 'No files', '[]', 2, 0, 0, 0, 0, 4, 0);
         INSERT INTO message_bodies (message_id, raw) VALUES (1, X'66696C65');",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();
    db.execute(
        "INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date,
                               seen, flagged, answered, draft, size)
         VALUES (3, 1, 3, 'Metadata only', '[]', 3, 0, 0, 0, 0, 2)",
        [],
    )
    .unwrap();
    for (id, expected) in [(1, Some(true)), (2, Some(false)), (3, None)] {
        let stored: Option<bool> = db
            .query_row(
                "SELECT has_attachments FROM messages WHERE id = ?",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, expected);
    }
    let raw: Vec<u8> = db
        .query_row(
            "SELECT raw FROM message_bodies WHERE message_id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw.as_slice(), b"file");
}

#[test]
fn contact_migration_recovers_details_and_group_members_from_saved_cards() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == CONTACT_FIELDS_STEP)
        .unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    for (uid, vcard) in [
        (
            "abc",
            "BEGIN:VCARD\nVERSION:4.0\nUID:abc\nFN:Ada\nNICKNAME:Enchantress\nEND:VCARD\n",
        ),
        (
            "team",
            "BEGIN:VCARD\nVERSION:4.0\nUID:team\nFN:Team\nKIND:group\nMEMBER:urn:uuid:abc\nEND:VCARD\n",
        ),
    ] {
        db.execute(
            "INSERT INTO contacts (uid, name, emails, phones, organization, notes, search,
                 collected, uses, addressbook, vcard, state)
             VALUES (?1, '', '[]', '[]', '', '', '', 0, 0, '', ?2, 'clean')",
            [uid, vcard],
        )
        .unwrap();
    }

    prepare(&mut db, MIGRATIONS, None).unwrap();
    let nickname: String = db
        .query_row(
            "SELECT json_extract(details, '$.nickname') FROM contacts
         WHERE instr(search, 'enchantress') > 0 AND members IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(nickname, "Enchantress");
    let member: String = db
        .query_row(
            "SELECT json_extract(members, '$[0]') FROM contacts WHERE uid = 'team'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(member, "abc");
}

#[test]
fn calendar_source_links_never_guess_old_mail_and_expire_with_the_event() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == CALENDAR_SOURCE_LINKS_STEP)
        .unwrap();
    prepare(&mut db, MIGRATIONS.split_at(step).0, None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.org');
         INSERT INTO calendars (id, name, color, kind, account_id, enabled, read_only)
             VALUES (2, 'Meetings', 'blue', 'invitations', 1, 1, 1);
         INSERT INTO calendar_events
             (id, calendar_id, uid, summary, start_json, end_json, start_seconds, end_seconds,
              exdates, overrides, status, organizer, attendees, reminders, message_id, created, updated)
             VALUES (3, 2, 'weekly', 'Review', '{}', '{}', 100, 200,
                     '[]', '[]', 'confirmed', 'null', '[]', '[]', 7, 1, 1);",
    ).unwrap();
    prepare(&mut db, MIGRATIONS, None).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM calendar_source_links", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 0);
    let plan: String = db
        .query_row(
            "EXPLAIN QUERY PLAN SELECT event_id FROM calendar_source_links
         WHERE account_id = 1 AND opened = 'team'",
            [],
            |row| row.get(3),
        )
        .unwrap();
    assert!(plan.contains("calendar_source_links_by_mailbox"), "{plan}");
    db.pragma_update(None, "foreign_keys", true).unwrap();
    db.execute_batch(
        "INSERT INTO calendar_source_links (event_id, old_message_id, account_id, opened,
              folder, remote_id, sender, date)
         SELECT id, message_id, 1, 'team', 'inbox', 'm7', 'guest@example.org', 50
             FROM calendar_events WHERE id = 3;",
    )
    .unwrap();
    assert_eq!(count(), 1);
    db.execute("DELETE FROM calendar_events WHERE id = 3", [])
        .unwrap();
    assert_eq!(count(), 0);
}

#[test]
fn department_migration_indexes_saved_units_without_overwriting_local_edits() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == CONTACT_DEPARTMENT_STEP)
        .unwrap();
    prepare(&mut db, MIGRATIONS.split_at(step).0, None).unwrap();
    let card = "BEGIN:VCARD\nVERSION:4.0\nFN:Ada\nORG:Acme\\; Inc;R&D\\; Labs;West\nEND:VCARD\n";
    for (uid, text, details) in [
        ("ada", card, r#"{"title":"Lead","extra":3}"#),
        ("edited", card, r#"{"department":"Local"}"#),
        ("broken", "not a card", "{}"),
    ] {
        db.execute(
            "INSERT INTO contacts (uid, name, emails, phones, organization, notes, search,
                 collected, uses, addressbook, vcard, state, details)
             VALUES (?1, 'Ada', '[]', '[]', 'Acme; Inc', '', 'ada', 0, 0, '', ?2, 'modified', ?3)",
            [uid, text, details],
        )
        .unwrap();
    }
    prepare(&mut db, MIGRATIONS, None).unwrap();
    let matches: i64 = db
        .query_row(
            "SELECT count(*) FROM contacts WHERE
         (uid = 'ada' AND department = 'R&D; Labs' AND title = 'Lead'
          AND json_extract(details, '$.department') = 'R&D; Labs'
          AND json_extract(details, '$.title') = 'Lead' AND json_extract(details, '$.extra') = 3
          AND state = 'modified' AND search = 'ada' || char(10) || 'r&d; labs' AND vcard = ?1)
         OR (uid = 'edited' AND json_extract(details, '$.department') = 'Local' AND search = 'ada')
         OR (uid = 'broken' AND details = '{}' AND search = 'ada')",
            [card],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(matches, 3);
}

#[test]
fn directory_migration_projects_only_text_fields_and_keeps_unknown_details() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == CONTACT_DIRECTORY_STEP)
        .unwrap();
    prepare(&mut db, MIGRATIONS.split_at(step).0, None).unwrap();
    for (uid, details) in [
        (
            "valid",
            r#"{"title":"Engineer","department":"Lab","extra":"kept"}"#,
        ),
        ("empty", r#"{"department":""}"#),
        ("old", r#"{"title":"Designer"}"#),
        ("wrong", r#"{"department":[],"title":123}"#),
        ("broken", "broken"),
    ] {
        db.execute(
            "INSERT INTO contacts (uid, name, emails, phones, organization, notes, search,
                 collected, uses, addressbook, state, details)
             VALUES (?1, 'Ada', '[]', '[]', 'Acme', '', 'ada', 0, 0, '', 'clean', ?2)",
            [uid, details],
        )
        .unwrap();
    }
    prepare(&mut db, MIGRATIONS, None).unwrap();
    let projected: i64 = db
        .query_row(
            "SELECT count(*) FROM contacts WHERE
         (uid = 'valid' AND department = 'Lab' AND title = 'Engineer' AND details LIKE '%kept%')
         OR (uid = 'empty' AND department = '' AND title = '')
         OR (uid = 'old' AND department IS NULL AND title = 'Designer')
         OR (uid IN ('wrong', 'broken') AND department IS NULL AND title = '')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(projected, 5);
}

#[test]
fn generated_addresses_leave_the_collected_contacts_and_the_saved_ones_stay() {
    let mut db = Connection::open_in_memory().unwrap();
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == GENERATED_CONTACTS_STEP)
        .unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    let command = "1axcpq7nnr5bmlac4594-ada=example.com@lists.example";
    let random = "reply+550e8400-e29b-41d4-a716-446655440000@example.org";
    for (uid, address, collected, uses) in [
        ("person", "bob@example.org", 1, 1),
        ("command", command, 1, 5),
        ("saved command", command, 0, 0),
        ("random", random, 1, 1),
        ("random in use", random, 1, 2),
        ("saved random", random, 0, 1),
    ] {
        db.execute(
            "INSERT INTO contacts (uid, name, emails, phones, organization, notes, search,
                 collected, uses, addressbook, state)
             VALUES (?1, '', json_array(json_object('address', ?2, 'label', NULL)), '[]', '', '',
                 '', ?3, ?4, '', 'clean')",
            rusqlite::params![uid, address, collected, uses],
        )
        .unwrap();
    }
    // Rows without a readable address must not keep the database from opening.
    db.execute_batch(
        "INSERT INTO contacts (uid, name, emails, phones, organization, notes, search,
             collected, uses, addressbook, state)
         VALUES ('no address', '', '[]', '[]', '', '', '', 1, 1, '', 'clean'),
             ('damaged', '', '[{', '[]', '', '', '', 1, 1, '', 'clean');",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();
    let left: Vec<String> = db
        .prepare("SELECT uid FROM contacts ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        left,
        [
            "person",
            "saved command",
            "random in use",
            "saved random",
            "no address",
            "damaged"
        ]
    );
}

#[test]
fn migration_preserves_local_identities_and_adds_mailbox_colors() {
    let mut db = Connection::open_in_memory().unwrap();
    let previous = &MIGRATIONS[..10];
    prepare(&mut db, previous, None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
         INSERT INTO identities (id, account_id, name, address, signature, is_default)
            VALUES (1, 1, 'Ada', 'ada@example.com', '', 1);
         INSERT INTO mailboxes (id, account_id, remote, path, role)
            VALUES (1, 1, 'Label_1', '[\"Work\"]', 'other');",
    )
    .unwrap();
    prepare(&mut db, MIGRATIONS, None).unwrap();
    let identity: (String, Option<String>) = db
        .query_row(
            "SELECT name, remote_id FROM identities WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(identity, ("Ada".into(), None));
    let mailbox: (String, Option<String>) = db
        .query_row(
            "SELECT remote, color FROM mailboxes WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(mailbox, ("Label_1".into(), None));
}

/// The check above passes trivially when the registry finds no entity.
#[test]
fn the_entity_registry_holds_every_table() {
    let worker = Worker::start(
        Connection::open_in_memory().unwrap(),
        SchemaMode::MigrateThenSync,
    )
    .unwrap();

    let schema = schema_of(&worker);
    for table in ["accounts", "mailboxes", "messages", "message_bodies"] {
        assert!(schema.contains_key(table), "no {table} in {schema:?}");
    }
}

#[test]
fn the_receipt_step_takes_over_what_the_keywords_said() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("CREATE TABLE answered_receipts"))
        .unwrap();
    {
        let connection = Connection::open(&path).unwrap();
        for earlier in &MIGRATIONS[..step] {
            connection.execute_batch(earlier).unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com');
                 INSERT INTO mailboxes (account_id, remote, path, role, total, unread, uid_validity)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 2, 1, 7);
                 INSERT INTO messages (mailbox_id, uid, subject, recipients, date, seen, flagged,
                     answered, draft, size, dirty, sender, keywords)
                 VALUES
                    (1, 5, 'Answered', '[]', 1000, 1, 0, 0, 0, 1, 0,
                        '{\"name\":null,\"address\":\" Bob@Example.org\"}', '[\"$MDNSent\"]'),
                    (1, 6, 'Open', '[]', 2000, 0, 0, 0, 0, 1, 0,
                        '{\"name\":null,\"address\":\"bob@example.org\"}', '[]');",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    let inbox = storage.mailboxes(Some(account)).unwrap()[0].mailbox.id;
    let answered: Vec<(String, bool)> = storage
        .messages(fluxmail_proto::MessageScope::Mailbox(inbox), None, 10)
        .unwrap()
        .into_iter()
        .map(|message| {
            let answered = storage.receipt_answered(message.id).unwrap();
            (message.subject, answered)
        })
        .collect();
    assert_eq!(
        answered,
        [("Open".to_owned(), false), ("Answered".to_owned(), true)]
    );
}

/// The step that adds `messages.snoozed_until`, found by what it does: steps
/// that other work appends before it move its number.
fn snooze_step() -> usize {
    MIGRATIONS
        .iter()
        .position(|step| step.contains("snoozed_until"))
        .unwrap()
}

#[test]
fn the_snooze_step_keeps_the_messages_of_a_released_database_listed_and_indexes_the_snoozed() {
    use fluxmail_proto::MessageScope;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let step = snooze_step();
    let version = i64::try_from(step).unwrap();
    {
        let connection = Connection::open(&path).unwrap();
        for earlier in &MIGRATIONS[..step] {
            connection.execute_batch(earlier).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, total, unread, uid_validity)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 2, 1, 7)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO messages (mailbox_id, uid, subject, sender, recipients, date,
                    seen, flagged, answered, draft, size, dirty, preview)
                 VALUES
                    (1, 5, 'Quarterly report', NULL, '[]', 1000, 1, 0, 0, 0, 2048, 0, NULL),
                    (1, 6, 'Lunch', NULL, '[]', 2000, 0, 0, 0, 0, 100, 0, NULL)",
                [],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    let inbox = storage.mailboxes(Some(account)).unwrap()[0].mailbox.id;
    let subjects = |storage: &SqliteStorage| -> Vec<String> {
        storage
            .messages(MessageScope::Mailbox(inbox), None, 10)
            .unwrap()
            .into_iter()
            .map(|message| message.subject)
            .collect()
    };

    // Nothing of what was there is snoozed or hidden.
    assert_eq!(subjects(&storage), ["Lunch", "Quarterly report"]);
    assert_eq!(storage.next_snooze().unwrap(), None);
    let held = storage
        .messages(MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert!(held.iter().all(|message| message.snoozed_until.is_none()));

    // And the new column works on them.
    storage.set_snoozed(&[held[1].id], Some(5_000)).unwrap();
    assert_eq!(storage.next_snooze().unwrap(), Some(5_000));
    assert_eq!(subjects(&storage), ["Lunch"]);
    drop(storage);

    assert_eq!(
        user_version_of(&path),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
    assert_eq!(user_version_of(&backup_path(&path, version)), version);

    // The index lists only the snoozed rows, and the due-time query uses it.
    assert!(object_exists(&path, "messages_snoozed"));
    let connection = Connection::open(&path).unwrap();
    let index_sql: String = connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'messages_snoozed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        index_sql.contains("snoozed_until IS NOT NULL"),
        "{index_sql}"
    );
    let mut plan = connection
        .prepare(
            "EXPLAIN QUERY PLAN SELECT id FROM messages
             WHERE snoozed_until <= 100 ORDER BY snoozed_until, id",
        )
        .unwrap();
    let details: Vec<String> = plan
        .query_map([], |row| row.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        details
            .iter()
            .any(|detail| detail.contains("messages_snoozed")),
        "{details:?}"
    );
}

/// What the schema sync cannot see: it never compares types, nullability,
/// defaults or delete rules of what exists. So the same facts are read from a
/// database the entities built alone and from one the steps built.
#[test]
fn the_migrated_columns_and_keys_are_those_the_entities_declare() {
    let by_entities = Worker::start(
        Connection::open_in_memory().unwrap(),
        SchemaMode::MigrateThenSync,
    )
    .unwrap();
    let by_steps = SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap();

    // `message_search` is a virtual FTS5 table and has no entity: SeaORM does
    // not model virtual tables, so the columns of it and its shadow tables
    // are left out of the comparison.
    let columns = "SELECT m.name || '.' || p.name || ' ' || upper(p.type)
            || CASE WHEN p.\"notnull\" = 1 OR p.pk > 0 THEN ' required' ELSE ' optional' END
            || ' default ' || COALESCE(p.dflt_value, '-') || ' pk ' || p.pk
        FROM sqlite_master AS m, pragma_table_info(m.name) AS p
        WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
            AND m.name NOT LIKE 'message\\_search%' ESCAPE '\\'
        ORDER BY m.name, p.name";
    let references =
        "SELECT m.name || '.' || f.\"from\" || ' -> ' || f.\"table\" || '.' || f.\"to\"
            || ' on delete ' || f.on_delete
        FROM sqlite_master AS m, pragma_foreign_key_list(m.name) AS f
        WHERE m.type = 'table'
        ORDER BY 1";
    // Entity indexes are a subset of the steps': the steps add the indexes
    // that serve queries. Their names differ, their columns must not.
    let indexes = "SELECT m.name || ' ' || CASE i.\"unique\" WHEN 1 THEN 'unique' ELSE 'plain' END
            || ' ' || (SELECT group_concat(c.name, ',')
                       FROM (SELECT name FROM pragma_index_info(i.name) ORDER BY seqno) AS c)
        FROM sqlite_master AS m, pragma_index_list(m.name) AS i
        WHERE m.type = 'table' AND i.partial = 0
        ORDER BY 1";

    let read = |worker: &Worker, sql: &'static str| -> Vec<String> {
        worker
            .run(move |db| {
                db.query_all_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Sqlite,
                    sql,
                ))
                .map_err(backend)?
                .iter()
                .map(|row| row.try_get_by_index::<String>(0).map_err(backend))
                .collect()
            })
            .unwrap()
    };

    let migrated_columns = read(&by_steps.worker, columns);
    assert!(
        migrated_columns.len() > 30,
        "the query found no columns: {migrated_columns:#?}"
    );
    assert_eq!(
        migrated_columns,
        read(&by_entities, columns),
        "a column differs between the steps and the entities"
    );
    let migrated_references = read(&by_steps.worker, references);
    assert!(
        migrated_references.len() >= 14,
        "the query found no references: {migrated_references:#?}"
    );
    assert_eq!(migrated_references, read(&by_entities, references));
    let migrated = read(&by_steps.worker, indexes);
    for index in read(&by_entities, indexes) {
        assert!(
            migrated.contains(&index),
            "the entities declare `{index}`, the steps do not: {migrated:#?}"
        );
    }
}

#[test]
fn only_development_mode_syncs_entities_into_a_database_the_steps_left_short() {
    // A database one step behind what the entities want.
    let behind = &MIGRATIONS[..1];

    let migrated = SqliteStorage::init(
        Connection::open_in_memory().unwrap(),
        behind,
        None,
        SchemaMode::Migrate,
    )
    .unwrap();
    let schema = schema_of(&migrated.worker);
    assert!(schema.contains_key("accounts"));
    assert!(!schema.contains_key("mailboxes"));
    assert!(!schema["accounts"].contains("settings"));

    let synced = SqliteStorage::init(
        Connection::open_in_memory().unwrap(),
        behind,
        None,
        SchemaMode::MigrateThenSync,
    )
    .unwrap();
    let schema = schema_of(&synced.worker);
    assert!(schema.contains_key("mailboxes"));
    assert!(schema.contains_key("messages"));
    assert!(schema["accounts"].contains("settings"));
}

#[test]
fn a_fresh_database_is_migrated_to_the_latest_version_without_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");

    drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());

    assert_eq!(
        user_version_of(&path),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
    assert!(!backup_path(&path, 0).exists());
    assert!(!backup_path(&path, 1).exists());
}

#[test]
fn step_three_turns_the_settings_columns_into_the_json_serde_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(MIGRATIONS[0]).unwrap();
        connection.execute_batch(MIGRATIONS[1]).unwrap();
        connection
            .execute(
                "INSERT INTO accounts (display_name, address, incoming_host, incoming_port,
                    incoming_security, outgoing_host, outgoing_port, outgoing_security, username)
                 VALUES ('Ada', 'ada@example.com', 'imap.example.com', 993, 'tls',
                    'smtp.example.com', 587, 'starttls', 'ada')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Bob', 'bob@example.com')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 2).unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let accounts = storage.accounts().unwrap();
    drop(storage);

    let imap = imap_settings();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0].display_name, "Ada");
    assert_eq!(accounts[0].settings, Some(imap.clone()));
    assert_eq!(
        accounts[1].settings, None,
        "an unconfigured account stays so"
    );

    let connection = Connection::open(&path).unwrap();
    let stored: Option<String> = connection
        .query_row(
            "SELECT settings FROM accounts WHERE address = 'ada@example.com'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, Some(serde_json::to_string(&imap).unwrap()));
    let columns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('accounts')
             WHERE name IN ('incoming_host', 'incoming_port', 'incoming_security',
                'outgoing_host', 'outgoing_port', 'outgoing_security', 'username')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(columns, 0, "the old columns are dropped");
}

#[test]
fn step_four_keeps_the_rows_of_a_released_database_and_fills_what_it_adds() {
    use fluxmail_proto::{MailboxRole, MessageScope, SearchCriteria, SearchScope};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let settings = imap_settings();
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..3] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address, settings)
                 VALUES ('Ada', 'ada@example.com', ?1)",
                [serde_json::to_string(&settings).unwrap()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Bob', 'bob@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, total, unread, uid_validity)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 2, 1, 7)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO messages (mailbox_id, uid, subject, sender, recipients, date,
                    seen, flagged, answered, draft, size, dirty, preview)
                 VALUES
                    (1, 5, 'Quarterly report', '{\"name\":\"Grace\",\"address\":\"grace@example.org\"}',
                     '[{\"name\":null,\"address\":\"ada@example.com\"}]', 1000, 1, 0, 1, 0, 2048, 0, 'Numbers'),
                    (1, 6, '季度报告', NULL, '[]', 2000, 0, 1, 0, 0, 100, 1, NULL)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO message_bodies (message_id, raw) VALUES (1, X'48656C6C6F')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    assert_eq!(
        user_version_of(&path),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
    assert_eq!(user_version_of(&backup_path(&path, 3)), 3);

    // The account's own address became its default identity; an account
    // that is not configured has none yet.
    let ada = storage.accounts().unwrap()[0].id;
    let identities = storage.identities(Some(ada)).unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].name, "Ada");
    assert_eq!(identities[0].address.as_str(), "ada@example.com");
    assert!(identities[0].is_default);
    assert_eq!(storage.identities(None).unwrap().len(), 1);

    // The mailbox is a subscribed, selectable server folder.
    let inbox = storage.mailboxes(Some(ada)).unwrap().remove(0);
    assert!(inbox.mailbox.subscribed && inbox.mailbox.selectable);
    assert!(!inbox.local && !inbox.mailbox.has_older);
    assert_eq!(inbox.sync_state, None);
    assert_eq!(inbox.parent_remote, None);
    assert_eq!(inbox.uid_validity, Some(7));

    // Each message is a conversation of its own, with the new fields empty.
    let listed = storage
        .messages(MessageScope::Mailbox(inbox.mailbox.id), None, 10)
        .unwrap();
    assert_eq!(listed.len(), 2);
    for summary in &listed {
        assert_eq!(summary.thread.get(), summary.id.get());
        assert!(summary.cc.is_empty() && summary.keywords.is_empty());
        assert_eq!(summary.has_attachments, Some(false));
        assert!(!summary.flags.forwarded);
    }
    assert_eq!(listed[1].subject, "Quarterly report");
    assert!(listed[1].flags.seen && listed[1].flags.answered);
    assert_eq!(storage.dirty_messages(ada).unwrap().len(), 1);
    assert_eq!(
        storage.message_body(listed[1].id).unwrap().as_deref(),
        Some(&b"Hello"[..])
    );
    assert_eq!(
        storage
            .threads(MessageScope::Role(MailboxRole::Inbox), None, 10)
            .unwrap()
            .len(),
        2
    );

    // Search finds what was stored before the step: subject and sender,
    // in any script.
    let by = |criteria: SearchCriteria| -> Vec<String> {
        storage
            .search(SearchScope::All, &criteria, None, 10)
            .unwrap()
            .into_iter()
            .map(|summary| summary.subject)
            .collect()
    };
    let text = |text: &str| SearchCriteria {
        text: Some(text.to_owned()),
        ..SearchCriteria::default()
    };
    assert_eq!(by(text("Quarterly")), ["Quarterly report"]);
    assert_eq!(by(text("grace@example")), ["Quarterly report"]);
    assert_eq!(by(text("季度报")), ["季度报告"]);

    // And the new columns work on the old rows: a message with a server id
    // is numbered after them.
    let added = storage
        .insert_messages(
            inbox.mailbox.id,
            vec![fluxmail_engine::NewMessage {
                remote_id: Some("jmap-1".to_owned()),
                subject: "Later".to_owned(),
                date: 3000,
                ..fluxmail_engine::NewMessage::default()
            }],
        )
        .unwrap()
        .added;
    assert_eq!(added.len(), 1);
    let location = storage.message_location(added[0].id).unwrap().unwrap();
    assert_eq!(location.uid, 7);
    assert_eq!(location.remote_id.as_deref(), Some("jmap-1"));
}

#[test]
fn dropping_the_account_state_string_keeps_the_accounts_and_their_mailboxes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..4] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address, sync_state)
                 VALUES ('Ada', 'ada@example.com', 'jmap-state')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, total, unread, uid_validity, sync_state)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 2, 1, 7, 'mailbox-state')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 4).unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let accounts = storage.accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].display_name, "Ada");
    let inbox = storage.mailboxes(None).unwrap().remove(0);
    assert_eq!(inbox.sync_state.as_deref(), Some("mailbox-state"));
    let columns: Vec<String> = Connection::open(&path)
        .unwrap()
        .prepare("SELECT name FROM pragma_table_info('accounts')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!columns.iter().any(|name| name == "sync_state"));
    assert!(columns.iter().any(|name| name == "settings"));
}

#[test]
fn the_dkim_keys_table_is_added_to_a_released_database_and_follows_its_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..4] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO identities (account_id, name, address, signature, is_default)
                 VALUES (1, 'Ada', 'ada@example.com', '', 1)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 4).unwrap();
    }
    assert!(!object_exists(&path, "dkim_keys"));

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    drop(storage);

    assert!(object_exists(&path, "dkim_keys"));
    let connection = Connection::open(&path).unwrap();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    connection
        .execute(
            "INSERT INTO dkim_keys (identity_id, domain, selector, algorithm, record)
             VALUES (1, 'example.com', 'mail', '\"ed25519\"', 'v=DKIM1; k=ed25519; p=AA==')",
            [],
        )
        .unwrap();
    connection
        .execute("DELETE FROM identities WHERE id = 1", [])
        .unwrap();
    let left: i64 = connection
        .query_row("SELECT COUNT(*) FROM dkim_keys", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn adding_the_network_tables_keeps_the_accounts_and_starts_with_no_proxy_authority_or_pin() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..7] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 7).unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    assert_eq!(storage.accounts().unwrap().len(), 1);
    assert_eq!(
        storage.network().unwrap(),
        fluxmail_engine::StoredNetwork::default()
    );
    assert_eq!(user_version_of(&backup_path(&path, 7)), 7);
    drop(storage);
    for table in ["proxy", "trusted_authorities", "certificate_pins"] {
        assert!(object_exists(&path, table), "no {table}");
        assert!(!object_exists(&backup_path(&path, 7), table));
    }
}

#[test]
fn the_proxy_table_holds_one_row() {
    let storage = SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap();

    let second = storage.worker.run(|db| {
        crate::db::exec(
            db,
            "INSERT INTO proxy (id, kind, host, port) VALUES (2, '\"socks5\"', 'h', 1)",
            Vec::new(),
        )
    });

    assert!(second.is_err(), "a second proxy row was accepted");
}

#[test]
fn adding_the_key_flags_keeps_stored_keys_unprotected_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..8] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO keys (scheme, fingerprint, addresses, names, secret, created, origin, public)
                 VALUES ('\"smime\"', 'AB12', '[\"ada@example.com\"]', '[\"Ada\"]', 1, 10, '\"imported\"', x'3082')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 8).unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let keys = storage.keys().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].fingerprint, "AB12");
    assert!(keys[0].secret);
    assert!(!keys[0].protected);
    assert!(!keys[0].pending);
}

#[test]
fn pop3_ledger_rows_from_before_download_times_take_the_migration_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..9] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
                 INSERT INTO pop_downloads (account_id, uidl) VALUES (1, 'old');",
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 9).unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    let held = storage.downloaded_uidls(account).unwrap();
    assert_eq!(held.len(), 1);
    // Not the epoch: a retention in days must not find old mail due at once.
    assert!(held["old"] > 1_700_000_000, "{held:?}");
    // Rows written afterwards carry their own time.
    storage
        .mark_downloaded(account, &["new".to_owned()], 77)
        .unwrap();
    assert_eq!(storage.downloaded_uidls(account).unwrap()["new"], 77);
    assert_eq!(user_version_of(&backup_path(&path, 9)), 9);
}

#[test]
fn adding_the_mailbox_size_keeps_stored_mailboxes_with_an_unknown_size() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("status_size"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, total, unread, uid_validity,
                    status_uid_validity, status_uid_next, status_exists, status_unseen)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 2, 1, 7, 7, 3, 2, 1)",
                [],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let inbox = storage.mailboxes(None).unwrap().remove(0);
    let status = inbox.status.unwrap();
    assert_eq!((status.exists, status.unseen), (2, 1));
    assert_eq!(status.size, None);
    assert_eq!(inbox.mailbox.size, None);
}

#[test]
fn mailboxes_synced_before_their_history_was_tracked_have_all_older_mail_read_again() {
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == IMAP_CONTINUITY_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
         INSERT INTO mailboxes (id, account_id, remote, path, role, uid_validity, has_older,
                                status_uid_validity, status_uid_next, status_exists, status_unseen)
            VALUES (1, 1, 'INBOX', '[\"INBOX\"]', 'inbox', 7, 0, 7, 900, 40, 1),
                   (2, 1, 'Empty', '[\"Empty\"]', 'other', 7, 0, 7, NULL, 0, 0),
                   (3, 1, 'New', '[\"New\"]', 'other', NULL, 0, NULL, NULL, NULL, NULL);",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();

    let read: Vec<(Option<u32>, bool)> = db
        .prepare("SELECT history_from, has_older FROM mailboxes ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    // A stored message may have been found alone, so no stored uid says how
    // far back the mailbox was read.
    assert_eq!(read, [(Some(900), true), (Some(1), false), (None, false)]);
}

#[test]
fn messages_from_before_arrivals_were_kept_take_their_save_date_for_it() {
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == ARRIVAL_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    db.execute_batch(
        "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
         INSERT INTO mailboxes (id, account_id, remote, path, role)
            VALUES (1, 1, 'INBOX', '[\"INBOX\"]', 'inbox');
         INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen, flagged,
                               answered, draft, size, saved_at)
            VALUES (1, 1, 1, 'Told', '[]', 100, 1, 0, 0, 0, 10, 500),
                   (2, 1, 2, 'Not told', '[]', 100, 1, 0, 0, 0, 10, NULL);",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();

    let arrived: Vec<Option<i64>> = db
        .prepare("SELECT arrived_at FROM messages ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(arrived, [Some(500), None]);
}

#[test]
fn site_icons_not_found_before_are_looked_for_again() {
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == SITE_ICON_MISSES_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    db.execute_batch(
        "INSERT INTO site_icons (domain, media_type, data, checked_at)
            VALUES ('found.example', 'image/png', X'89504E47', 100),
                   ('missing.example', NULL, NULL, 100);",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();

    let known: Vec<String> = db
        .prepare("SELECT domain FROM site_icons")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(known, ["found.example"]);
}

#[test]
fn stored_logos_become_copies_or_are_taken_out() {
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == COPIED_LOGOS_STEP)
        .unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
    let nested = |levels: usize| {
        let logo = SenderLogo {
            domain: "example.com".to_owned(),
            selector: "default".to_owned(),
            svg: fluxmail_proto::Bytes(
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg"><title>x</title>{}<rect width="9" height="9"/>{}</svg>"#,
                    "<g>".repeat(levels),
                    "</g>".repeat(levels)
                )
                .into_bytes(),
            ),
            verified: false,
            certificate: None,
        };
        serde_json::to_string(&logo).unwrap()
    };
    for (domain, logo) in [
        ("none.example", None),
        ("plain.example", Some(nested(2))),
        ("hostile.example", Some(nested(1000))),
        ("damaged.example", Some("{".to_owned())),
    ] {
        db.execute(
            "INSERT INTO sender_logos (domain, logo, checked_at) VALUES (?1, ?2, 100)",
            rusqlite::params![domain, logo],
        )
        .unwrap();
    }
    // Damage that `quick_check` does not find.
    db.execute_batch(
        "INSERT INTO sender_logos (domain, logo, checked_at) VALUES
            ('garbled.example', CAST(X'7BFF7D' AS TEXT), 100),
            (CAST(X'FF' AS TEXT), '{', 100);",
    )
    .unwrap();

    prepare(&mut db, MIGRATIONS, None).unwrap();

    let known: Vec<(String, Option<String>)> = db
        .prepare("SELECT domain, logo FROM sender_logos ORDER BY domain")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let [(none, None), (plain, Some(logo))] = known.as_slice() else {
        panic!("{known:?}");
    };
    assert_eq!(
        (none.as_str(), plain.as_str()),
        ("none.example", "plain.example")
    );
    let logo: SenderLogo = serde_json::from_str(logo).unwrap();
    let svg = std::str::from_utf8(&logo.svg.0).unwrap();
    assert!(svg.contains("<rect") && !svg.contains("<title"), "{svg}");
    assert_eq!(logo.domain, "example.com");
}

#[test]
fn adding_the_focused_column_keeps_stored_messages_unclassified() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("ADD COLUMN focused"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, total, unread)
                 VALUES (1, 'inbox-id', '[\"Inbox\"]', 'inbox', 1, 0)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO messages (mailbox_id, uid, subject, recipients, date,
                    seen, flagged, answered, draft, size, remote_id)
                 VALUES (1, 1, 'Quarterly report', '[]', 1000, 1, 0, 0, 0, 2048, 'AAMk-1')",
                [],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let mailbox = fluxmail_proto::MailboxId::new(1);
    let refs = storage.newest_refs(mailbox, 10).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].remote_id.as_deref(), Some("AAMk-1"));
    assert_eq!(refs[0].focused, None);
    let summaries = storage
        .summaries(&[fluxmail_proto::MessageId::new(1)])
        .unwrap();
    assert_eq!(summaries[0].subject, "Quarterly report");
    assert_eq!(summaries[0].focused, None);
}

#[test]
fn identities_from_before_html_signatures_read_with_a_plain_text_signature_only() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("signature_html"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
                 INSERT INTO identities (id, account_id, name, address, signature, is_default)
                    VALUES (1, 1, 'Ada', 'ada@example.com', '-- ' || char(10) || 'Ada', 1);",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    let identities = storage.identities(Some(account)).unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].signature, "-- \nAda");
    assert_eq!(identities[0].signature_html, None);
    let version = i64::try_from(step).unwrap();
    assert_eq!(user_version_of(&backup_path(&path, version)), version);
}

#[test]
fn adding_object_ids_and_folder_rights_keeps_stored_mail_without_either() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("ADD COLUMN email_id"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mailboxes (account_id, remote, path, role, uid_validity)
                 VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox', 7)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO messages (mailbox_id, uid, subject, recipients, date,
                    seen, flagged, answered, draft, size, dirty)
                 VALUES (1, 5, 'Report', '[]', 1000, 1, 0, 0, 0, 10, 0)",
                [],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let account = storage.accounts().unwrap()[0].id;
    let inbox = storage.mailboxes(Some(account)).unwrap().remove(0);
    assert!(!inbox.mailbox.shared);
    assert_eq!(inbox.mailbox.rights, None);
    let refs = storage.newest_refs(inbox.mailbox.id, 10).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].uid, 5);
    assert_eq!(refs[0].email_id, None);
    let version = i64::try_from(step).unwrap();
    assert_eq!(user_version_of(&backup_path(&path, version)), version);
}

#[test]
fn migrating_a_released_database_backs_it_up_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    version_one(&path);

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    drop(storage);

    assert_eq!(
        user_version_of(&path),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
    let backup = backup_path(&path, 1);
    assert_eq!(user_version_of(&backup), 1);
    assert!(!object_exists(&backup, "mailboxes"));
    let accounts: i64 = Connection::open(&backup)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(accounts, 1);
    assert!(!fs::exists(dir.path().join("fluxmail.sqlite.v1.bak.partial")).unwrap());

    // Opening again neither migrates nor backs up again.
    fs::remove_file(&backup).unwrap();
    drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());
    assert!(!backup.exists());
}

#[test]
fn only_the_copy_from_the_newest_migration_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    version_one(&path);
    prepare(
        &mut Connection::open(&path).unwrap(),
        &MIGRATIONS[..2],
        Some(&path),
    )
    .unwrap();
    assert_eq!(user_version_of(&backup_path(&path, 1)), 1);

    drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());

    assert_eq!(user_version_of(&backup_path(&path, 2)), 2);
    assert!(!backup_path(&path, 1).exists());
}

#[test]
fn an_upgrade_that_took_two_attempts_keeps_the_copy_from_before_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    version_one(&path);
    // The first pending step commits, the second fails.
    let error = prepare(
        &mut Connection::open(&path).unwrap(),
        &[MIGRATIONS[0], MIGRATIONS[1], "NOT SQL"],
        Some(&path),
    )
    .unwrap_err();
    assert!(
        matches!(error, OpenError::Migration { version: 3, .. }),
        "{error}"
    );
    assert_eq!(user_version_of(&path), 2);

    drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());
    assert_eq!(user_version_of(&backup_path(&path, 1)), 1);

    // The next upgrade starts from a complete schema: its copy replaces them.
    let mut steps = MIGRATIONS.to_vec();
    steps.push("CREATE TABLE later (id INTEGER PRIMARY KEY);");
    prepare(&mut Connection::open(&path).unwrap(), &steps, Some(&path)).unwrap();
    let version = i64::try_from(MIGRATIONS.len()).unwrap();
    assert_eq!(user_version_of(&backup_path(&path, version)), version);
    for older in 1..version {
        assert!(!backup_path(&path, older).exists(), "version {older}");
    }
}

#[test]
fn a_database_from_a_newer_build_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(MIGRATIONS[0]).unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
    }
    let before = fs::read(&path).unwrap();

    for mode in [SchemaMode::Migrate, SchemaMode::MigrateThenSync] {
        let error = SqliteStorage::open_with(&path, mode).unwrap_err();
        assert!(
            matches!(error, OpenError::TooNew { found: 99, supported } if supported == i64::try_from(MIGRATIONS.len()).unwrap()),
            "{error}"
        );
    }

    assert_eq!(fs::read(&path).unwrap(), before, "the database changed");
    let beside: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(beside, ["fluxmail.sqlite"], "files appeared beside it");
}

#[test]
fn a_failing_step_rolls_back_with_its_version_and_leaves_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    version_one(&path);
    // The second statement fails after the first has changed the schema.
    let steps = [
        MIGRATIONS[0],
        "CREATE TABLE half_done (id INTEGER PRIMARY KEY);
         INSERT INTO accounts (no_such_column) VALUES (1);",
    ];

    let error = SqliteStorage::init(
        Connection::open(&path).unwrap(),
        &steps,
        Some(&path),
        SchemaMode::Migrate,
    )
    .unwrap_err();

    assert!(
        matches!(error, OpenError::Migration { version: 2, .. }),
        "{error}"
    );
    assert_eq!(user_version_of(&path), 1);
    assert!(!object_exists(&path, "half_done"));
    let accounts: i64 = Connection::open(&path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(accounts, 1);
    assert_eq!(user_version_of(&backup_path(&path, 1)), 1);

    // The database still opens with the real steps.
    drop(SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap());
    assert_eq!(
        user_version_of(&path),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
}

#[test]
fn disk_full_before_commit_preserves_the_previous_schema_and_version_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("full.sqlite");
    version_one(&path);
    let mut db = Connection::open(&path).unwrap();
    let pages: i64 = db
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .unwrap();
    db.pragma_update(None, "max_page_count", pages + 2).unwrap();
    let error = apply(
        &mut db,
        2,
        "CREATE TABLE oversized (data BLOB);
         INSERT INTO oversized VALUES (zeroblob(1048576));",
    )
    .unwrap_err();
    assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DiskFull));
    drop(db);
    assert_eq!(user_version_of(&path), 1);
    assert!(!object_exists(&path, "oversized"));
}

#[test]
fn a_damaged_database_is_refused_before_it_is_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(MIGRATIONS[0]).unwrap();
        for n in 0..200 {
            connection
                .execute(
                    "INSERT INTO accounts (display_name, address) VALUES ('Ada', ?1)",
                    [format!("ada{n}@example.com")],
                )
                .unwrap();
        }
        connection.pragma_update(None, "user_version", 1).unwrap();
    }
    // Break the table's b-tree: its root page (page 2) gets a page type no
    // b-tree page has.
    let mut bytes = fs::read(&path).unwrap();
    let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
    bytes[page_size] = 0xFF;
    fs::write(&path, &bytes).unwrap();

    let error = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap_err();

    assert!(matches!(error, OpenError::Corrupt { .. }), "{error}");
    assert_eq!(user_version_of(&path), 1);
    assert!(!backup_path(&path, 1).exists());
}

#[test]
fn a_database_that_is_not_a_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    fs::write(
        &path,
        b"this is not a SQLite database, but is long enough to look like one",
    )
    .unwrap();

    let error = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap_err();

    assert!(
        matches!(error, OpenError::Corrupt { .. } | OpenError::Sqlite(_)),
        "{error}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        b"this is not a SQLite database, but is long enough to look like one"
    );
}

#[test]
fn opening_applies_the_pragmas_the_storage_relies_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let (journal, synchronous, foreign_keys, busy): (String, i64, i64, i64) = storage
        .worker
        .run(|db| {
            let value = |pragma: &str| -> Result<sea_orm::QueryResult, StorageError> {
                db.query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DbBackend::Sqlite,
                    format!("PRAGMA {pragma}"),
                ))
                .map_err(backend)?
                .ok_or_else(|| StorageError::backend(std::fmt::Error))
            };
            Ok((
                value("journal_mode")?
                    .try_get_by_index(0)
                    .map_err(backend)?,
                value("synchronous")?.try_get_by_index(0).map_err(backend)?,
                value("foreign_keys")?
                    .try_get_by_index(0)
                    .map_err(backend)?,
                value("busy_timeout")?
                    .try_get_by_index(0)
                    .map_err(backend)?,
            ))
        })
        .unwrap();

    assert_eq!(journal, "wal");
    assert_eq!(synchronous, 1, "NORMAL");
    assert_eq!(foreign_keys, 1);
    assert_eq!(busy, 5_000);
}

#[test]
fn step_six_keeps_queued_operations_and_none_of_them_is_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..5] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO queued_ops (account_id, kind, payload, queued_at, attempts, failure)
                 VALUES (1, 'move', X'7B7D', 100, 2, 'connection lost')",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 5).unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    let account = storage.accounts().unwrap()[0].id;
    let queued = storage.queued_ops(account).unwrap();
    let [op] = queued.as_slice() else {
        panic!("{queued:?}");
    };
    assert_eq!(
        (op.attempts, op.failure.as_deref()),
        (2, Some("connection lost"))
    );
    assert!(!op.discarded);
    assert!(storage.discard_op(op.id).unwrap());
    assert!(storage.queued_ops(account).unwrap()[0].discarded);
}

#[test]
fn adding_the_junk_filter_leaves_every_account_with_a_switched_off_empty_one() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("CREATE TABLE junk_filters"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO accounts (id, display_name, address) VALUES (1, 'Ada', 'ada@example.com');
                 INSERT INTO mailboxes (id, account_id, remote, path, role, uid_validity)
                    VALUES (1, 1, 'INBOX', '[\"INBOX\"]', 'inbox', 7);
                 INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date,
                    seen, flagged, answered, draft, size, dirty)
                    VALUES (1, 1, 5, 'Report', '[]', 1000, 1, 0, 0, 0, 10, 0);",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    let inbox = storage
        .mailboxes(Some(account))
        .unwrap()
        .remove(0)
        .mailbox
        .id;
    let message = storage
        .messages(fluxmail_proto::MessageScope::Mailbox(inbox), None, 10)
        .unwrap()[0]
        .id;

    // What was there reads as a filter that is off and has learned nothing,
    // and learns like any other.
    let model = storage
        .junk_filter(account, &["report".to_owned()])
        .unwrap();
    assert!(!model.enabled);
    assert_eq!((model.junk_messages, model.ham_messages), (0, 0));
    assert!(model.tokens.is_empty());
    assert!(
        storage
            .train_junk(account, message, true, &["report".to_owned()])
            .unwrap()
    );
    assert_eq!(
        storage
            .junk_filter(account, &["report".to_owned()])
            .unwrap()
            .tokens["report"],
        fluxmail_engine::TokenCounts { junk: 1, ham: 0 }
    );
    drop(storage);

    let version = i64::try_from(step).unwrap();
    assert_eq!(user_version_of(&backup_path(&path, version)), version);
    for table in ["junk_filters", "junk_tokens", "junk_trainings"] {
        assert!(object_exists(&path, table), "{table}");
        assert!(
            !object_exists(&backup_path(&path, version), table),
            "{table}"
        );
    }
}

/// The step that rebuilds `message_search` with file names, found by what it
/// does: steps that other work appends after it move its number.
fn search_step() -> usize {
    MIGRATIONS
        .iter()
        .position(|step| step.contains("message_search_next"))
        .unwrap()
}

#[test]
fn the_search_step_keeps_the_index_and_the_trigger_and_queues_read_bodies_for_their_file_names() {
    use fluxmail_proto::{MessageId, SearchCriteria, SearchScope};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let step = search_step();
    {
        let connection = Connection::open(&path).unwrap();
        for earlier in &MIGRATIONS[..step] {
            connection.execute_batch(earlier).unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com');
                 INSERT INTO mailboxes (account_id, remote, path, role)
                    VALUES (1, 'INBOX', '[\"INBOX\"]', 'inbox');
                 INSERT INTO messages (mailbox_id, uid, subject, sender, recipients, date,
                        seen, flagged, answered, draft, size)
                    VALUES (1, 1, 'Quarterly report', NULL, '[]', 100, 0, 0, 0, 0, 10),
                           (1, 2, 'Lunch', NULL, '[]', 200, 0, 0, 0, 0, 10),
                           (1, 3, 'Never read', NULL, '[]', 300, 0, 0, 0, 0, 10);
                 INSERT INTO message_search (rowid, subject, sender, recipients, body) VALUES
                    (1, 'Quarterly report', '', '', 'Revenue grew'),
                    (2, 'Lunch', '', '', 'Noon'),
                    (3, 'Never read', '', '', NULL);
                 INSERT INTO message_bodies (message_id, raw) VALUES (1, X'48656C6C6F');",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }

    let mut storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    // What the index held is searchable as before, and a deleted message
    // still takes its entry with it.
    let coverage = storage.local_mail_coverage(SearchScope::All).unwrap();
    assert_eq!(
        (coverage.messages, coverage.indexed, coverage.originals),
        (3, 2, 1)
    );
    let by = |storage: &SqliteStorage, criteria: SearchCriteria| -> Vec<i64> {
        storage
            .search(SearchScope::All, &criteria, None, 10)
            .unwrap()
            .into_iter()
            .map(|summary| summary.id.get())
            .collect()
    };
    let body = |text: &str| SearchCriteria {
        body: Some(text.to_owned()),
        ..SearchCriteria::default()
    };
    assert_eq!(by(&storage, body("revenue")), [1]);
    assert_eq!(by(&storage, body("noon")), [2]);
    assert_eq!(by(&storage, SearchCriteria::default()), [3, 2, 1]);
    let entries = |path: &Path| -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM message_search", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(entries(&path), 3);

    // No message has file names yet: the one with a stored body is queued to
    // be read again, the others have no body to read.
    assert_eq!(storage.unindexed_bodies(10).unwrap(), [MessageId::new(1)]);
    let named = |name: &str| SearchCriteria {
        attachment_name: Some(name.to_owned()),
        ..SearchCriteria::default()
    };
    assert!(by(&storage, named("report")).is_empty());
    storage
        .set_message_text(
            MessageId::new(1),
            &fluxmail_engine::MessageText {
                text: "Revenue grew".to_owned(),
                preview: "Revenue".to_owned(),
                has_attachments: true,
                attachment_names: vec!["Report-Q3.pdf".to_owned()],
                attachment_types: vec!["application/pdf".to_owned()],
            },
        )
        .unwrap();
    assert!(storage.unindexed_bodies(10).unwrap().is_empty());
    assert_eq!(by(&storage, named("report-q3")), [1]);
    assert_eq!(by(&storage, body("revenue")), [1]);

    // The table the step adds is there and empty.
    assert!(storage.saved_searches().unwrap().is_empty());
    storage
        .worker
        .run(|db| crate::db::exec(db, "DELETE FROM messages WHERE id = 1", Vec::new()).map(drop))
        .unwrap();
    assert_eq!(entries(&path), 2);
}

#[test]
fn the_mail_organization_step_adds_its_tables_and_keeps_stored_mail() {
    let step = MIGRATIONS
        .iter()
        .position(|step| step.contains("CREATE TABLE templates"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let connection = Connection::open(&path).unwrap();
        for step in &MIGRATIONS[..step] {
            connection.execute_batch(step).unwrap();
        }
        connection
            .execute(
                "INSERT INTO accounts (display_name, address) VALUES ('Ada', 'ada@example.com')",
                [],
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", i64::try_from(step).unwrap())
            .unwrap();
    }
    for table in ["templates", "reply_reminders", "retention_policies"] {
        assert!(!object_exists(&path, table), "{table}");
    }

    let storage = SqliteStorage::open_with(&path, SchemaMode::Migrate).unwrap();

    assert_eq!(storage.accounts().unwrap().len(), 1);
    for table in ["templates", "reply_reminders", "retention_policies"] {
        assert!(object_exists(&path, table), "{table}");
    }
    assert!(storage.templates().unwrap().is_empty());
    assert!(storage.reply_reminders().unwrap().is_empty());
    assert!(storage.retention_policies().unwrap().is_empty());
}

#[test]
fn stored_mail_is_sorted_into_its_category_once() {
    use fluxmail_engine::category::classify;
    use fluxmail_proto::{MailCategory, MailView, MailboxRole, MessageScope};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.sqlite");
    let step = MIGRATIONS
        .iter()
        .position(|step| *step == CATEGORY_STEP)
        .unwrap();
    {
        let mut db = Connection::open(&path).unwrap();
        prepare(&mut db, &MIGRATIONS[..step], None).unwrap();
        db.execute_batch(
            r#"INSERT INTO accounts (id, display_name, address) VALUES (1, '', 'a@b.example');
            INSERT INTO mailboxes (id, account_id, remote, path, role)
                VALUES (1, 1, 'INBOX', '["INBOX"]', 'inbox');
            INSERT INTO messages (id, mailbox_id, uid, subject, recipients, date, seen, flagged,
                    answered, draft, size, sender, keywords, focused, list_id, unsubscribe_hint)
            VALUES
                (1, 1, 1, '', '[]', 1, 0, 0, 0, 0, 1,
                    '{"name":null,"address":"ada@example.com"}', '[]', NULL, NULL, NULL),
                (2, 1, 2, '', '[]', 2, 0, 0, 0, 0, 1,
                    '{"name":null,"address":"Bob@LinkedIn.com"}', '[]', NULL, NULL, NULL),
                (3, 1, 3, '', '[]', 3, 0, 0, 0, 0, 1,
                    NULL, '["CATEGORY_PROMOTIONS"]', NULL, NULL, NULL),
                (4, 1, 4, '', '[]', 4, 0, 0, 0, 0, 1,
                    '{"name":null,"address":"ada@example.com"}', '[]', 0, NULL, NULL),
                (5, 1, 5, '', '[]', 5, 0, 0, 0, 0, 1,
                    '{"name":null,"address":"ada@example.com"}', '[]', NULL, 'dev', NULL);"#,
        )
        .unwrap();
    }
    let storage = SqliteStorage::open(&path).unwrap();
    let all = storage
        .messages(MessageScope::Role(MailboxRole::Inbox), None, 10)
        .unwrap();
    assert_eq!(all.len(), 5);
    for (category, id) in [
        (MailCategory::Primary, 1),
        (MailCategory::Social, 2),
        (MailCategory::Promotions, 3),
        (MailCategory::Updates, 4),
        (MailCategory::Forums, 5),
    ] {
        let listed: Vec<_> = storage
            .messages(MessageScope::View(MailView::Category(category)), None, 10)
            .unwrap()
            .iter()
            .map(|row| (row.id.get(), classify(row)))
            .collect();
        assert_eq!(listed, [(id, category)]);
    }
}
