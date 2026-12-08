//! Middleware traits for cross-cutting event interception.
//!
//! Middlewares run **before** listener dispatch and can inspect (or reject) any
//! event flowing through the bus. They receive the event as `&dyn Any`, so a
//! single middleware can handle multiple event types via downcasting.
//!
//! # Ordering
//!
//! Middlewares execute in FIFO registration order. The first middleware to
//! return [`MiddlewareDecision::Reject`] short-circuits the pipeline — no
//! further middlewares run and no listeners are invoked.

use std::any::Any;
use std::future::Future;

use crate::types::Event;

/// Decision returned by a middleware after inspecting an event.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MiddlewareDecision {
    /// Allow the event to proceed to listeners (and the next middleware).
    Continue,
    /// Reject the event with a reason string. No listeners will fire.
    Reject(String),
}

/// Async middleware trait.
///
/// Implement this for middleware that needs to perform async work (e.g., check
/// an external service, acquire a lock, etc.).
///
/// Async middleware must be a type implementing this trait (closures are not supported);
/// for a one-line filter use a [`SyncMiddleware`] closure instead.
///
/// Calling [`EventBus::shutdown`](crate::EventBus::shutdown) from here closes the bus and drains it in
/// the background (it cannot wait for the publish that is running this middleware).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an async `Middleware`",
    note = "async middleware must be a type that implements `Middleware`; closures are only supported for sync middleware (`add_sync_middleware`)"
)]
pub trait Middleware: Send + Sync + 'static {
    /// Inspect the event and decide whether to continue or reject.
    ///
    /// `event_name` is the `std::any::type_name` of the concrete event type.
    fn process<'a>(&'a self, event_name: &'static str, event: &'a (dyn Any + Send + Sync)) -> impl Future<Output = MiddlewareDecision> + Send + 'a;
}

/// Sync middleware trait.
///
/// Implement this for lightweight, non-blocking middleware that can make a
/// decision synchronously. Closures implement it too; annotate the parameter types:
///
/// ```
/// use jaeb::{EventBus, MiddlewareDecision};
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.add_sync_middleware(|event_name: &'static str, _event: &(dyn std::any::Any + Send + Sync)| {
///     println!("publishing {event_name}");
///     MiddlewareDecision::Continue
/// })
/// .expect("add middleware");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a `SyncMiddleware`",
    note = "implement `SyncMiddleware` for a type, or pass a closure `|event_name: &'static str, event: &(dyn Any + Send + Sync)| -> MiddlewareDecision`",
    note = "an unannotated closure infers its types when wrapped: `jaeb::sync_middleware_fn(|event_name, event| ..)`"
)]
pub trait SyncMiddleware: Send + Sync + 'static {
    /// Inspect the event and decide whether to continue or reject.
    fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision;
}

/// Async middleware scoped to a specific event type `E`.
///
/// This middleware runs only when publishing events of type `E`. It must be a
/// type implementing this trait (closures are not supported); for a one-line
/// filter use a [`TypedSyncMiddleware`] closure instead.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an async `TypedMiddleware<{E}>`",
    note = "async middleware must be a type that implements `TypedMiddleware<E>`; closures are only supported for sync middleware (`add_typed_sync_middleware`)"
)]
pub trait TypedMiddleware<E: Event>: Send + Sync + 'static {
    /// Inspect a typed event and decide whether to continue or reject.
    fn process<'a>(&'a self, event_name: &'static str, event: &'a E) -> impl Future<Output = MiddlewareDecision> + Send + 'a;
}

/// Sync middleware scoped to a specific event type `E`.
///
/// This middleware runs only when publishing events of type `E`. Closures
/// `Fn(&'static str, &E) -> MiddlewareDecision` implement it too:
///
/// ```
/// use jaeb::{EventBus, MiddlewareDecision};
///
/// struct Order {
///     amount: u64,
/// }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.add_typed_sync_middleware::<Order, _>(|_: &'static str, order: &Order| {
///     if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
/// })
/// .expect("add middleware");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a `TypedSyncMiddleware<{E}>`",
    note = "implement `TypedSyncMiddleware<E>` for a type, or pass a closure `|event_name: &'static str, event: &E| -> MiddlewareDecision`",
    note = "an unannotated closure infers its types when wrapped: `jaeb::typed_sync_middleware_fn::<E, _>(|event_name, event| ..)`"
)]
pub trait TypedSyncMiddleware<E: Event>: Send + Sync + 'static {
    /// Inspect a typed event and decide whether to continue or reject.
    fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision;
}

/// Closures `Fn(&'static str, &(dyn Any + Send + Sync)) -> MiddlewareDecision` are sync middleware.
impl<F> SyncMiddleware for F
where
    F: Fn(&'static str, &(dyn Any + Send + Sync)) -> MiddlewareDecision + Send + Sync + 'static,
{
    fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision {
        self(event_name, event)
    }
}

/// Closures `Fn(&'static str, &E) -> MiddlewareDecision` are typed sync middleware.
impl<E, F> TypedSyncMiddleware<E> for F
where
    E: Event,
    F: Fn(&'static str, &E) -> MiddlewareDecision + Send + Sync + 'static,
{
    fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision {
        self(event_name, event)
    }
}
