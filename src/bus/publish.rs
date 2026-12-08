use std::any::TypeId;
use std::sync::Arc;

use tracing::{debug, warn};

use crate::error::EventBusError;
use crate::registry::dispatch::IN_DISPATCH;
use crate::registry::{DispatchContext, dispatch_with_snapshot};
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
    /// dropped without allocating; this is logged as a debug-level `publish.no_listener` event, or a
    /// WARN when the type is a wrapper such as `Arc<X>` or `Box<X>` (its own event type: listeners of
    /// `X` never see it).
    ///
    /// # Errors
    ///
    /// - [`EventBusError::Stopped`] — the bus has been shut down.
    /// - [`EventBusError::InvalidConfig`] with [`ConfigError::ReferenceEventType`](crate::ConfigError::ReferenceEventType)
    ///   — `E` is a reference type (`&X`); publish the owned `X`.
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
        super::subscribe::reject_reference_event::<E>()?;
        self.dispatch_accepted(event).await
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
    /// [`EventBusError::InvalidConfig`] if `E` is a reference type; the event is dropped. Failures of the detached publish itself (a failing sync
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
        super::subscribe::reject_reference_event::<E>()?;
        let bus = self.clone();
        let task = async move {
            let _dispatch = dispatch;
            if let Err(err) = bus.dispatch_accepted(event).await {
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

    async fn dispatch_accepted<E>(&self, event: E) -> Result<(), EventBusError>
    where
        E: Event,
    {
        let snapshot = self.inner.snapshot.load_full();
        let slot = snapshot.by_type.get(&TypeId::of::<E>());
        if slot.is_none() {
            let event_name = std::any::type_name::<E>();
            // `Arc<X>` / `Box<X>` is its own event type: listeners of `X` never see it, so say so loudly.
            // Match the path's last segment: the `type_name` prefix (`alloc::sync::`, ...) is not stable across toolchains.
            let inner = event_name.split_once('<').and_then(|(path, rest)| {
                let wrapper = path.rsplit("::").next() == Some("Arc") || path.rsplit("::").next() == Some("Box");
                wrapper.then(|| rest.strip_suffix('>')).flatten()
            });
            match inner {
                Some(inner) => warn!(
                    event = event_name,
                    inner_type = inner,
                    hint = "publishing a wrapper type; listeners subscribe the inner type",
                    "publish.no_listener"
                ),
                None => debug!(event = event_name, "publish.no_listener"),
            }
        }
        if slot.is_none() && snapshot.global_middlewares.is_empty() {
            // `run_middlewares` counts every other publish; this one never reaches it.
            #[cfg(feature = "metrics")]
            metrics::counter!("eventbus.publish", "event" => std::any::type_name::<E>()).increment(1);
            return Ok(());
        }

        let dispatch_ctx = DispatchContext {
            bus: self,
            #[cfg(feature = "trace")]
            parent_span: tracing::Span::current(),
        };
        let dispatch = dispatch_with_snapshot(
            snapshot.as_ref(),
            slot.map(AsRef::as_ref),
            Arc::new(event),
            std::any::type_name::<E>(),
            &dispatch_ctx,
        );
        IN_DISPATCH.scope(self.id(), dispatch).await
    }
}
