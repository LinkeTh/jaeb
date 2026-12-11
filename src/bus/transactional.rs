//! Transactional (deferred) publishing: buffer events, publish them on commit.

use std::future::Future;
use std::pin::Pin;

use tracing::{debug, warn};

use super::EventBus;
use crate::error::EventBusError;
use crate::types::Event;

type PublishFuture<'a> = Pin<Box<dyn Future<Output = Result<(), EventBusError>> + Send + 'a>>;
type PendingPublish = Box<dyn for<'a> FnOnce(&'a EventBus) -> PublishFuture<'a> + Send + Sync>;

impl EventBus {
    /// Start a transactional publishing scope, like Spring's
    /// `@TransactionalEventListener(phase = AFTER_COMMIT)` seen from the publisher's side.
    ///
    /// Events passed to [`TransactionalEvents::publish`] are only buffered;
    /// [`commit`](TransactionalEvents::commit) publishes them in order, while
    /// [`rollback`](TransactionalEvents::rollback) or dropping the scope discards them.
    /// Typical use: buffer domain events while a database transaction is open and
    /// commit them only after the database commit succeeded.
    ///
    /// The scope holds a strong [`EventBus`] handle: keep it short-lived (one
    /// request / one unit of work), it keeps the bus alive until it is dropped.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jaeb::{EventBus, HandlerResult, SyncEventHandler};
    ///
    /// struct OrderPlaced { id: u64 }
    ///
    /// struct SendReceipt;
    /// impl SyncEventHandler<OrderPlaced> for SendReceipt {
    ///     fn handle(&self, event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
    ///         println!("receipt for order {}", event.id);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _sub = bus.subscribe(SendReceipt)?;
    ///
    /// let mut events = bus.transactional();
    /// events.publish(OrderPlaced { id: 1 })?; // buffered, nothing dispatched yet
    /// // ... write the order to the database, commit it ...
    /// events.commit().await?; // now SendReceipt runs
    /// # Ok(())
    /// # }
    /// ```
    pub fn transactional(&self) -> TransactionalEvents {
        TransactionalEvents {
            bus: self.clone(),
            pending: Vec::new(),
        }
    }
}

/// A buffer of events that are published only when [`commit`](Self::commit) is called.
///
/// Created by [`EventBus::transactional`]. Events of different types can be
/// mixed; they are published in the order they were buffered, each through the
/// normal [`EventBus::publish`] (middleware, ordering and failure semantics apply
/// at commit time). [`rollback`](Self::rollback), or dropping the scope without
/// committing, discards every buffered event (logged as a debug-level
/// `transactional.discarded` event when the buffer was not empty).
///
/// The type is `Send + Sync`, so it can be held across `.await` points in
/// handlers or web requests. It holds a strong [`EventBus`] handle.
#[must_use = "buffered events are discarded unless `commit` is awaited"]
pub struct TransactionalEvents {
    pub(crate) bus: EventBus,
    pending: Vec<PendingPublish>,
}

impl TransactionalEvents {
    /// Buffer `event` for publication on [`commit`](Self::commit). Nothing is dispatched now.
    ///
    /// # Errors
    ///
    /// [`EventBusError::UnsupportedEventType`] if `E` is a reference type (`&X`) or a wrapper
    /// (`Arc<X>`, `Box<X>`, `AnyEvent`); the event is not buffered. Whether the
    /// bus is stopped is checked at commit time, not here.
    pub fn publish<E>(&mut self, event: E) -> Result<(), EventBusError>
    where
        E: Event,
    {
        super::subscribe::reject_unsupported_event_type::<E>()?;
        self.pending
            .push(Box::new(move |bus: &EventBus| -> PublishFuture<'_> { Box::pin(bus.publish(event)) }));
        Ok(())
    }

    /// Number of buffered events.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// `true` if no event is buffered.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Publish every buffered event, in buffer order, via [`EventBus::publish`].
    ///
    /// A failing publish does not stop the others: the remaining events are still
    /// published and the **first** error is returned; later errors are logged at
    /// WARN as `transactional.publish_failed`. If the bus reports
    /// [`EventBusError::Stopped`], it accepts no further events, so the remaining
    /// ones are discarded (logged once as `transactional.publish_failed` with the
    /// `discarded` count) and the first error is returned.
    ///
    /// Not cancel-safe: if the returned future is dropped midway, the events not
    /// yet published are discarded.
    ///
    /// # Errors
    ///
    /// The first error returned by [`EventBus::publish`] for a buffered event.
    pub async fn commit(mut self) -> Result<(), EventBusError> {
        let pending = std::mem::take(&mut self.pending);
        let total = pending.len();
        let mut first_err = None;
        for (index, publish) in pending.into_iter().enumerate() {
            let Err(err) = publish(&self.bus).await else { continue };
            let stopped = matches!(err, EventBusError::Stopped);
            if first_err.is_some() || stopped {
                let discarded = if stopped { total - index - 1 } else { 0 };
                warn!(error = %err, index, discarded, "transactional.publish_failed");
            }
            first_err.get_or_insert(err);
            if stopped {
                break;
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Discard every buffered event. Same as dropping the scope.
    pub fn rollback(self) {}
}

impl Drop for TransactionalEvents {
    fn drop(&mut self) {
        if !self.pending.is_empty() {
            debug!(count = self.pending.len(), "transactional.discarded");
        }
    }
}

impl std::fmt::Debug for TransactionalEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransactionalEvents")
            .field("bus", &self.bus)
            .field("pending", &self.pending.len())
            .finish()
    }
}
