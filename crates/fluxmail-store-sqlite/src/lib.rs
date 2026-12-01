//! SQLite storage for the FluxMail engine: the local client's database.
//!
//! One file per engine, schema versioned with `PRAGMA user_version` and
//! migrated forward on open. A database written by a newer build is refused
//! rather than guessed at.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fluxmail_engine::{Storage, StorageError};
use fluxmail_proto::{Account, AccountId, EmailAddress, Failure, FailureKind, NewAccount};
use rusqlite::{Connection, params};

/// Schema steps; the database's `user_version` is the number applied.
/// Append only: a released step never changes.
const MIGRATIONS: &[&str] = &["CREATE TABLE accounts (
        id INTEGER PRIMARY KEY,
        display_name TEXT NOT NULL,
        address TEXT NOT NULL UNIQUE COLLATE NOCASE
    ) STRICT;"];

/// A [`Storage`] in one SQLite database.
#[derive(Debug)]
pub struct SqliteStorage {
    connection: Connection,
}

/// Why a database could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("cannot create the database directory {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("the database has schema version {found}, newer than this build's {supported}")]
    TooNew { found: i64, supported: i64 },
}

impl From<OpenError> for Failure {
    fn from(error: OpenError) -> Self {
        Failure::new(FailureKind::Unavailable, error.to_string())
    }
}

impl SqliteStorage {
    /// Opens or creates the database at `path`, creating its directory.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|source| OpenError::CreateDir {
                path: dir.to_owned(),
                source,
            })?;
        }
        Self::init(Connection::open(path)?)
    }

    /// A private database that lives as long as the storage.
    pub fn open_in_memory() -> Result<Self, OpenError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut connection: Connection) -> Result<Self, OpenError> {
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", true)?;
        // In-memory databases answer "memory"; either answer is fine.
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        migrate(&mut connection)?;
        Ok(Self { connection })
    }
}

fn migrate(connection: &mut Connection) -> Result<(), OpenError> {
    let current: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let supported = (1_i64..)
        .zip(MIGRATIONS)
        .last()
        .map_or(0, |(version, _)| version);
    if current > supported {
        return Err(OpenError::TooNew {
            found: current,
            supported,
        });
    }
    for (version, step) in (1_i64..)
        .zip(MIGRATIONS)
        .skip_while(|(version, _)| *version <= current)
    {
        let transaction = connection.transaction()?;
        transaction.execute_batch(step)?;
        transaction.pragma_update(None, "user_version", version)?;
        transaction.commit()?;
    }
    Ok(())
}

impl Storage for SqliteStorage {
    fn accounts(&self) -> Result<Vec<Account>, StorageError> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT id, display_name, address FROM accounts ORDER BY id")
            .map_err(StorageError::backend)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(StorageError::backend)?;
        rows.map(|row| {
            let (id, display_name, address) = row.map_err(StorageError::backend)?;
            Ok(Account {
                id: AccountId::new(id),
                display_name,
                address: EmailAddress::parse(&address).map_err(StorageError::backend)?,
            })
        })
        .collect()
    }

    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "INSERT INTO accounts (display_name, address) VALUES (?1, ?2) RETURNING id",
            )
            .map_err(StorageError::backend)?;
        let id = statement
            .query_row(
                params![account.display_name, account.address.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|error| {
                if is_unique_violation(&error) {
                    StorageError::Duplicate
                } else {
                    StorageError::backend(error)
                }
            })?;
        Ok(Account {
            id: AccountId::new(id),
            display_name: account.display_name.clone(),
            address: account.address.clone(),
        })
    }

    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
        let deleted = self
            .connection
            .execute("DELETE FROM accounts WHERE id = ?1", [id.get()])
            .map_err(StorageError::backend)?;
        Ok(deleted > 0)
    }
}

fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}
