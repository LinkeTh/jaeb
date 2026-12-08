//! Identity helpers that let rustc infer closure parameter types.
//!
//! `bus.subscribe(..)` and `add_*middleware(..)` take any handler or middleware type, so a closure
//! passed to them directly gets no expected signature and needs annotated parameters. Passing it
//! through one of these functions supplies the `Fn` signature, so `|event, bus| ..` just works.

use std::any::Any;
use std::future::Future;

use crate::bus::EventBus;
use crate::error::HandlerResult;
use crate::middleware::MiddlewareDecision;
use crate::types::Event;

/// A sync global middleware closure with inferred parameter types.
///
/// ```
/// use jaeb::{EventBus, MiddlewareDecision, sync_middleware_fn};
///
/// let bus = EventBus::builder()
///     .sync_middleware(sync_middleware_fn(|_event_name, _event| MiddlewareDecision::Continue))
///     .build()
///     .expect("build bus");
/// ```
pub fn sync_middleware_fn<F>(f: F) -> F
where
    F: Fn(&'static str, &(dyn Any + Send + Sync)) -> MiddlewareDecision + Send + Sync + 'static,
{
    f
}

/// A sync typed middleware closure for event type `E`, with inferred parameter types.
///
/// Name the event type with a turbofish: `typed_sync_middleware_fn::<Order, _>(|event_name, order| ..)`.
///
/// ```
/// use jaeb::{EventBus, MiddlewareDecision, typed_sync_middleware_fn};
///
/// struct Order { amount: u64 }
///
/// let bus = EventBus::builder()
///     .typed_sync_middleware(typed_sync_middleware_fn::<Order, _>(|_event_name, order| {
///         if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
///     }))
///     .build()
///     .expect("build bus");
/// ```
pub fn typed_sync_middleware_fn<E, F>(f: F) -> F
where
    E: Event,
    F: Fn(&'static str, &E) -> MiddlewareDecision + Send + Sync + 'static,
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
