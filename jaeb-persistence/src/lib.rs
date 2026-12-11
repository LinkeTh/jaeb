//! Database transaction adapters for [jaeb](https://docs.rs/jaeb)'s transactional events.
//!
//! Use it through jaeb's features (`jaeb = { features = ["sqlx"] }`), which add
//! `TransactionalEvents::commit_with(tx)`: commit the database transaction, then publish the
//! buffered events only if that succeeded. This crate holds only the DB side, so it does not
//! depend on jaeb (jaeb depends on it).
//!
//! Backends, each behind a feature: `sqlx` (`sqlx::Transaction` for any database).
#![forbid(unsafe_code)]

use std::future::Future;

/// A database transaction that can be committed.
///
/// Implemented for `sqlx::Transaction` with the `sqlx` feature. For another transaction type,
/// implement it on a local newtype that wraps it.
pub trait DbTransaction: Send {
    /// The database error returned by a failed commit.
    type Error;

    /// Commit the transaction.
    fn commit(self) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

#[cfg(feature = "sqlx")]
impl<DB: sqlx::Database> DbTransaction for sqlx::Transaction<'_, DB> {
    type Error = sqlx::Error;

    fn commit(self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        sqlx::Transaction::commit(self)
    }
}
