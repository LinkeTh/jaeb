#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub(crate) mod bus;
pub(crate) mod closures;
pub mod deps;
pub(crate) mod error;
pub(crate) mod handler;
#[cfg(feature = "metrics")]
mod metrics;
pub(crate) mod middleware;
pub(crate) mod registry;
pub(crate) mod subscription;
pub(crate) mod types;

pub use bus::{EventBus, EventBusBuilder};
pub use closures::{async_handler_fn, sync_handler_fn, sync_middleware_fn, typed_sync_middleware_fn};
pub use deps::{Dep, Deps};
pub use error::{ConfigError, EventBusError, HandlerError, HandlerPanicked, HandlerResult, HandlerTimedOut, NonRetryable, non_retryable};
pub use handler::{AsyncMode, DeadLetterDescriptor, EventHandler, HandlerDescriptor, IntoHandler, SyncEventHandler, SyncMode};
#[cfg(feature = "macros")]
pub use jaeb_macros::{dead_letter_handler, handler};
pub use middleware::{Middleware, MiddlewareDecision, SyncMiddleware, TypedMiddleware, TypedSyncMiddleware};
pub use subscription::{Subscription, SubscriptionGuard};
pub use types::{BusStats, Event, HandlerInfo, RetryPredicate, RetryStrategy, SubscriptionId, SubscriptionPolicy};

// Defined at the crate root so its `type_name` (stats keys, logs, metric labels) is `jaeb::DeadLetter`.
/// A dead-letter record emitted when a handler exhausts all retry attempts.
///
/// The original error is kept behind an `Arc` so `DeadLetter` stays `Clone`.
/// Use `dead_letter.error.downcast_ref::<MyError>()` to recover the concrete
/// error type returned by the handler. A timeout is a
/// [`HandlerTimedOut`], a panic a [`HandlerPanicked`].
///
/// The original event payload is available via [`event`](Self::event) as a
/// type-erased `Arc`; [`event_as::<OriginalEvent>()`](Self::event_as) recovers it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DeadLetter {
    /// The `type_name` of the event that failed.
    pub event_name: &'static str,
    /// The subscription that failed to handle the event.
    pub subscription_id: types::SubscriptionId,
    /// Total number of attempts (initial + retries).
    pub attempts: usize,
    /// Error from the last failed attempt.
    pub error: std::sync::Arc<dyn std::error::Error + Send + Sync + 'static>,
    /// The original event payload, type-erased.
    ///
    /// Use `downcast_ref::<E>()` to recover the concrete event type.
    pub event: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    /// When the terminal failure occurred.
    pub failed_at: std::time::SystemTime,
    /// Human-readable name of the handler that failed, if provided.
    pub handler_name: Option<&'static str>,
    /// `true` if retries were cut short: the error was [`NonRetryable`], a
    /// [`retry_if`](SubscriptionPolicy::retry_if) predicate refused a retry that was still left (a
    /// panicking predicate counts as a refusal), or the handler panicked. `false` if the listener ran out of retries (including `max_retries = 0`), so
    /// redelivering the event later might succeed.
    pub permanent: bool,
}

impl DeadLetter {
    /// The failed event as `E`, or `None` if it is another type.
    ///
    /// ```
    /// # use jaeb::DeadLetter;
    /// struct OrderPlaced { id: u64 }
    /// fn on_dead_letter(dl: &DeadLetter) {
    ///     if let Some(order) = dl.event_as::<OrderPlaced>() {
    ///         eprintln!("order {} failed: {}", order.id, dl.error);
    ///     }
    /// }
    /// ```
    pub fn event_as<E: types::Event>(&self) -> Option<&E> {
        self.event.downcast_ref::<E>()
    }
}
