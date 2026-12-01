//! Plumbing shared by the storage operations.

use sea_orm::{
    DatabaseConnection, DatabaseTransaction, DbErr, SqliteTransactionMode, TransactionOptions,
    TransactionTrait,
};

use fluxmail_engine::StorageError;

/// Rows or ids bound to one statement. SQLite's bundled build allows far
/// more variables; staying well below keeps statements small and the same
/// code safe against a smaller limit.
pub(crate) const CHUNK: usize = 400;

pub(crate) fn backend(error: DbErr) -> StorageError {
    StorageError::backend(error)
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
