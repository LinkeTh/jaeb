use std::any::TypeId;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::error::{ConfigError, EventBusError};
use crate::handler::{IntoHandler, SyncEventHandler, SyncMode};
use crate::middleware::{Middleware, SyncMiddleware, TypedMiddleware, TypedSyncMiddleware};
use crate::registry::{ErasedMiddleware, EventType, ListenerKind, TypedMiddlewareSlot};
use crate::subscription::Subscription;
use crate::types::{DeadLetter, Event, RetryStrategy, SubscriptionId, SubscriptionPolicy};

use super::EventBus;

impl EventBus {
    /// Register a handler for event type `E` using the bus's default
    /// subscription policy.
    ///
    /// The dispatch mode (async vs sync) is inferred from the handler type:
    /// - Types implementing [`EventHandler<E>`](crate::EventHandler) are dispatched
    ///   asynchronously — `publish` spawns a task and may return before the handler
    ///   finishes. The event is `Arc`-wrapped internally; no `Clone` bound is required.
    /// - Types implementing [`SyncEventHandler<E>`](crate::SyncEventHandler) are
    ///   dispatched synchronously — `publish` waits for the handler to return before
    ///   proceeding.
    /// - Closures/function pointers `Fn(E, EventBus) -> impl Future<Output = HandlerResult>`
    ///   select async dispatch (the event is cloned per call, so `E: Clone`).
    /// - Closures/function pointers `Fn(&E, &EventBus) -> HandlerResult` select sync dispatch.
    ///
    /// Returns a [`Subscription`] handle. The listener remains active until the
    /// subscription is explicitly unsubscribed or the bus is shut down.
    ///
    /// # Errors
    ///
    /// - [`EventBusError::Stopped`] if the bus has already been shut down.
    /// - [`EventBusError::InvalidConfig`] with [`ConfigError::AsyncDeadLetterListener`] if an async
    ///   handler is subscribed to [`DeadLetter`]. Use [`subscribe_dead_letters`](Self::subscribe_dead_letters),
    ///   which rejects async handlers at compile time.
    /// - [`EventBusError::InvalidConfig`] with [`ConfigError::ReferenceEventType`] if the event type is a
    ///   reference, as with the async closure `|e: &X, bus: EventBus| async move { .. }` (write `|e: X, bus: EventBus|`).
    pub fn subscribe<E, H, M>(&self, handler: H) -> Result<Subscription, EventBusError>
    where
        E: Event,
        H: IntoHandler<E, M>,
    {
        self.subscribe_internal(handler, self.inner.default_policy)
    }

    /// Register a handler for event type `E` with an explicit subscription
    /// policy.
    ///
    /// Behaves the same as [`subscribe`](Self::subscribe) but uses `policy`
    /// **instead of** the bus-level default subscription policy. Start from
    /// [`default_policy`](Self::default_policy) to keep the bus-wide settings:
    ///
    /// ```
    /// use jaeb::{EventBus, HandlerResult, SubscriptionPolicy};
    ///
    /// struct Ping;
    ///
    /// let bus = EventBus::builder()
    ///     .default_subscription_policy(SubscriptionPolicy::default().with_dead_letter(false))
    ///     .build()
    ///     .expect("build bus");
    /// let policy = bus.default_policy().with_max_retries(2); // keeps dead_letter = false
    /// bus.subscribe_with_policy(|_: &Ping, _: &EventBus| -> HandlerResult { Ok(()) }, policy)
    ///     .expect("subscribe");
    /// ```
    ///
    /// # Errors
    ///
    /// Same as [`subscribe`](Self::subscribe), plus [`EventBusError::InvalidConfig`] with
    /// [`ConfigError::ZeroHandlerTimeout`] if `policy.timeout` is zero, [`ConfigError::ZeroConcurrency`]
    /// if `policy.max_concurrent` is zero, or
    /// [`ConfigError::InvalidRetryStrategy`] for an exponential strategy with a zero `base` or `max < base`.
    pub fn subscribe_with_policy<E, H, M>(&self, handler: H, policy: SubscriptionPolicy) -> Result<Subscription, EventBusError>
    where
        E: Event,
        H: IntoHandler<E, M>,
    {
        self.subscribe_internal(handler, policy)
    }

    fn subscribe_internal<E: Event, H: IntoHandler<E, M>, M>(
        &self,
        handler: H,
        subscription_policy: SubscriptionPolicy,
    ) -> Result<Subscription, EventBusError> {
        // Checked before the config check below so every call after shutdown reports `Stopped`.
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        reject_reference_event::<E>()?;
        if subscription_policy.timeout == Some(std::time::Duration::ZERO) {
            return Err(ConfigError::ZeroHandlerTimeout.into());
        }
        if subscription_policy.max_concurrent == Some(0) {
            return Err(ConfigError::ZeroConcurrency.into());
        }
        if let Some(strategy) = subscription_policy.retry_strategy {
            validate_retry_strategy(strategy)?;
        }
        // Placeholder id: the real one is taken only after the DeadLetter check, so that rejection uses up no id.
        let mut listener = handler.into_handler(SubscriptionId::listener(0), subscription_policy, self.downgrade());
        // Dead letters are delivered only to sync listeners; an async one would never run.
        if TypeId::of::<E>() == TypeId::of::<DeadLetter>() && matches!(listener.kind, ListenerKind::Async(_)) {
            return Err(ConfigError::AsyncDeadLetterListener.into());
        }
        if let (ListenerKind::Async(_), Some(max)) = (&listener.kind, subscription_policy.max_concurrent) {
            listener.limit = Some(Arc::new(Semaphore::new(max.min(Semaphore::MAX_PERMITS))));
        }
        let id = self.next_listener_id();
        listener.id = id;
        // An empty name means "no name", as in the macros (`name = ""`).
        listener.name = subscription_policy.name.or(listener.name).filter(|n| !n.is_empty());
        let name = listener.name;
        #[cfg(feature = "metrics")]
        {
            listener.metrics_label = name.map_or_else(|| id.to_string().into(), metrics::SharedString::const_str);
        }
        #[cfg(feature = "trace")]
        tracing::trace!("event_bus.subscribe {:?}", name);

        self.mutate(|registry| {
            registry.add_listener(TypeId::of::<E>(), std::any::type_name::<E>(), listener);
            true
        })?;
        Ok(Subscription::new(id, name, self))
    }

    /// Register a sync handler that receives [`DeadLetter`] events.
    ///
    /// Dead-letter listeners must be **synchronous** ([`SyncEventHandler<DeadLetter>`]).
    /// The listener's own `dead_letter` flag is forced to `false` to prevent
    /// infinite recursion (a failure in a dead-letter listener cannot produce
    /// another dead letter). A failing dead-letter listener is only logged; it
    /// does not stop the other dead-letter listeners.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn subscribe_dead_letters<H>(&self, handler: H) -> Result<Subscription, EventBusError>
    where
        H: SyncEventHandler<DeadLetter>,
    {
        let policy = SubscriptionPolicy::default().with_dead_letter(false);
        self.subscribe_internal::<DeadLetter, _, SyncMode>(handler, policy)
    }

    /// Add a global async middleware that intercepts **all** event types.
    ///
    /// Middleware runs before any listener receives an event. If the middleware
    /// returns [`MiddlewareDecision::Reject`](crate::MiddlewareDecision::Reject),
    /// the event is dropped and [`EventBusError::MiddlewareRejected`] is returned
    /// to the caller.
    ///
    /// Global middlewares run in registration order. Returns a [`Subscription`]
    /// that can be used to remove the middleware via [`unsubscribe`](Self::unsubscribe).
    ///
    /// Global middleware does **not** see the [`DeadLetter`] events the bus delivers, so an allow-list
    /// cannot drop failure records by accident. To filter dead letters, add a
    /// typed middleware for `DeadLetter`; a rejection is logged as `dead_letter.dropped`.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn add_middleware<M: Middleware>(&self, middleware: M) -> Result<Subscription, EventBusError> {
        let mw = Arc::new(middleware);
        let erased = ErasedMiddleware::Async(Arc::new(move |event_name: &'static str, event: EventType| {
            let mw = Arc::clone(&mw);
            Box::pin(async move { mw.process(event_name, event.as_ref()).await }) as Pin<Box<dyn Future<Output = _> + Send>>
        }));

        self.add_global_middleware(erased)
    }

    /// Add a global **sync** middleware that intercepts all event types.
    ///
    /// Behaves like [`add_middleware`](Self::add_middleware) but the middleware
    /// function is synchronous and runs inline during dispatch.
    ///
    /// Global middleware does **not** see the [`DeadLetter`] events the bus delivers, so an allow-list
    /// cannot drop failure records by accident. To filter dead letters, add a
    /// typed middleware for `DeadLetter`; a rejection is logged as `dead_letter.dropped`.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn add_sync_middleware<M: SyncMiddleware>(&self, middleware: M) -> Result<Subscription, EventBusError> {
        let mw = Arc::new(middleware);
        let erased = ErasedMiddleware::Sync(Arc::new(move |event_name: &'static str, event: &(dyn std::any::Any + Send + Sync)| {
            mw.process(event_name, event)
        }));

        self.add_global_middleware(erased)
    }

    /// Add an async middleware scoped to a single event type `E`.
    ///
    /// Unlike [`add_middleware`](Self::add_middleware), typed middleware only
    /// intercepts events of type `E`. Multiple typed middlewares for the same
    /// type run in registration order.
    ///
    /// Returns a [`Subscription`] that can be used to remove the middleware.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn add_typed_middleware<E, M>(&self, middleware: M) -> Result<Subscription, EventBusError>
    where
        E: Event,
        M: TypedMiddleware<E>,
    {
        let mw = Arc::new(middleware);
        self.add_typed_middleware_erased::<E>(ErasedMiddleware::Async(Arc::new(move |event_name, event: EventType| {
            let mw = Arc::clone(&mw);
            let event = event.downcast::<E>();
            Box::pin(async move {
                match event {
                    Ok(event) => mw.process(event_name, event.as_ref()).await,
                    Err(_) => crate::middleware::MiddlewareDecision::Reject("event type mismatch".to_string()),
                }
            })
        })))
    }

    /// Add a **sync** middleware scoped to a single event type `E`.
    ///
    /// Behaves like [`add_typed_middleware`](Self::add_typed_middleware) but the
    /// middleware function is synchronous and runs inline during dispatch.
    ///
    /// Returns a [`Subscription`] that can be used to remove the middleware.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn add_typed_sync_middleware<E, M>(&self, middleware: M) -> Result<Subscription, EventBusError>
    where
        E: Event,
        M: TypedSyncMiddleware<E>,
    {
        let mw = Arc::new(middleware);
        self.add_typed_middleware_erased::<E>(ErasedMiddleware::Sync(Arc::new(
            move |event_name, event: &(dyn std::any::Any + Send + Sync)| {
                let Some(event) = event.downcast_ref::<E>() else {
                    return crate::middleware::MiddlewareDecision::Reject("event type mismatch".to_string());
                };
                mw.process(event_name, event)
            },
        )))
    }

    fn add_global_middleware(&self, middleware: ErasedMiddleware) -> Result<Subscription, EventBusError> {
        let id = self.next_middleware_id();
        self.mutate(|registry| {
            registry.add_global_middleware(id, middleware);
            true
        })?;
        Ok(Subscription::new(id, None, self))
    }

    fn add_typed_middleware_erased<E: Event>(&self, middleware: ErasedMiddleware) -> Result<Subscription, EventBusError> {
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        reject_reference_event::<E>()?;
        let id = self.next_middleware_id();
        let slot = TypedMiddlewareSlot { id, middleware };
        self.mutate(|registry| {
            registry.add_typed_middleware(TypeId::of::<E>(), std::any::type_name::<E>(), slot);
            true
        })?;
        Ok(Subscription::new(id, None, self))
    }
}

/// `Event` is implemented for every `Send + Sync + 'static` type, references included: an async closure
/// written `|e: &X, bus: EventBus| async move {..}` subscribes to `&'static X`, which no publish of `X` reaches.
pub(super) fn reject_reference_event<E: Event>() -> Result<(), EventBusError> {
    let type_name = std::any::type_name::<E>();
    if type_name.starts_with('&') {
        return Err(ConfigError::ReferenceEventType { type_name }.into());
    }
    Ok(())
}

/// Exponential back-off with `base == 0` never waits, and `max < base` is a flat `max`: both are typos.
fn validate_retry_strategy(strategy: RetryStrategy) -> Result<(), EventBusError> {
    match strategy {
        RetryStrategy::Exponential { base, max } | RetryStrategy::ExponentialWithJitter { base, max } if base.is_zero() || max < base => {
            Err(ConfigError::InvalidRetryStrategy { base, max }.into())
        }
        _ => Ok(()),
    }
}
