use super::*;
use crate::{SchemaMode, SqliteStorage};

/// SQLite's query plan for `sql`, one line per step.
fn plan(sql: &str, values: Vec<Value>) -> String {
    let storage = SqliteStorage::open_in_memory_with(SchemaMode::Migrate).unwrap();
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    storage
        .worker
        .run(move |db| {
            query(db, &explain, values)?
                .iter()
                .map(|row| column::<String>(row, "detail"))
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap()
        .join("\n")
}

/// Each conversation is read once, however long: nothing depends on the
/// message that is updated, and no step reads the whole table.
#[test]
fn muting_what_joined_a_conversation_walks_the_thread_index_once() {
    let plan = plan(MUTE_JOINED, vec!["[1]".into()]);

    assert!(plan.contains("messages_by_thread"), "{plan}");
    assert!(!plan.contains("CORRELATED"), "{plan}");
    assert!(!plan.contains("SCAN messages"), "{plan}");
}
