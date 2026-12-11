//! Identity helpers that let rustc infer closure parameter types.
//!
//! `bus.subscribe(..)` and `add_middleware(..)` take any handler or middleware type, so a closure
//! passed to them directly gets no expected signature and needs annotated parameters. Passing it
//! through one of these functions supplies the `Fn` signature, so `|event, bus| ..` just works.

use std::future::Future;

use crate::bus::EventBus;
use crate::error::HandlerResult;
use crate::middleware::MiddlewareDecision;
use crate::types::Event;

/// A sync middleware closure for event type `E` (global with `E = `[`AnyEvent`](crate::AnyEvent)), with an
/// inferred parameter type.
///
/// Name the event type with a turbofish: `middleware_fn::<Order, _>(|order| ..)`.
///
/// ```
/// use jaeb::{AnyEvent, EventBus, MiddlewareDecision, middleware_fn};
///
/// struct Order { amount: u64 }
///
/// let bus = EventBus::builder()
///     .middleware(middleware_fn::<AnyEvent, _>(|event| {
///         println!("publishing {}", event.name());
///         MiddlewareDecision::Continue
///     }))
///     .middleware(middleware_fn::<Order, _>(|order| {
///         if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
///     }))
///     .build()
///     .expect("build bus");
/// ```
pub fn middleware_fn<E, F>(f: F) -> F
where
    E: Event,
    F: Fn(&E) -> MiddlewareDecision + Send + Sync + 'static,
{
    f
}

/// A sync handler closure for event type `E`, with inferred parameter types.
///
/// Name the event type with a turbofish: `sync_handler_fn::<Order, _>(|order, bus| ..)`.
///
/// ```
/// use jaeb::{EventBus, sync_handler_fn};
///
/// struct Order { id: u64 }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.subscribe(sync_handler_fn::<Order, _>(|order, _bus| {
///     println!("order {}", order.id);
///     Ok(())
/// }))
/// .expect("subscribe");
/// ```
pub fn sync_handler_fn<E, F>(f: F) -> F
where
    E: Event,
    F: Fn(&E, &EventBus) -> HandlerResult + Send + Sync + 'static,
{
    f
}

/// An async handler closure for event type `E`, with inferred parameter types.
///
/// The closure receives an owned clone of the event (so `E: Clone`) and an owned [`EventBus`].
/// Name the event type with a turbofish: `async_handler_fn::<Order, _, _>(|order, bus| async move { .. })`.
///
/// ```
/// use jaeb::{EventBus, async_handler_fn};
///
/// #[derive(Clone)]
/// struct Order { id: u64 }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.subscribe(async_handler_fn::<Order, _, _>(|order, _bus| async move {
///     println!("order {}", order.id);
///     Ok(())
/// }))
/// .expect("subscribe");
/// ```
pub fn async_handler_fn<E, F, Fut>(f: F) -> F
where
    E: Event + Clone,
    F: Fn(E, EventBus) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = HandlerResult> + Send + 'static,
{
    f
}
