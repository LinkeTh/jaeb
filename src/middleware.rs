//! Middleware traits for cross-cutting event interception.
//!
//! Middlewares run **before** listener dispatch and can inspect (or reject) the events flowing through the
//! bus; their optional `after` hook observes how the dispatch ended. A middleware for event type `E`
//! ([`Middleware<E>`] async, [`SyncMiddleware<E>`] sync) sees only `E`s; one for [`AnyEvent`] is **global** and sees
//! every event type (except the [`DeadLetter`](crate::DeadLetter)s the bus delivers), with
//! [`AnyEvent::name`] and [`AnyEvent::downcast_ref`] to tell them apart. Both are registered with
//! [`EventBus::add_middleware`](crate::EventBus::add_middleware) (or the builder's
//! [`middleware`](crate::EventBusBuilder::middleware)).
//!
//! # Ordering
//!
//! Middlewares execute in FIFO registration order (global first, then typed). The first middleware to
//! return [`MiddlewareDecision::Reject`] short-circuits the pipeline — no
//! further middlewares run and no listeners are invoked.
//!
//! Once the dispatch of a publish ends (every listener reached, or the walk stopped early by a
//! terminal sync failure, a permit timeout, a shutdown, or a middleware rejection/panic), every
//! middleware whose `process` ran and returned [`MiddlewareDecision::Continue`] gets its `after`
//! hook, in **reverse** order (onion: the first middleware sees the dispatch last). A middleware
//! that rejected or panicked, and every middleware after it, gets no `after`. A publish future dropped
//! mid-dispatch still gives each of those middlewares its one `after`, with [`PublishOutcome::cancelled`] set.
//! See [`PublishOutcome`].

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::error::EventBusError;
use crate::registry::{ErasedMiddleware, ErasedProcess, EventType};
use crate::types::{AnyEvent, Event};

/// What a middleware's `after` hook sees once the dispatch of one publish has ended.
///
/// The `after` hooks run synchronously at the end of the dispatch, before `publish` returns (for
/// [`publish_and_wait`](crate::EventBus::publish_and_wait): before it starts waiting for the async listeners).
/// Async listener tasks may still be running then, so their results are **not** included: use
/// [`publish_and_wait`](crate::EventBus::publish_and_wait), the `metrics` feature or the `handler.failed`
/// tracing events to observe them.
#[derive(Debug)]
#[non_exhaustive]
pub struct PublishOutcome<'a> {
    /// What the dispatch returns to the publisher: `Err` for a terminal sync listener failure
    /// ([`EventBusError::HandlerFailed`]), a rejection or panic of a later middleware
    /// ([`EventBusError::MiddlewareRejected`] / [`EventBusError::MiddlewarePanicked`]),
    /// [`EventBusError::PermitTimeout`] or [`EventBusError::Stopped`].
    pub result: Result<(), &'a EventBusError>,
    /// Time from the start of the middleware chain to the end of the dispatch (listener walk).
    pub elapsed: Duration,
    /// Number of async listener tasks this dispatch spawned (listeners skipped by their condition or
    /// dropped by `max_concurrent` are not counted). Their outcome is not part of [`result`](Self::result).
    pub async_spawned: usize,
    /// The publish future was dropped before the dispatch ended (e.g. `tokio::time::timeout` around a
    /// `publish` waiting for a full listener). The hook then runs from that drop: [`result`](Self::result)
    /// is a meaningless `Ok(())`, [`elapsed`](Self::elapsed) runs until the drop, and
    /// [`async_spawned`](Self::async_spawned) counts the tasks spawned before it.
    pub cancelled: bool,
}

/// Decision returned by a middleware after inspecting an event.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MiddlewareDecision {
    /// Allow the event to proceed to listeners (and the next middleware).
    Continue,
    /// Reject the event with a reason string. No listeners will fire.
    Reject(String),
}

/// Async middleware for event type `E`; with `E = `[`AnyEvent`] a global middleware of every event type.
///
/// Implement this for middleware that needs to perform async work (e.g., check
/// an external service, acquire a lock, etc.). It must be a type implementing this trait
/// (closures are not supported); for a one-line filter use a [`SyncMiddleware`] closure instead.
///
/// Calling [`EventBus::shutdown`](crate::EventBus::shutdown) from here closes the bus and drains it in
/// the background (it cannot wait for the publish that is running this middleware).
///
/// ```
/// use jaeb::{AnyEvent, EventBus, Middleware, MiddlewareDecision};
///
/// struct RateLimit;
///
/// impl Middleware<AnyEvent> for RateLimit {
///     async fn process(&self, event: &AnyEvent) -> MiddlewareDecision {
///         tokio::task::yield_now().await; // e.g. ask a rate limiter
///         println!("publishing {}", event.name());
///         MiddlewareDecision::Continue
///     }
/// }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.add_middleware(RateLimit).expect("add middleware");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an async `Middleware<{E}>`",
    note = "async middleware must be a type that implements `Middleware<E>`; closures are only supported for sync middleware (`|event: &E| -> MiddlewareDecision`)"
)]
pub trait Middleware<E: Event>: Send + Sync + 'static {
    /// Inspect the event and decide whether to continue or reject.
    fn process<'a>(&'a self, event: &'a E) -> impl Future<Output = MiddlewareDecision> + Send + 'a;

    /// Called once the dispatch of an event this middleware let through has ended; see [`PublishOutcome`].
    ///
    /// Runs in reverse registration order, inline at the end of the dispatch: keep it short. A panic is
    /// caught and logged as `middleware.after_panicked`; it never changes the publish result. The default does nothing.
    fn after(&self, event: &E, outcome: &PublishOutcome<'_>) {
        let _ = (event, outcome);
    }
}

/// Sync middleware for event type `E`; with `E = `[`AnyEvent`] a global middleware of every event type.
///
/// Implement this for lightweight, non-blocking middleware that can make a decision synchronously.
/// Closures `Fn(&E) -> MiddlewareDecision` implement it too; annotate the parameter type (or wrap the
/// closure in [`middleware_fn::<E, _>`](crate::middleware_fn)):
///
/// ```
/// use jaeb::{AnyEvent, EventBus, MiddlewareDecision};
///
/// struct Order {
///     amount: u64,
/// }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// // Global: every event type.
/// bus.add_middleware(|event: &AnyEvent| {
///     println!("publishing {}", event.name());
///     MiddlewareDecision::Continue
/// })
/// .expect("add middleware");
/// // Typed: only `Order`s.
/// bus.add_middleware(|order: &Order| {
///     if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
/// })
/// .expect("add middleware");
/// ```
///
/// Override [`after`](Self::after) to observe how the dispatch ended:
///
/// ```
/// use jaeb::{AnyEvent, EventBus, MiddlewareDecision, PublishOutcome, SyncMiddleware};
///
/// struct Timing;
///
/// impl SyncMiddleware<AnyEvent> for Timing {
///     fn process(&self, _event: &AnyEvent) -> MiddlewareDecision {
///         MiddlewareDecision::Continue
///     }
///
///     fn after(&self, event: &AnyEvent, outcome: &PublishOutcome<'_>) {
///         println!(
///             "{}: {:?} in {:?}, {} async listener(s) spawned",
///             event.name(),
///             outcome.result,
///             outcome.elapsed,
///             outcome.async_spawned
///         );
///     }
/// }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.add_middleware(Timing).expect("add middleware");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a `SyncMiddleware<{E}>`",
    note = "implement `SyncMiddleware<E>` for a type, or pass a closure `|event: &E| -> MiddlewareDecision` (`E = AnyEvent` for every event type)",
    note = "an unannotated closure infers its types when wrapped: `jaeb::middleware_fn::<E, _>(|event| ..)`"
)]
pub trait SyncMiddleware<E: Event>: Send + Sync + 'static {
    /// Inspect the event and decide whether to continue or reject.
    fn process(&self, event: &E) -> MiddlewareDecision;

    /// Called once the dispatch of an event this middleware let through has ended; see [`PublishOutcome`].
    ///
    /// Runs in reverse registration order, inline at the end of the dispatch: keep it short. A panic is
    /// caught and logged as `middleware.after_panicked`; it never changes the publish result. The default does nothing.
    fn after(&self, event: &E, outcome: &PublishOutcome<'_>) {
        let _ = (event, outcome);
    }
}

/// Closures `Fn(&E) -> MiddlewareDecision` are sync middleware.
impl<E, F> SyncMiddleware<E> for F
where
    E: Event,
    F: Fn(&E) -> MiddlewareDecision + Send + Sync + 'static,
{
    fn process(&self, event: &E) -> MiddlewareDecision {
        self(event)
    }
}

/// A [`Middleware<E>`] or [`SyncMiddleware<E>`] (types and closures), as accepted by
/// [`EventBus::add_middleware`](crate::EventBus::add_middleware). `Mode` (`AsyncMode` or `SyncMode`) only keeps
/// the two blanket impls apart and is always inferred. Sealed: implement [`Middleware<E>`] or
/// [`SyncMiddleware<E>`] instead.
#[allow(private_interfaces)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a jaeb middleware for `{E}`",
    note = "implement `Middleware<E>` (async) or `SyncMiddleware<E>` for a type, or pass a closure `|event: &E| -> MiddlewareDecision`; `E = AnyEvent` makes it global",
    note = "an unannotated closure infers its types when wrapped: `jaeb::middleware_fn::<E, _>(|event| ..)`"
)]
pub trait IntoMiddleware<E: Event, Mode>: crate::handler::sealed::Middleware<E, Mode> {
    #[doc(hidden)]
    fn into_middleware(self) -> ErasedMiddleware;
}

impl<E: Event, M: Middleware<E>> crate::handler::sealed::Middleware<E, crate::handler::AsyncMode> for M {}
impl<E: Event, M: SyncMiddleware<E>> crate::handler::sealed::Middleware<E, crate::handler::SyncMode> for M {}

#[allow(private_interfaces)]
impl<E: Event, M: Middleware<E>> IntoMiddleware<E, crate::handler::AsyncMode> for M {
    fn into_middleware(self) -> ErasedMiddleware {
        let mw = Arc::new(self);
        let after = Arc::clone(&mw);
        ErasedMiddleware {
            process: ErasedProcess::Async(Arc::new(move |event_name, event: EventType| {
                let mw = Arc::clone(&mw);
                let event = owned_event::<E>(event_name, event);
                Box::pin(async move {
                    match event {
                        Some(event) => mw.process(&event).await,
                        None => MiddlewareDecision::Reject("event type mismatch".to_string()),
                    }
                })
            })),
            after: Arc::new(move |event_name, event, outcome| {
                with_event::<E, _>(event_name, event, |event| after.after(event, outcome));
            }),
        }
    }
}

#[allow(private_interfaces)]
impl<E: Event, M: SyncMiddleware<E>> IntoMiddleware<E, crate::handler::SyncMode> for M {
    fn into_middleware(self) -> ErasedMiddleware {
        let mw = Arc::new(self);
        let after = Arc::clone(&mw);
        ErasedMiddleware {
            process: ErasedProcess::Sync(Arc::new(move |event_name, event| {
                with_event::<E, _>(event_name, event, |event| mw.process(event))
                    .unwrap_or_else(|| MiddlewareDecision::Reject("event type mismatch".to_string()))
            })),
            after: Arc::new(move |event_name, event, outcome| {
                with_event::<E, _>(event_name, event, |event| after.after(event, outcome));
            }),
        }
    }
}

fn is_global<E: Event>() -> bool {
    std::any::TypeId::of::<E>() == std::any::TypeId::of::<AnyEvent>()
}

/// Call `f` with the event as `&E`: the event itself, or for a global middleware (`E = AnyEvent`) an
/// [`AnyEvent`] around it (no allocation). `None` on a type mismatch (never reached: middleware is routed by type).
fn with_event<E: Event, R>(event_name: &'static str, event: &EventType, f: impl FnOnce(&E) -> R) -> Option<R> {
    if is_global::<E>() {
        let any = AnyEvent::new(event_name, Arc::clone(event));
        (&any as &dyn std::any::Any).downcast_ref::<E>().map(f)
    } else {
        event.downcast_ref::<E>().map(f)
    }
}

/// The event as an owned `Arc<E>` for an async middleware's future; a global one gets a new `Arc<AnyEvent>`.
fn owned_event<E: Event>(event_name: &'static str, event: EventType) -> Option<Arc<E>> {
    let event = if is_global::<E>() {
        Arc::new(AnyEvent::new(event_name, event)) as EventType
    } else {
        event
    };
    event.downcast::<E>().ok()
}
