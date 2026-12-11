//! Commit a database transaction and a [`TransactionalEvents`] scope together (`persistence` feature;
//! `sqlx` implements [`DbTransaction`] for `sqlx::Transaction`).

use std::fmt;

pub use jaeb_persistence::DbTransaction;

use crate::{EventBusError, TransactionalEvents};

/// Why [`TransactionalEvents::commit_with`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum CommitError<DbErr> {
    /// The database commit failed; no buffered event was published.
    Database(DbErr),
    /// The bus was already stopped, so the transaction was rolled back (dropped uncommitted) and no
    /// buffered event was published: committing would have saved the data and lost its events.
    Stopped,
    /// The database commit succeeded, but publishing a buffered event failed.
    /// Holds the first publish error; the remaining events were still published, except after
    /// [`EventBusError::Stopped`] (the bus stopped mid-commit): then the rest were discarded.
    Events(EventBusError),
}

impl<DbErr: fmt::Display> fmt::Display for CommitError<DbErr> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "database commit failed: {err}"),
            Self::Stopped => write!(f, "event bus is stopped; the database transaction was rolled back"),
            Self::Events(err) => write!(f, "database committed, but publishing events failed: {err}"),
        }
    }
}

impl<DbErr: std::error::Error + 'static> std::error::Error for CommitError<DbErr> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Events(err) => Some(err),
            Self::Stopped => None,
        }
    }
}

impl TransactionalEvents {
    /// Commit `tx`, then, only if the database commit succeeded, publish the buffered events
    /// (Spring's `@TransactionalEventListener(phase = AFTER_COMMIT)`).
    ///
    /// If the database commit fails, the events are discarded and [`CommitError::Database`] is
    /// returned. If it succeeds, every buffered event is published as by
    /// [`commit`](Self::commit); the first publish error is returned as [`CommitError::Events`]
    /// (the data is committed at that point).
    ///
    /// If the bus is already stopped (and this is not the bus's own work during the shutdown drain, whose
    /// publishes are still accepted) and events are buffered, `tx` is dropped uncommitted (rolled back)
    /// and [`CommitError::Stopped`] is returned, so the data is never saved without its events. A bus
    /// that stops between the database commit and the publishes still yields `CommitError::Events(Stopped)`.
    ///
    /// Works with any [`DbTransaction`]: the `sqlx` feature implements it for `sqlx::Transaction`,
    /// so it fits plain axum handlers as well as summer-rs.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut tx = pool.begin().await?;
    /// let mut events = bus.transactional();
    /// sqlx::query("INSERT INTO orders (id) VALUES (?)").bind(id).execute(&mut *tx).await?;
    /// events.publish(OrderPlaced { id })?;
    /// events.commit_with(tx).await?; // DB commit first, then OrderPlaced is published
    /// ```
    pub async fn commit_with<T: DbTransaction>(self, tx: T) -> Result<(), CommitError<T::Error>> {
        if !self.is_empty() && !self.bus.accepts_publish() {
            return Err(CommitError::Stopped);
        }
        tx.commit().await.map_err(CommitError::Database)?;
        self.commit().await.map_err(CommitError::Events)
    }
}
