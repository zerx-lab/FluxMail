//! Plumbing shared by the storage operations.

use sea_orm::SqliteTransactionMode;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, QueryResult,
    SqlErr, Statement, TransactionOptions, TransactionTrait, Value,
};

use fluxmail_engine::StorageError;

/// Rows or ids bound to one statement. SQLite's bundled build allows far
/// more variables; staying well below keeps statements small and the same
/// code safe against a smaller limit.
pub(crate) const CHUNK: usize = 400;

pub(crate) fn backend(error: DbErr) -> StorageError {
    use sea_orm::RuntimeErr::Rusqlite;
    if let DbErr::Exec(Rusqlite(err)) | DbErr::Query(Rusqlite(err)) | DbErr::Conn(Rusqlite(err)) =
        &error
        && err.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)
    {
        return StorageError::Full;
    }
    StorageError::backend(error)
}

/// [`backend`], except that a uniqueness violation is
/// [`StorageError::Duplicate`].
pub(crate) fn duplicate_or_backend(error: DbErr) -> StorageError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => StorageError::Duplicate,
        _ => backend(error),
    }
}

/// Runs `body` in one transaction that takes the write lock up front, so it
/// cannot fail halfway for another connection's write, and commits when
/// `body` succeeds. Any error rolls everything back.
pub(crate) fn write<T>(
    db: &DatabaseConnection,
    body: impl FnOnce(&DatabaseTransaction) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let transaction = db
        .begin_with_options(TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..TransactionOptions::default()
        })
        .map_err(backend)?;
    match body(&transaction) {
        Ok(value) => {
            transaction.commit().map_err(backend)?;
            Ok(value)
        }
        Err(error) => {
            if let Err(failure) = transaction.rollback() {
                log::warn!("cannot roll back a failed transaction: {failure}");
            }
            Err(error)
        }
    }
}

/// Runs a statement written as SQL, with its positional `?` values; returns
/// the rows it changed.
pub(crate) fn exec(
    db: &impl ConnectionTrait,
    sql: &str,
    values: Vec<Value>,
) -> Result<u64, StorageError> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .map(|result| result.rows_affected())
    .map_err(backend)
}

/// Runs a query written as SQL, with its positional `?` values.
pub(crate) fn query(
    db: &impl ConnectionTrait,
    sql: &str,
    values: Vec<Value>,
) -> Result<Vec<QueryResult>, StorageError> {
    db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .map_err(backend)
}

/// `n` comma-separated `?`, for an `IN (…)` list.
pub(crate) fn placeholders(n: usize) -> String {
    let mut text = String::with_capacity(n * 2);
    for index in 0..n {
        if index > 0 {
            text.push(',');
        }
        text.push('?');
    }
    text
}

/// Ids as statement values.
pub(crate) fn id_values(ids: &[i64]) -> Vec<Value> {
    ids.iter().map(|&id| Value::from(id)).collect()
}

/// Reads a column of a raw row.
pub(crate) fn column<T: sea_orm::TryGetable>(
    row: &QueryResult,
    name: &str,
) -> Result<T, StorageError> {
    row.try_get("", name).map_err(backend)
}
