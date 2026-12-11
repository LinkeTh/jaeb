use std::future::Future;
use std::sync::Arc;

use crate::bus::WeakEventBus;
use crate::deps::Deps;
use crate::error::{EventBusError, HandlerResult};
use crate::registry::{ErasedAsyncHandlerFn, ErasedConditionFn, ErasedSyncHandlerFn, EventType, ListenerEntry, ListenerKind};
use crate::subscription::Subscription;
use crate::types::{Event, SubscriptionId, SubscriptionPolicy};

/// Trait for **asynchronous** event handlers.
///
/// Implement this trait on a struct to receive events of type `E`
/// asynchronously. When an event is published:
/// - The event is `Arc`-wrapped once at publish time and shared across all
///   async listeners via `Arc::clone` — no `Clone` bound is required on `E`.
/// - Each invocation is spawned onto the Tokio runtime as tracked async work.
/// - [`EventBus::publish`](crate::EventBus::publish) returns once matching async
///   handler invocations have been spawned, not necessarily completed.
///
/// # Examples
///
/// ```
/// use jaeb::{EventBus, EventHandler, HandlerResult};
///
/// struct OrderPlaced { id: u64 }
///
/// struct EmailNotifier;
///
/// impl EventHandler<OrderPlaced> for EmailNotifier {
///     async fn handle(&self, event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
///         // send email …
///         Ok(())
///     }
/// }
/// ```
pub trait EventHandler<E: Event>: Send + Sync + 'static {
    /// Handle a single published event.
    ///
    /// Called with a shared reference to the event (via `Arc` deref) and a reference to
    /// the bus that dispatched it. The `bus` handle can be used to publish
    /// further events, query [`EventBus::stats`](crate::EventBus::stats), or perform other bus
    /// operations inside the handler body.
    ///
    /// Return `Ok(())` on success or a [`HandlerError`](crate::HandlerError)
    /// on failure. Failures are subject to the listener's
    /// [`SubscriptionPolicy`](crate::SubscriptionPolicy).
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> impl Future<Output = HandlerResult> + Send;

    /// Return an optional human-readable name for this listener.
    ///
    /// The name appears in [`HandlerInfo`](crate::HandlerInfo) (reported by
    /// [`EventBus::stats`](crate::EventBus::stats)) and in
    /// [`DeadLetter::handler_name`](crate::DeadLetter::handler_name).
    ///
    /// Defaults to the handler's type name without its module path (`OrderAuditor`),
    /// or the function name for a plain `fn` item; closures have no name. A
    /// [`SubscriptionPolicy::name`](crate::SubscriptionPolicy::name) overrides it, and the
    /// deprecated standalone `#[handler]` macro (feature `macros`) names it after the function.
    fn name(&self) -> Option<&'static str> {
        short_type_name(std::any::type_name::<Self>())
    }

    /// Decide whether this listener handles `event` at all, like Spring's `@EventListener(condition = ..)`.
    ///
    /// Called at dispatch time in the listener's [`order`](crate::SubscriptionPolicy::order) slot, before the
    /// listener is spawned or takes any concurrency permit. `false` skips the event for this listener only:
    /// no task, no retries, no dead letter, not counted as an invocation or as dropped. A panic here
    /// counts as a panic of [`handle`](Self::handle) for this event (terminal failure, dead letter if enabled).
    ///
    /// Defaults to `true`. Closures get a condition via [`Conditional`]; the deprecated `#[handler]` macro via
    /// `condition = path::to_fn`.
    fn condition(&self, event: &E) -> bool {
        let _ = event;
        true
    }
}

/// Trait for **synchronous** event handlers.
///
/// Implement this trait on a struct to receive events of type `E`
/// synchronously. When an event is published:
/// - The handler is called inline on the publisher's task. Within one publish,
///   lower-`order` sync handlers run first; equal orders keep
///   registration order. Concurrent publishes are not serialized.
/// - [`EventBus::publish`](crate::EventBus::publish) waits for the handler to
///   return before proceeding.
/// - Sync handlers do **not** require `E: Clone` because the original event
///   reference is passed directly.
///
/// Sync handlers use the same [`SubscriptionPolicy`](crate::SubscriptionPolicy)
/// as async handlers, including order and retries.
///
/// # Examples
///
/// ```
/// use jaeb::{EventBus, SyncEventHandler, HandlerResult};
///
/// struct UserDeleted { id: u64 }
///
/// struct AuditLog;
///
/// impl SyncEventHandler<UserDeleted> for AuditLog {
///     fn handle(&self, event: &UserDeleted, _bus: &EventBus) -> HandlerResult {
///         // write to audit log …
///         Ok(())
///     }
/// }
/// ```
pub trait SyncEventHandler<E: Event>: Send + Sync + 'static {
    /// Handle a single published event synchronously.
    ///
    /// Called with a shared reference to the event and a reference to the bus
    /// that dispatched it. A sync handler cannot `.await`, so it publishes
    /// follow-up events with [`EventBus::publish_detached`](crate::EventBus::publish_detached).
    ///
    /// Return `Ok(())` on success or a [`HandlerError`](crate::HandlerError)
    /// on failure. Failures are retried per the listener's
    /// [`SubscriptionPolicy`](crate::SubscriptionPolicy); after the last attempt
    /// the error is returned from [`EventBus::publish`](crate::EventBus::publish)
    /// as [`EventBusError::HandlerFailed`](crate::EventBusError::HandlerFailed)
    /// and every later listener (sync and async) is skipped (no dead letter is emitted).
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> HandlerResult;

    /// Return an optional human-readable name for this listener.
    ///
    /// See [`EventHandler::name`] for details.
    fn name(&self) -> Option<&'static str> {
        short_type_name(std::any::type_name::<Self>())
    }

    /// Decide whether this listener handles `event` at all, like Spring's `@EventListener(condition = ..)`.
    ///
    /// Called in the listener's [`order`](crate::SubscriptionPolicy::order) slot; `false` skips the event for
    /// this listener only (not an invocation: no retries, no error). A panic here counts as a panic of
    /// [`handle`](Self::handle): `publish` returns
    /// [`EventBusError::HandlerFailed`](crate::EventBusError::HandlerFailed) and later listeners do not run.
    /// Also honored for dead-letter listeners (e.g. to filter on `dead_letter.event.name()`).
    ///
    /// Defaults to `true`. See [`EventHandler::condition`].
    fn condition(&self, event: &E) -> bool {
        let _ = event;
        true
    }
}

/// Wraps a handler with a condition: the listener skips events for which `condition` returns `false`.
///
/// Mainly for closures, which cannot override [`EventHandler::condition`] /
/// [`SyncEventHandler::condition`]. A wrapped struct handler keeps its own condition (both must pass)
/// and its [`name`](EventHandler::name).
///
/// ```
/// use jaeb::{Conditional, EventBus, HandlerResult};
///
/// struct Order { amount: u64 }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.subscribe(Conditional::new(
///     |order: &Order, _: &EventBus| -> HandlerResult { println!("big order: {}", order.amount); Ok(()) },
///     |order: &Order| order.amount >= 1_000,
/// ))
/// .expect("subscribe");
/// ```
pub struct Conditional<H, P> {
    handler: H,
    condition: P,
}

impl<H, P> Conditional<H, P> {
    /// Wrap `handler` so it only receives events for which `condition` returns `true`.
    pub const fn new(handler: H, condition: P) -> Self {
        Self { handler, condition }
    }
}

impl<E, H, P> EventHandler<E> for Conditional<H, P>
where
    E: Event,
    H: EventHandler<E>,
    P: Fn(&E) -> bool + Send + Sync + 'static,
{
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> impl Future<Output = HandlerResult> + Send {
        self.handler.handle(event, bus)
    }

    fn name(&self) -> Option<&'static str> {
        self.handler.name()
    }

    fn condition(&self, event: &E) -> bool {
        (self.condition)(event) && self.handler.condition(event)
    }
}

impl<E, H, P> SyncEventHandler<E> for Conditional<H, P>
where
    E: Event,
    H: SyncEventHandler<E>,
    P: Fn(&E) -> bool + Send + Sync + 'static,
{
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> HandlerResult {
        self.handler.handle(event, bus)
    }

    fn name(&self) -> Option<&'static str> {
        self.handler.name()
    }

    fn condition(&self, event: &E) -> bool {
        (self.condition)(event) && self.handler.condition(event)
    }
}

/// Last top-level path segment without generics: `app::Auditor<T>` -> `Auditor`, `<app::Foo as app::Tr>::m` -> `m`.
/// `None` for closures, fn pointers and boxed `dyn Fn` closures.
fn short_type_name(full: &'static str) -> Option<&'static str> {
    if full.starts_with("fn(") {
        return None;
    }
    let (mut depth, mut start, mut end, mut prev) = (0usize, 0usize, None, ' ');
    for (i, c) in full.char_indices() {
        match c {
            '<' => {
                if depth == 0 && i > start {
                    end.get_or_insert(i);
                }
                depth += 1;
            }
            '>' if prev != '-' => depth = depth.saturating_sub(1),
            ':' if depth == 0 && prev == ':' => {
                start = i + 1;
                end = None;
            }
            _ => {}
        }
        prev = c;
    }
    let end = end.unwrap_or(full.len());
    let segment = &full[start..end];
    let boxed_dyn = full[end..].starts_with("<dyn ");
    (!segment.is_empty() && segment != "{{closure}}" && !boxed_dyn).then_some(segment)
}

/// Marker type that selects **async** dispatch for [`IntoHandler`] (and
/// [`IntoMiddleware`](crate::IntoMiddleware)): the `Mode` of an [`EventHandler<E>`] / `Middleware<E>`.
/// Always inferred; nameable only for a fully spelled-out turbofish.
#[doc(hidden)]
pub struct AsyncMode;
/// Marker type that selects **sync** dispatch for [`IntoHandler`] (and
/// [`IntoMiddleware`](crate::IntoMiddleware)): the `Mode` of a [`SyncEventHandler<E>`] / `SyncMiddleware<E>`.
/// Always inferred; nameable only for a fully spelled-out turbofish.
#[doc(hidden)]
pub struct SyncMode;

pub(crate) mod sealed {
    /// Seals [`IntoHandler`](crate::IntoHandler): only the blanket impls over the handler traits exist.
    pub trait Handler<E, Mode> {}
    /// Seals [`IntoMiddleware`](crate::IntoMiddleware): only the blanket impls over the middleware traits exist.
    pub trait Middleware<E, Mode> {}
}

impl<E: Event, H: EventHandler<E>> sealed::Handler<E, AsyncMode> for H {}
impl<E: Event, H: SyncEventHandler<E>> sealed::Handler<E, SyncMode> for H {}

/// Type-erases a concrete handler into the internal representation
/// expected by the bus registry.
///
/// This trait is implemented for:
/// - Types implementing [`EventHandler<E>`] (`Mode = AsyncMode`), including
///   `Fn(E, EventBus) -> impl Future<Output = HandlerResult>` closures / function pointers.
/// - Types implementing [`SyncEventHandler<E>`] (`Mode = SyncMode`), including
///   `Fn(&E, &EventBus) -> HandlerResult` closures / function pointers.
///
/// The `Mode` type parameter is inferred by the compiler from the concrete
/// handler type; callers never need to name it explicitly.
///
/// It is sealed: it cannot be implemented outside jaeb, only through its blanket
/// implementations over [`EventHandler`] and [`SyncEventHandler`].
#[allow(private_interfaces)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a jaeb event handler",
    note = "implement `EventHandler<E>` or `SyncEventHandler<E>`, or pass a closure: sync `|e: &E, bus: &EventBus| -> HandlerResult`, async `|e: E, bus: EventBus| async move {{ .. }}`",
    note = "a closure that fails here may only lack argument type annotations: write `|e: &E, bus: &EventBus|` (sync) or `|e: E, bus: EventBus|` (async), or wrap it: `jaeb::sync_handler_fn::<E, _>(|e, bus| ..)` / `jaeb::async_handler_fn::<E, _, _>(|e, bus| async move {{ .. }})`",
    note = "only async closures take the event by value and need `E: Clone`"
)]
pub trait IntoHandler<E: Event, Mode>: sealed::Handler<E, Mode> {
    #[doc(hidden)]
    fn into_handler(self, id: SubscriptionId, subscription_policy: SubscriptionPolicy, bus: WeakEventBus) -> ListenerEntry;
}

#[allow(private_interfaces)]
impl<E, H> IntoHandler<E, AsyncMode> for H
where
    E: Event,
    H: EventHandler<E>,
{
    fn into_handler(self, id: SubscriptionId, subscription_policy: SubscriptionPolicy, bus: WeakEventBus) -> ListenerEntry {
        let name = self.name();
        let handler = Arc::new(self);
        let for_condition = Arc::clone(&handler);
        // A mismatched type is passed through, so `handle` reports the mismatch as an error.
        let condition: ErasedConditionFn = Arc::new(move |event| event.downcast_ref::<E>().is_none_or(|e| for_condition.condition(e)));
        let typed_fn: ErasedAsyncHandlerFn = Arc::new(move |event: EventType| {
            let handler = Arc::clone(&handler);
            let bus = bus.upgrade();
            let event = event.downcast::<E>();
            Box::pin(async move {
                let bus = bus?;
                let event = event.map_err(|_| "event type mismatch")?;
                handler.handle(&event, &bus).await
            })
        });
        ListenerEntry {
            id,
            kind: ListenerKind::Async(typed_fn),
            condition,
            subscription_policy,
            name,
            limit: None,
            wildcard: false,
            // Placeholder: `subscribe_internal` (the only caller) sets the real label after applying the policy name.
            #[cfg(feature = "metrics")]
            metrics_label: metrics::SharedString::const_str(""),
        }
    }
}

#[allow(private_interfaces)]
impl<E, H> IntoHandler<E, SyncMode> for H
where
    E: Event,
    H: SyncEventHandler<E>,
{
    // `_bus` is unused: dispatch passes the (strong) bus to every call, so none is upgraded per call.
    fn into_handler(self, id: SubscriptionId, subscription_policy: SubscriptionPolicy, _bus: WeakEventBus) -> ListenerEntry {
        let name = self.name();
        let handler = Arc::new(self);
        let for_condition = Arc::clone(&handler);
        let condition: ErasedConditionFn = Arc::new(move |event| event.downcast_ref::<E>().is_none_or(|e| for_condition.condition(e)));
        let typed_fn: ErasedSyncHandlerFn = Arc::new(move |event: &(dyn std::any::Any + Send + Sync), bus: &crate::EventBus| {
            let Some(event) = event.downcast_ref::<E>() else {
                return Err("event type mismatch".into());
            };
            handler.handle(event, bus)
        });
        ListenerEntry {
            id,
            kind: ListenerKind::Sync(typed_fn),
            condition,
            subscription_policy,
            name,
            limit: None,
            wildcard: false,
            // Placeholder: `subscribe_internal` (the only caller) sets the real label after applying the policy name.
            #[cfg(feature = "metrics")]
            metrics_label: metrics::SharedString::const_str(""),
        }
    }
}

/// Async closures and function pointers `Fn(E, EventBus) -> Fut` are async handlers.
/// The `Arc`-shared event is cloned for each call, so `E: Clone` is required here.
impl<E, F, Fut> EventHandler<E> for F
where
    E: Event + Clone,
    F: Fn(E, crate::bus::EventBus) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = HandlerResult> + Send + 'static,
{
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> impl Future<Output = HandlerResult> + Send {
        self(event.clone(), bus.clone())
    }
}

/// Closures and function pointers `Fn(&E, &EventBus) -> HandlerResult` are sync handlers.
impl<E, F> SyncEventHandler<E> for F
where
    E: Event,
    F: Fn(&E, &crate::bus::EventBus) -> HandlerResult + Send + Sync + 'static,
{
    fn handle(&self, event: &E, bus: &crate::bus::EventBus) -> HandlerResult {
        self(event, bus)
    }
}

// ── HandlerDescriptor / DeadLetterDescriptor ──────────────────────────────────

/// Trait for types that can register themselves as a handler on an [`EventBus`](crate::EventBus)
/// using dependencies supplied by a [`Deps`] container.
///
/// This is the primary extension point for the builder-first registration
/// pattern. Types implementing this trait are passed to
/// [`EventBusBuilder::handler`](crate::EventBusBuilder::handler) and are
/// registered during [`build`](crate::EventBusBuilder::build).
///
/// # Manual implementation
///
/// Implement it to build a handler from dependencies in [`Deps`] at build time (the
/// deprecated `#[handler]` macro, feature `macros`, generated it). An implementation
/// looks like:
///
/// ```rust
/// use jaeb::{Deps, EventBus, EventHandler, HandlerDescriptor, HandlerResult, Subscription, EventBusError};
///
/// struct OrderPlaced { pub id: u64 }
///
/// struct NotifyHandler;
///
/// impl EventHandler<OrderPlaced> for NotifyHandler {
///     async fn handle(&self, event: &OrderPlaced, _bus: &EventBus) -> HandlerResult { Ok(()) }
/// }
///
/// impl HandlerDescriptor for NotifyHandler {
///     fn register(&self, bus: &EventBus, _deps: &Deps) -> Result<Subscription, EventBusError> {
///         bus.subscribe::<OrderPlaced, _, _>(NotifyHandler)
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a handler descriptor",
    note = "for a `#[handler] fn on_order`, register the generated struct: `.handler(OnOrderHandler)`",
    note = "a `#[dead_letter_handler]` struct is registered with `.dead_letter(..)`, not `.handler(..)`"
)]
pub trait HandlerDescriptor: Send + Sync + 'static {
    /// Register this handler on `bus`, resolving any dependencies from `deps`.
    ///
    /// Called once per descriptor during [`EventBusBuilder::build`](crate::EventBusBuilder::build).
    /// The returned [`Subscription`] is kept alive by the bus registry.
    fn register(&self, bus: &crate::bus::EventBus, deps: &Deps) -> Result<Subscription, EventBusError>;
}

/// Trait for types that register a **dead-letter** handler on an [`EventBus`](crate::EventBus).
///
/// This is a separate trait from [`HandlerDescriptor`] so that passing a
/// dead-letter handler to [`EventBusBuilder::handler`](crate::EventBusBuilder::handler)
/// — instead of the correct
/// [`EventBusBuilder::dead_letter`](crate::EventBusBuilder::dead_letter) — is
/// a **compile-time error**.
///
/// Dead-letter handlers may be sync or async ([`SyncEventHandler<DeadLetter>`](crate::SyncEventHandler)
/// or [`EventHandler<DeadLetter>`](crate::EventHandler)). The `dead_letter`
/// flag on their subscription policy is forced to `false` to prevent infinite
/// recursion.
///
/// # Manual implementation
///
/// ```rust
/// use jaeb::{DeadLetter, DeadLetterDescriptor, Deps, EventBus, EventBusError, HandlerResult, Subscription, SyncEventHandler};
///
/// struct LogDeadLetters;
///
/// impl SyncEventHandler<DeadLetter> for LogDeadLetters {
///     fn handle(&self, dl: &DeadLetter, _bus: &EventBus) -> HandlerResult {
///         eprintln!("dead letter: {:?}", dl);
///         Ok(())
///     }
/// }
///
/// impl DeadLetterDescriptor for LogDeadLetters {
///     fn register_dead_letter(&self, bus: &EventBus, _deps: &Deps) -> Result<Subscription, EventBusError> {
///         bus.subscribe_dead_letters(LogDeadLetters)
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a dead-letter descriptor",
    note = "for a `#[dead_letter_handler] fn on_dead_letter`, register the generated struct: `.dead_letter(OnDeadLetterHandler)`"
)]
pub trait DeadLetterDescriptor: Send + Sync + 'static {
    /// Register this dead-letter handler on `bus`, resolving any dependencies
    /// from `deps`.
    ///
    /// Called once per descriptor during [`EventBusBuilder::build`](crate::EventBusBuilder::build).
    fn register_dead_letter(&self, bus: &crate::bus::EventBus, deps: &Deps) -> Result<Subscription, EventBusError>;
}

#[cfg(test)]
mod tests {
    use super::short_type_name;

    #[test]
    fn short_type_name_strips_path_and_generics() {
        assert_eq!(short_type_name("app::audit::OrderAuditor"), Some("OrderAuditor"));
        assert_eq!(short_type_name("app::Wrapper<app::Inner>"), Some("Wrapper"));
        assert_eq!(short_type_name("Plain"), Some("Plain"));
        assert_eq!(short_type_name("app::main::{{closure}}"), None);
        assert_eq!(short_type_name("fn(&app::Ping, &jaeb::EventBus) -> jaeb::HandlerResult"), None);
        assert_eq!(short_type_name("<app::Foo as app::Tr>::handle"), Some("handle"));
        assert_eq!(short_type_name("app::W<u8>::handle"), Some("handle"));
        assert_eq!(short_type_name("app::main::{{closure}}::Inner"), Some("Inner"));
        assert_eq!(short_type_name("app::W<app::main::{{closure}}>"), Some("W"));
        assert_eq!(short_type_name("app::W<alloc::boxed::Box<dyn core::ops::Fn() -> u8>>"), Some("W"));
        assert_eq!(
            short_type_name("alloc::boxed::Box<dyn core::ops::function::Fn(&app::Ping, &jaeb::EventBus) -> jaeb::HandlerResult + Send + Sync>"),
            None
        );
    }
}
