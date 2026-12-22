//! What the queries ask SQLite to do, not only what they answer: a list
//! must be an index walk in display order, and must not read raw bodies.

use fluxmail_proto::{AccountId, MailboxRole};
use sea_orm::{DbBackend, QueryTrait, Statement};

use super::*;
use crate::{SchemaMode, SqliteStorage};

/// SQLite's query plan for `query`, one line per step.
fn plan(storage: &SqliteStorage, query: &Select<message::Entity>) -> String {
    let built = query.build(DbBackend::Sqlite);
    let explain = Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!("EXPLAIN QUERY PLAN {}", built.sql),
        built.values.map(|values| values.0).unwrap_or_default(),
    );
    storage
        .worker
        .run(move |db| {
            db.query_all_raw(explain)
                .map_err(backend)?
                .iter()
                .map(|row| row.try_get::<String>("", "detail").map_err(backend))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap()
        .join("\n")
}

fn storage() -> SqliteStorage {
    SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap()
}

#[test]
fn messages_are_found_by_their_message_id_not_by_reading_the_folder() {
    let storage = storage();
    let explain = Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!("EXPLAIN QUERY PLAN {}", by_message_id_sql(2)),
        vec![1_i64.into(), "a@x".into(), "b@x".into(), 1_i64.into()],
    );
    let plan = storage
        .worker
        .run(move |db| {
            db.query_all_raw(explain)
                .map_err(backend)?
                .iter()
                .map(|row| row.try_get::<String>("", "detail").map_err(backend))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap()
        .join("\n");

    assert!(
        plan.contains("message_links_by_link (account_id=? AND link=?)"),
        "{plan}"
    );
    assert!(!plan.contains("SCAN"), "{plan}");
}

#[test]
fn a_folders_page_walks_its_index_without_sorting() {
    let storage = storage();
    for cursor in [None, Some((1_700_000_000, 42))] {
        let query = page_query(MessageScope::Mailbox(MailboxId::new(1)), cursor, 50);
        let plan = plan(&storage, &query);

        assert!(plan.contains("messages_by_mailbox_date"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        assert!(!plan.contains("message_bodies"), "{plan}");
    }
}

#[test]
fn a_role_page_walks_the_date_index_without_sorting() {
    let storage = storage();
    for cursor in [None, Some((1_700_000_000, 42))] {
        let query = page_query(MessageScope::Role(MailboxRole::Inbox), cursor, 50);
        let plan = plan(&storage, &query);

        assert!(plan.contains("messages_by_date"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        assert!(!plan.contains("message_bodies"), "{plan}");
    }
}

#[test]
fn gmail_archive_page_walks_all_mail_and_probes_remote_ids_by_mailbox() {
    let storage = storage();
    let scope = MessageScope::Gmail {
        all: MailboxId::new(1),
        view: GmailView::Archive,
    };
    for cursor in [None, Some((1_700_000_000, 42))] {
        let plan = plan(&storage, &page_query(scope, cursor, 50));

        assert!(plan.contains("messages_by_mailbox_date"), "{plan}");
        assert!(plan.contains("messages_by_remote"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        assert!(!plan.contains("message_bodies"), "{plan}");
    }
}

#[test]
fn the_dirty_listing_reads_only_the_partial_index() {
    let storage = storage();

    let plan = plan(&storage, &dirty_query(AccountId::new(1)));

    assert!(plan.contains("messages_dirty"), "{plan}");
    assert!(!plan.contains("SCAN messages\n"), "{plan}");
}

#[test]
fn sync_lookups_use_the_mailbox_and_uid_key() {
    let storage = storage();
    let mailbox = MailboxId::new(1);

    for query in [
        newest_refs_query(mailbox, 500),
        refs_in_query(mailbox, &(10..=20)),
    ] {
        let plan = plan(&storage, &query);

        assert!(plan.contains("sqlite_autoindex_messages_1"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
}
