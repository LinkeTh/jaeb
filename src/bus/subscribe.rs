use std::any::TypeId;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::error::{ConfigError, EventBusError};
use crate::handler::IntoHandler;
use crate::middleware::IntoMiddleware;
use crate::registry::{ErasedMiddleware, ListenerKind, TypedMiddlewareSlot};
use crate::subscription::Subscription;
use crate::types::{AnyEvent, DeadLetter, Event, RetryStrategy, SubscriptionId, SubscriptionPolicy};

use super::EventBus;

impl EventBus {
    /// Register a handler for event type `E` with [`SubscriptionPolicy::default()`].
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
    /// With `E = `[`AnyEvent`] the handler becomes a wildcard listener of every event type, exactly as with
    /// [`subscribe_all`](Self::subscribe_all) (also through [`subscribe_with_policy`](Self::subscribe_with_policy)
    /// and a [`HandlerDescriptor`](crate::HandlerDescriptor)).
    ///
    /// Returns a [`Subscription`] handle. The listener remains active until the
    /// subscription is explicitly unsubscribed or the bus is shut down.
    ///
    /// # Errors
    ///
    /// - [`EventBusError::Stopped`] if the bus has already been shut down.
    /// - [`EventBusError::UnsupportedEventType`] if the event type is a reference, as with the async closure
    ///   `|e: &X, bus: EventBus| async move { .. }` (write `|e: X, bus: EventBus|`), or an `Arc<X>` or `Box<X>`:
    ///   subscribe `X` (an `Arc<X>` is published with [`publish_arc`](Self::publish_arc)).
    pub fn subscribe<E, H, M>(&self, handler: H) -> Result<Subscription, EventBusError>
    where
        E: Event,
        H: IntoHandler<E, M>,
    {
        self.subscribe_internal(handler, SubscriptionPolicy::default())
    }

    /// Register a handler for event type `E` with an explicit subscription
    /// policy.
    ///
    /// Behaves the same as [`subscribe`](Self::subscribe) but uses `policy`
    /// instead of [`SubscriptionPolicy::default()`]:
    ///
    /// ```
    /// use jaeb::{EventBus, HandlerResult, SubscriptionPolicy};
    ///
    /// struct Ping;
    ///
    /// let bus = EventBus::builder().build().expect("build bus");
    /// let policy = SubscriptionPolicy::default().with_order(-10).with_max_retries(2);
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

    /// Register a **wildcard** listener: it receives every published event of every type, as an [`AnyEvent`],
    /// with [`SubscriptionPolicy::default()`].
    ///
    /// Handlers are the same kinds as for [`subscribe`](Self::subscribe) with `E = AnyEvent`:
    /// [`SyncEventHandler<AnyEvent>`](crate::SyncEventHandler), [`EventHandler<AnyEvent>`](crate::EventHandler),
    /// sync closures `|e: &AnyEvent, bus: &EventBus| -> HandlerResult` and async closures
    /// `|e: AnyEvent, bus: EventBus| async move { .. }` (`AnyEvent` is a cheap clone).
    ///
    /// A wildcard listener is an ordinary listener of every event type: it runs after middleware (a rejected
    /// event never reaches it), in the same [`order`](SubscriptionPolicy::order) walk as the type's own listeners
    /// (ties by subscription order), with the same sync/async semantics, retries, timeout, `condition`
    /// (it receives the `&AnyEvent`), `max_concurrent` and dead letters (whose
    /// [`event`](crate::DeadLetter::event) is the original event, not an `AnyEvent` around it). A failing sync wildcard listener fails the publish like any sync listener.
    ///
    /// A shortcut for [`subscribe::<AnyEvent, _, _>`](Self::subscribe); pass a policy with
    /// `subscribe_with_policy::<AnyEvent, _, _>(handler, policy)`.
    ///
    /// It never receives [`DeadLetter`]s (that could loop): subscribe those with
    /// [`subscribe_dead_letters`](Self::subscribe_dead_letters). [`stats`](Self::stats) lists wildcard listeners
    /// in [`BusStats::wildcard_subscriptions`](crate::BusStats::wildcard_subscriptions) only.
    ///
    /// ```
    /// use jaeb::{AnyEvent, EventBus, HandlerResult};
    ///
    /// struct OrderPlaced;
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _audit = bus.subscribe_all(|event: &AnyEvent, _: &EventBus| -> HandlerResult {
    ///     println!("published: {}", event.name());
    ///     Ok(())
    /// })?;
    /// bus.publish(OrderPlaced).await?; // no typed listener needed
    /// # bus.shutdown().await
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn subscribe_all<H, M>(&self, handler: H) -> Result<Subscription, EventBusError>
    where
        H: IntoHandler<AnyEvent, M>,
    {
        self.subscribe_internal(handler, SubscriptionPolicy::default())
    }

    /// `E = AnyEvent` registers a wildcard listener.
    fn subscribe_internal<E: Event, H: IntoHandler<E, M>, M>(
        &self,
        handler: H,
        subscription_policy: SubscriptionPolicy,
    ) -> Result<Subscription, EventBusError> {
        // Checked before the config check below so every call after shutdown reports `Stopped`.
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        // Subscribing `AnyEvent` means a wildcard listener; everywhere else it is a wrapper like `Arc<_>`.
        let wildcard = TypeId::of::<E>() == TypeId::of::<AnyEvent>();
        let is_dead_letter = TypeId::of::<E>() == TypeId::of::<DeadLetter>();
        // A failing dead-letter listener never produces another dead letter.
        let subscription_policy = if is_dead_letter {
            subscription_policy.with_dead_letter(false)
        } else {
            subscription_policy
        };
        if !wildcard {
            reject_unsupported_event_type::<E>()?;
        }
        if subscription_policy.timeout == Some(std::time::Duration::ZERO) {
            return Err(ConfigError::ZeroHandlerTimeout.into());
        }
        if subscription_policy.max_concurrent == Some(0) {
            return Err(ConfigError::ZeroConcurrency.into());
        }
        validate_retry_strategy(subscription_policy.retry_strategy)?;
        // Placeholder id, replaced below.
        let mut listener = handler.into_handler(SubscriptionId::listener(0), subscription_policy, self.downgrade());
        // Dead-letter listeners run inline in the failing listener's task and take no slot.
        if let (ListenerKind::Async(_), Some(max), false) = (&listener.kind, subscription_policy.max_concurrent, is_dead_letter) {
            listener.limit = Some(Arc::new(Semaphore::new(max.min(Semaphore::MAX_PERMITS))));
        }
        let id = self.next_listener_id();
        listener.id = id;
        listener.wildcard = wildcard;
        // An empty name means "no name", as in the macros (`name = ""`).
        listener.name = subscription_policy.name.or(listener.name).filter(|n| !n.is_empty());
        let name = listener.name;
        #[cfg(feature = "metrics")]
        {
            // Constant for unnamed listeners: an id-based label would add a time series per dynamic subscription.
            listener.metrics_label = metrics::SharedString::const_str(name.unwrap_or("unnamed"));
        }
        #[cfg(feature = "trace")]
        tracing::trace!("event_bus.subscribe {:?}", name);

        self.mutate(|registry| {
            if wildcard {
                registry.add_wildcard(listener);
            } else {
                registry.add_listener(TypeId::of::<E>(), std::any::type_name::<E>(), listener);
            }
            true
        })?;
        Ok(Subscription::new(id, name, self))
    }

    /// Register a handler that receives [`DeadLetter`] events.
    ///
    /// Accepts sync and async handlers alike, as [`subscribe`](Self::subscribe) does
    /// ([`SyncEventHandler<DeadLetter>`](crate::SyncEventHandler), [`EventHandler<DeadLetter>`](crate::EventHandler),
    /// or the matching closures). Dead-letter listeners run one after another in their `order`, awaited
    /// inside the failing async listener's task, which keeps its `max_concurrent_async` permit until they
    /// are done. Async ones are not spawned and take no permit of their own, but honor their `condition`
    /// and the bus [`handler_timeout`](crate::EventBusBuilder::handler_timeout).
    ///
    /// The listener gets [`SubscriptionPolicy::default()`] (order `0`). To set its `order`, `name`, retries
    /// or `timeout`, subscribe it with [`subscribe_with_policy::<DeadLetter, _, _>`](Self::subscribe_with_policy)
    /// instead, which is equivalent otherwise.
    ///
    /// The listener's own `dead_letter` flag is forced to `false` to prevent
    /// infinite recursion (a failure in a dead-letter listener cannot produce
    /// another dead letter). A failing dead-letter listener is only logged; it
    /// does not stop the other dead-letter listeners.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn subscribe_dead_letters<H, M>(&self, handler: H) -> Result<Subscription, EventBusError>
    where
        H: IntoHandler<DeadLetter, M>,
    {
        self.subscribe_internal(handler, SubscriptionPolicy::default())
    }

    /// Add a middleware for event type `E`; with `E = `[`AnyEvent`] a **global** middleware of every event type.
    ///
    /// Accepts [`Middleware<E>`](crate::Middleware) (async) and [`SyncMiddleware<E>`](crate::SyncMiddleware)
    /// types, and sync closures `|event: &E| -> MiddlewareDecision` (or [`middleware_fn::<E, _>`](crate::middleware_fn)
    /// for an unannotated closure). Like [`subscribe`](Self::subscribe), `E` is usually inferred from the
    /// middleware; name it with `add_middleware::<E, _, _>(..)` otherwise.
    ///
    /// Middleware runs before any listener receives an event. If it returns
    /// [`MiddlewareDecision::Reject`](crate::MiddlewareDecision::Reject), the event is dropped and
    /// [`EventBusError::MiddlewareRejected`] is returned to the caller (a panic:
    /// [`EventBusError::MiddlewarePanicked`]). Global middlewares run first, then those for the published type,
    /// each in registration order. Returns a [`Subscription`] that can be used to remove the middleware via
    /// [`unsubscribe`](Self::unsubscribe).
    ///
    /// Global middleware does **not** see the [`DeadLetter`] events the bus delivers, so an allow-list
    /// cannot drop failure records by accident. To filter dead letters, add a
    /// middleware for `DeadLetter`; a rejection is logged as `dead_letter.dropped`.
    ///
    /// # Errors
    ///
    /// - [`EventBusError::Stopped`] if the bus has already been shut down.
    /// - [`EventBusError::UnsupportedEventType`] if `E` is a reference, `Arc<X>` or `Box<X>`.
    pub fn add_middleware<E, M, Mode>(&self, middleware: M) -> Result<Subscription, EventBusError>
    where
        E: Event,
        M: IntoMiddleware<E, Mode>,
    {
        self.add_erased_middleware::<E>(middleware.into_middleware())
    }

    /// `add_middleware` after erasure; `E = AnyEvent` means global.
    pub(crate) fn add_erased_middleware<E: Event>(&self, middleware: ErasedMiddleware) -> Result<Subscription, EventBusError> {
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        let global = TypeId::of::<E>() == TypeId::of::<AnyEvent>();
        if !global {
            reject_unsupported_event_type::<E>()?;
        }
        let id = self.next_middleware_id();
        self.mutate(|registry| {
            if global {
                registry.add_global_middleware(id, middleware);
            } else {
                registry.add_typed_middleware(TypeId::of::<E>(), std::any::type_name::<E>(), TypedMiddlewareSlot { id, middleware });
            }
            true
        })?;
        Ok(Subscription::new(id, None, self))
    }
}

/// `Event` is implemented for every `Send + Sync + 'static` type, references included: an async closure
/// written `|e: &X, bus: EventBus| async move {..}` subscribes to `&'static X`, which no publish of `X` reaches.
/// Likewise `Arc<X>` / `Box<X>` are their own types that listeners of `X` never see.
pub(crate) fn reject_unsupported_event_type<E: Event>() -> Result<(), EventBusError> {
    let type_name = std::any::type_name::<E>();
    if type_name.starts_with('&') {
        return Err(EventBusError::UnsupportedEventType { type_name });
    }
    // `AnyEvent` wraps another event: forwarding one would publish it as its own type, not the original.
    if is_wrapper_type_name(type_name) || TypeId::of::<E>() == TypeId::of::<crate::AnyEvent>() {
        return Err(EventBusError::UnsupportedEventType { type_name });
    }
    Ok(())
}

/// `Arc<..>` / `Box<..>` by the last path segment before the first `<`: the `type_name` prefix
/// (`alloc::sync::`, ...) is not stable across toolchains. A user type named `Arc`/`Box` with generics matches too.
/// Only a plain path counts, so tuples, arrays and fn pointers containing an `Arc` (`(Arc<u8>, u32)`) are not wrappers.
fn is_wrapper_type_name(type_name: &str) -> bool {
    type_name.split_once('<').is_some_and(|(path, _)| {
        path.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':') && matches!(path.rsplit("::").next(), Some("Arc" | "Box"))
    })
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
