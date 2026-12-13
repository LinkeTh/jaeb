use std::any::TypeId;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use tracing::debug;

use crate::error::EventBusError;
use crate::registry::dispatch::{AsyncTaskScope, DispatchChain, IN_DISPATCH};
use crate::registry::{AsyncWaiter, DispatchContext, dispatch_with_snapshot};
use crate::types::Event;

use super::EventBus;

impl EventBus {
    /// Publish an event to all registered listeners.
    ///
    /// Dispatch behaviour depends on handler type:
    /// - **Sync handlers** run inline; `publish` waits for each one to return.
    /// - **Async handlers** are spawned as tracked async tasks; `publish`
    ///   returns once all matching async listeners have been *spawned*, not
    ///   necessarily completed.
    ///
    /// Sync and async listeners share one order (`order` ascending, ties by
    /// registration order): each async listener is spawned when reached, each
    /// sync listener runs inline. If a sync listener fails terminally (retries
    /// exhausted, or a panic), every later listener (sync and async) is skipped
    /// and the error is returned to the caller, while async listeners already
    /// spawned keep running. No dead letter is emitted for a failing sync listener.
    ///
    /// Events with no registered listeners (and no global middleware) are
    /// dropped without dispatching; this is logged as a debug-level `publish.no_listener` event.
    ///
    /// # Errors
    ///
    /// - [`EventBusError::Stopped`] — the bus has been shut down.
    /// - [`EventBusError::UnsupportedEventType`] — `E` is a reference type (`&X`), publish the owned `X`; or an
    ///   `Arc<X>` / `Box<X>`, use [`publish_arc`](Self::publish_arc) or publish `*boxed`; or [`AnyEvent`](crate::AnyEvent).
    /// - [`EventBusError::MiddlewareRejected`] — a middleware rejected the event.
    /// - [`EventBusError::MiddlewarePanicked`] — a middleware panicked.
    /// - [`EventBusError::HandlerFailed`] — a sync listener failed terminally.
    #[must_use = "publish returns a Future that must be awaited, and a Result that should not be discarded"]
    pub async fn publish<E>(&self, event: E) -> Result<(), EventBusError>
    where
        E: Event,
    {
        // After the stopped check, so a stopped bus reports `Stopped` for every event type.
        let _dispatch = self.begin_dispatch()?;
        super::subscribe::reject_unsupported_event_type::<E>()?;
        self.dispatch_accepted(Arc::new(event), None).await
    }

    /// Publish an already `Arc`-shared event as `E`, without copying it.
    ///
    /// Dispatches exactly like [`publish`](Self::publish): listeners of `E` (not of `Arc<E>`, which is
    /// rejected as an event type) receive it. Events are `Arc`-shared internally anyway, so this only
    /// skips the wrapping; `E` needs no `Clone`.
    ///
    /// ```rust
    /// use std::sync::Arc;
    /// use jaeb::{EventBus, HandlerResult};
    ///
    /// struct Report { rows: Vec<u64> }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _sub = bus.subscribe(|r: &Report, _: &EventBus| -> HandlerResult { assert_eq!(r.rows.len(), 3); Ok(()) })?;
    /// let report = Arc::new(Report { rows: vec![1, 2, 3] });
    /// bus.publish_arc(Arc::clone(&report)).await?;
    /// # bus.shutdown().await
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Same as [`publish`](Self::publish).
    #[must_use = "publish_arc returns a Future that must be awaited, and a Result that should not be discarded"]
    pub async fn publish_arc<E>(&self, event: Arc<E>) -> Result<(), EventBusError>
    where
        E: Event,
    {
        let _dispatch = self.begin_dispatch()?;
        super::subscribe::reject_unsupported_event_type::<E>()?;
        self.dispatch_accepted(event, None).await
    }

    /// Publish an event like [`publish`](Self::publish), then wait until every async
    /// listener task this publish spawned has finished, including its retries and the
    /// delivery of its [`DeadLetter`](crate::DeadLetter) (if enabled).
    ///
    /// Dispatch is exactly that of `publish` (middleware, order, conditions, backpressure,
    /// [`publish_permit_timeout`](crate::EventBusBuilder::publish_permit_timeout)). Only this
    /// publish's own listener tasks are awaited: not other publishes running concurrently, and
    /// not follow-up events those listeners publish. Listeners skipped by their condition or
    /// dropped by their [`max_concurrent`](crate::SubscriptionPolicy::max_concurrent) limit
    /// were never spawned and are not failures. There is no deadline of its own: a hanging
    /// listener is bounded by its `timeout` / the bus `handler_timeout`.
    ///
    /// If `publish` itself fails (a sync listener fails terminally, a middleware rejects the
    /// event, ...), the async listeners spawned before the failure are still awaited and then
    /// that error is returned; their own failures are then only logged and dead-lettered as usual.
    ///
    /// Dropping the returned future stops the waiting only: the spawned listeners keep running
    /// as after `publish`.
    ///
    /// # Errors
    ///
    /// Everything [`publish`](Self::publish) returns, plus:
    /// - [`EventBusError::AsyncHandlersFailed`] — at least one async listener failed terminally
    ///   (after its retries); the others still ran to completion.
    /// - [`EventBusError::ShutdownTimeout`] — a timed-out [`shutdown`](Self::shutdown) aborted
    ///   one of the awaited listener tasks. If the timeout hits while this publish is still dispatching
    ///   (waiting for a permit), `publish`'s [`EventBusError::Stopped`] is returned instead.
    /// - [`EventBusError::WouldDeadlock`]
    ///   — called from inside an async listener of this bus (or code it awaits, such as an async
    ///   middleware of a nested publish) while
    ///   [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async) is set: the
    ///   listener holds a permit while waiting for tasks that need one, which can deadlock.
    ///   Without the limit this is allowed. Also when a listener of this publish waits for a
    ///   [`max_concurrent`](crate::SubscriptionPolicy::max_concurrent) slot ([`WhenFull::Wait`](crate::WhenFull::Wait))
    ///   that the calling task holds (e.g. a listener waiting on its own event type, or a dead-letter listener
    ///   on the failed listener's type), or that a `publish_and_wait` caller waiting for this task holds; the
    ///   listeners spawned before it are still awaited.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};
    ///
    /// struct Import { rows: u32 }
    ///
    /// struct Indexer;
    ///
    /// impl EventHandler<Import> for Indexer {
    ///     async fn handle(&self, event: &Import, _bus: &EventBus) -> HandlerResult {
    ///         if event.rows == 0 {
    ///             return Err("nothing to index".into());
    ///         }
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _sub = bus.subscribe(Indexer)?;
    ///
    /// // Returns once `Indexer` has finished.
    /// bus.publish_and_wait(Import { rows: 10 }).await?;
    ///
    /// match bus.publish_and_wait(Import { rows: 0 }).await {
    ///     Err(EventBusError::AsyncHandlersFailed { failures, .. }) => assert_eq!(failures.len(), 1),
    ///     other => panic!("expected AsyncHandlersFailed, got {other:?}"),
    /// }
    /// bus.shutdown().await
    /// # }
    /// ```
    #[must_use = "publish_and_wait returns a Future that must be awaited, and a Result that should not be discarded"]
    pub async fn publish_and_wait<E>(&self, event: E) -> Result<(), EventBusError>
    where
        E: Event,
    {
        let dispatch = self.begin_dispatch()?;
        super::subscribe::reject_unsupported_event_type::<E>()?;
        // The marker survives awaited nested dispatches, so their async middleware is caught too.
        if self.inner.async_limit.is_some() && AsyncTaskScope::current_is(self.id()) {
            return Err(EventBusError::WouldDeadlock);
        }
        let (tx, mut outcomes) = tokio::sync::mpsc::unbounded_channel();
        let waiter = AsyncWaiter {
            tx,
            spawned: AtomicUsize::new(0),
        };
        let dispatched = self.dispatch_accepted(Arc::new(event), Some(&waiter)).await;
        // The dispatch is over; the spawned tasks are tracked (and drained by shutdown) on their own.
        drop(dispatch);
        let spawned = waiter.spawned.into_inner();
        drop(waiter.tx);

        // Ends once every task's sender is gone: reported, or dropped by a shutdown-timeout abort.
        let mut reported = 0;
        let mut failures = Vec::new();
        while let Some((index, failure)) = outcomes.recv().await {
            reported += 1;
            failures.extend(failure.map(|failure| (index, failure)));
        }
        dispatched?;
        if reported < spawned {
            return Err(EventBusError::ShutdownTimeout);
        }
        if failures.is_empty() {
            return Ok(());
        }
        failures.sort_unstable_by_key(|(index, _)| *index);
        Err(EventBusError::AsyncHandlersFailed {
            event_name: std::any::type_name::<E>(),
            failures: failures.into_iter().map(|(_, failure)| failure).collect(),
        })
    }

    /// Publish an event from code that cannot `.await`, such as a
    /// [`SyncEventHandler`](crate::SyncEventHandler) publishing a follow-up event.
    ///
    /// The event is accepted immediately and dispatched exactly like
    /// [`publish`](Self::publish), but in a background task, so the caller
    /// neither waits for its listeners nor sees their result. A dispatch
    /// failure (middleware rejection, terminal sync listener failure) is logged
    /// as `publish_detached.failed`.
    ///
    /// Unlike Spring's in-listener `publishEvent`, the follow-up is not ordered:
    /// it may run concurrently with the remaining listeners of the current event,
    /// and two detached publishes may be dispatched in either order.
    ///
    /// # Shutdown
    ///
    /// An event accepted here (`Ok(())` returned) counts as an in-flight
    /// publish from that moment on: a later [`shutdown`](Self::shutdown) waits
    /// for its dispatch and the async listeners it spawns, subject to
    /// [`shutdown_timeout`](crate::EventBusBuilder::shutdown_timeout).
    ///
    /// # Panics
    ///
    /// Panics when called outside a Tokio runtime. Listeners always run inside
    /// one, so calling it from a listener is safe.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus no longer accepts events, or
    /// [`EventBusError::UnsupportedEventType`] if `E` is a reference type or a wrapper; the event is dropped. Failures of the detached publish itself (a failing sync
    /// listener, a middleware rejection) are not returned: they are logged as
    /// `publish_detached.failed`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jaeb::{EventBus, HandlerResult, SyncEventHandler};
    ///
    /// struct OrderPlaced { id: u64 }
    /// struct SendReceipt { order_id: u64 }
    ///
    /// struct OnOrderPlaced;
    ///
    /// impl SyncEventHandler<OrderPlaced> for OnOrderPlaced {
    ///     fn handle(&self, event: &OrderPlaced, bus: &EventBus) -> HandlerResult {
    ///         // `Stopped` only means the bus is shutting down; don't fail the current event for it.
    ///         if let Err(err) = bus.publish_detached(SendReceipt { order_id: event.id }) {
    ///             eprintln!("receipt not sent: {err}");
    ///         }
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _sub = bus.subscribe(OnOrderPlaced)?;
    /// bus.publish(OrderPlaced { id: 1 }).await?;
    /// bus.shutdown().await?; // also waits for the detached SendReceipt publish
    /// # Ok(())
    /// # }
    /// ```
    pub fn publish_detached<E>(&self, event: E) -> Result<(), EventBusError>
    where
        E: Event,
    {
        // Taken before returning `Ok`, so shutdown's dispatch drain waits for this publish.
        let dispatch = self.begin_owned_dispatch()?;
        super::subscribe::reject_unsupported_event_type::<E>()?;
        let bus = self.clone();
        let task = async move {
            let _dispatch = dispatch;
            if let Err(err) = bus.dispatch_accepted(Arc::new(event), None).await {
                tracing::error!(event = std::any::type_name::<E>(), error = %err, "publish_detached.failed");
            }
        };

        #[cfg(feature = "trace")]
        let task = tracing::Instrument::instrument(task, tracing::Span::current());

        // Rejected only after a timed-out shutdown; dropping the task releases the dispatch guard.
        if self.inner.tracker.spawn_tracked(task) {
            Ok(())
        } else {
            Err(EventBusError::Stopped)
        }
    }

    pub(super) async fn dispatch_accepted<E>(&self, event: Arc<E>, waiter: Option<&AsyncWaiter>) -> Result<(), EventBusError>
    where
        E: Event,
    {
        // A guard, not `load_full`: no refcount traffic on the shared snapshot per publish. Held for one dispatch
        // only (a swap meanwhile pays the guard's debt; past 8 per thread, arc-swap falls back to a full load).
        let snapshot = self.inner.snapshot.load();
        let slot = snapshot.slot_for(TypeId::of::<E>());
        if slot.is_none() && snapshot.global_middlewares.is_empty() && !self.inner.waiters.observes(TypeId::of::<E>()) {
            debug!(event = std::any::type_name::<E>(), "publish.no_listener");
            // `run_middlewares` counts every other publish; this one never reaches it.
            #[cfg(feature = "metrics")]
            metrics::counter!("eventbus.publish", "event" => std::any::type_name::<E>()).increment(1);
            return Ok(());
        }

        let dispatch_ctx = DispatchContext {
            bus: self,
            waiter,
            #[cfg(feature = "trace")]
            parent_span: tracing::Span::current(),
        };
        let dispatch = dispatch_with_snapshot(
            snapshot.as_ref(),
            slot.map(AsRef::as_ref),
            event,
            std::any::type_name::<E>(),
            &dispatch_ctx,
        );
        // Keep the ids of enclosing dispatches (of other buses) awaiting this one: they are still in flight.
        IN_DISPATCH.scope(DispatchChain::enter(self.id()), dispatch).await
    }
}
