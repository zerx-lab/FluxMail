//! Bringing a database file to the schema this build reads and writes.
//!
//! `PRAGMA user_version` counts the applied [`MIGRATIONS`]. Opening a database
//! that has steps pending first checks it is intact, backs it up, and then
//! applies each step in its own transaction together with the version bump:
//! a step that fails leaves the database as it was. A database written by a
//! newer build is refused without being touched.
//!
//! Development builds additionally run SeaORM's schema sync from the
//! entities (see [`SchemaMode`]), so an edited entity shows up in the
//! database before its migration is written.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr};

use crate::OpenError;

/// How long a statement waits for another connection's lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many integrity problems an error reports.
const PROBLEMS_SHOWN: usize = 5;

/// Schema steps; the database's `user_version` is the number applied.
/// Append only: a released step never changes, and an entity edit comes with
/// the step that makes the same change.
///
/// Step 1 (accounts) is released. Step 2 adds server settings to `accounts`
/// (all `NULL` while the account is not configured) and the tables
/// synchronization fills:
///
/// - `path`, `sender` and `recipients` hold JSON; roles and security are the
///   text of `convert::role_text` and `convert::security_text`.
/// - A mailbox's `status_*` columns are the server's last report
///   (`MailboxStatus`), `NULL` together before the first sync.
/// - Raw bodies sit in `message_bodies`, away from the rows lists scan.
/// - `messages_by_mailbox_date` serves a folder's pages and
///   `messages_by_date` an all-accounts page by role: it carries
///   `mailbox_id`, so the role test needs no message row. `messages_dirty`
///   holds only the few messages whose flags still have to reach the server.
pub(crate) const MIGRATIONS: &[&str] = &[
    "CREATE TABLE accounts (
        id INTEGER PRIMARY KEY,
        display_name TEXT NOT NULL,
        address TEXT NOT NULL UNIQUE COLLATE NOCASE
    ) STRICT;",
    "ALTER TABLE accounts ADD COLUMN incoming_host TEXT;
    ALTER TABLE accounts ADD COLUMN incoming_port INTEGER;
    ALTER TABLE accounts ADD COLUMN incoming_security TEXT;
    ALTER TABLE accounts ADD COLUMN outgoing_host TEXT;
    ALTER TABLE accounts ADD COLUMN outgoing_port INTEGER;
    ALTER TABLE accounts ADD COLUMN outgoing_security TEXT;
    ALTER TABLE accounts ADD COLUMN username TEXT;

    CREATE TABLE mailboxes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        remote TEXT NOT NULL,
        path TEXT NOT NULL,
        role TEXT NOT NULL,
        total INTEGER NOT NULL DEFAULT 0,
        unread INTEGER NOT NULL DEFAULT 0,
        uid_validity INTEGER,
        status_uid_validity INTEGER,
        status_uid_next INTEGER,
        status_exists INTEGER,
        status_unseen INTEGER,
        status_mod_seq INTEGER,
        UNIQUE (account_id, remote),
        CHECK ((status_uid_validity IS NULL) = (status_exists IS NULL)
           AND (status_uid_validity IS NULL) = (status_unseen IS NULL))
    ) STRICT;

    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        mailbox_id INTEGER NOT NULL REFERENCES mailboxes (id) ON DELETE CASCADE,
        uid INTEGER NOT NULL,
        subject TEXT NOT NULL,
        sender TEXT,
        recipients TEXT NOT NULL,
        date INTEGER NOT NULL,
        seen INTEGER NOT NULL,
        flagged INTEGER NOT NULL,
        answered INTEGER NOT NULL,
        draft INTEGER NOT NULL,
        size INTEGER NOT NULL,
        dirty INTEGER NOT NULL DEFAULT 0,
        preview TEXT,
        UNIQUE (mailbox_id, uid)
    ) STRICT;

    CREATE TABLE message_bodies (
        message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
        raw BLOB NOT NULL
    ) STRICT;

    CREATE INDEX messages_by_mailbox_date ON messages (mailbox_id, date DESC, id DESC);
    CREATE INDEX messages_by_date ON messages (date DESC, id DESC, mailbox_id);
    CREATE INDEX messages_dirty ON messages (mailbox_id, uid) WHERE dirty = 1;",
];

/// How [`SqliteStorage`](crate::SqliteStorage) brings a database's schema up
/// to date when it opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaMode {
    /// Applies the pending migration steps. The release default: the
    /// database changes only through reviewed, versioned steps.
    Migrate,
    /// Applies the pending steps, then lets SeaORM add what the entities
    /// have and the database lacks (tables, columns, unique keys), logging
    /// each addition as a warning. The debug-build default; it never drops
    /// or alters anything.
    MigrateThenSync,
}

impl Default for SchemaMode {
    fn default() -> Self {
        if cfg!(debug_assertions) {
            Self::MigrateThenSync
        } else {
            Self::Migrate
        }
    }
}

/// Sets `connection` up and migrates its database with `steps`.
///
/// `backup_base` is the database file, when there is one: a database with
/// pending steps is copied next to it first.
pub(crate) fn prepare(
    connection: &mut Connection,
    steps: &[&str],
    backup_base: Option<&Path>,
) -> Result<(), OpenError> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    let current = user_version(connection)?;
    let supported = i64::try_from(steps.len()).unwrap_or(i64::MAX);
    if current > supported {
        return Err(OpenError::TooNew {
            found: current,
            supported,
        });
    }

    if current > 0 && current < supported {
        check_integrity(connection)?;
        if let Some(base) = backup_base {
            back_up(connection, base, current)?;
        }
    }

    // In-memory databases answer "memory"; either answer is fine.
    connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    connection.pragma_update(None, "foreign_keys", true)?;

    for (version, step) in (1_i64..)
        .zip(steps)
        .skip_while(|(version, _)| *version <= current)
    {
        apply(connection, version, step)
            .map_err(|source| OpenError::Migration { version, source })?;
    }
    Ok(())
}

/// One step and its version bump, or neither.
fn apply(connection: &mut Connection, version: i64, step: &str) -> rusqlite::Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(step)?;
    transaction.pragma_update(None, "user_version", version)?;
    transaction.commit()
}

fn user_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Refuses a database SQLite finds damaged: migrating one would bury the
/// damage under a new schema. SQLite reports the worst damage as an error
/// of the check itself rather than as an answer.
fn check_integrity(connection: &Connection) -> Result<(), OpenError> {
    let answers = quick_check(connection).map_err(|error| match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => OpenError::Corrupt {
            problems: error.to_string(),
        },
        _ => OpenError::Sqlite(error),
    })?;
    if answers.len() == 1 && answers.first().is_some_and(|answer| answer == "ok") {
        return Ok(());
    }
    Err(OpenError::Corrupt {
        problems: answers
            .into_iter()
            .take(PROBLEMS_SHOWN)
            .collect::<Vec<_>>()
            .join("; "),
    })
}

fn quick_check(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare("PRAGMA quick_check")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect()
}

/// The file the backup of version `version` of `base` is kept in.
pub(crate) fn backup_path(base: &Path, version: i64) -> PathBuf {
    let mut name = OsString::from(base.as_os_str());
    name.push(format!(".v{version}.bak"));
    PathBuf::from(name)
}

/// Copies the database to `<base>.v<version>.bak`, replacing the backup of an
/// earlier attempt only once the new copy is complete.
fn back_up(connection: &Connection, base: &Path, version: i64) -> Result<(), OpenError> {
    let target = backup_path(base, version);
    let fail = |source: Box<dyn std::error::Error + Send + Sync>| OpenError::Backup {
        path: target.clone(),
        source,
    };
    let mut partial = OsString::from(target.as_os_str());
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let text = partial
        .to_str()
        .ok_or_else(|| fail("the path is not valid UTF-8".into()))?;

    match fs::remove_file(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(fail(Box::new(error))),
    }
    connection
        .execute("VACUUM INTO ?1", [text])
        .map_err(|error| fail(Box::new(error)))?;
    fs::rename(&partial, &target).map_err(|error| fail(Box::new(error)))
}

/// Development builds: adds to the database what the entities define and it
/// lacks, and warns about each addition, since each needs a migration step.
pub(crate) fn sync_entities(db: &DatabaseConnection) -> Result<(), OpenError> {
    let before = snapshot(db)?;
    db.get_schema_registry(crate::ENTITY_PREFIX).sync(db)?;
    let after = snapshot(db)?;
    let changes = changes(&before, &after);
    if !changes.is_empty() {
        log::warn!(
            "schema sync changed the database; write a migration step for: {}",
            changes.join("; ")
        );
    }
    Ok(())
}

/// Every schema object's name and SQL, whitespace-normalized.
pub(crate) fn snapshot(db: &DatabaseConnection) -> Result<BTreeMap<String, String>, DbErr> {
    let master = Alias::new("sqlite_master");
    let (name, sql) = (Alias::new("name"), Alias::new("sql"));
    let query = Query::select()
        .columns([name.clone(), sql.clone()])
        .from(master)
        .and_where(Expr::col(sql.clone()).is_not_null())
        .to_owned();
    db.query_all(&query)?
        .iter()
        .map(|row| {
            let name: String = row.try_get("", "name")?;
            let sql: String = row.try_get("", "sql")?;
            Ok((name, sql.split_whitespace().collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

/// What differs between two snapshots, one line per object.
pub(crate) fn changes(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut changes = Vec::new();
    for (name, sql) in after {
        match before.get(name) {
            None => changes.push(format!("added {name}: {sql}")),
            Some(old) if old != sql => changes.push(format!("changed {name}: {old} -> {sql}")),
            Some(_) => {}
        }
    }
    for name in before.keys().filter(|name| !after.contains_key(*name)) {
        changes.push(format!("dropped {name}"));
    }
    changes
}

#[cfg(test)]
mod tests;
