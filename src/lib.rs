#![forbid(unsafe_code)]
// docs.rs: label every feature-gated item with the feature it needs.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]

pub(crate) mod bus;
pub(crate) mod closures;
mod deps;
pub(crate) mod error;
pub(crate) mod handler;
#[cfg(feature = "metrics")]
mod metrics;
pub(crate) mod middleware;
#[cfg(feature = "persistence")]
mod persistence;
pub(crate) mod registry;
pub(crate) mod subscription;
mod sync;
pub(crate) mod types;

/// Compiles and runs the code blocks of `USAGE.md` as doctests (they use the `testing` feature).
#[cfg(all(doctest, feature = "testing"))]
#[doc = include_str!("../USAGE.md")]
pub struct UsageGuideDoctests;

/// Compiles and runs the code blocks of `MIGRATION.md` as doctests.
#[cfg(all(doctest, feature = "testing"))]
#[doc = include_str!("../MIGRATION.md")]
pub struct MigrationGuideDoctests;

pub use bus::{EventBus, EventBusBuilder, EventStream, Lagged, NextEvent, ScheduledPublish, TransactionalEvents};
#[cfg(feature = "testing")]
pub use bus::{Recorder, WaitTimeout};
pub use closures::{async_handler_fn, middleware_fn, sync_handler_fn};
#[doc(hidden)]
pub use deps::__MacroDep;
#[allow(deprecated)]
pub use deps::Dep;
pub use deps::Deps;
pub use error::{
    ConfigError, EventBusError, HandlerError, HandlerFailure, HandlerPanicked, HandlerResult, HandlerTimedOut, NonRetryable, non_retryable,
};
pub use handler::{AsyncMode, Conditional, DeadLetterDescriptor, EventHandler, HandlerDescriptor, IntoHandler, SyncEventHandler, SyncMode};
// Deprecated: the macros carry `#[deprecated]` (each use site warns; their docs say so); removed before 1.0.
#[cfg(feature = "macros")]
pub use jaeb_macros::{dead_letter_handler, handler};
pub use middleware::{IntoMiddleware, Middleware, MiddlewareDecision, PublishOutcome, SyncMiddleware};
#[cfg(feature = "persistence")]
pub use persistence::{CommitError, DbTransaction};
pub use subscription::{Subscription, SubscriptionGuard};
pub use types::{AnyEvent, BusStats, Event, HandlerInfo, RetryPredicate, RetryStrategy, SubscriptionId, SubscriptionPolicy, WhenFull};

// Defined at the crate root so its `type_name` (stats keys, logs, metric labels) is `jaeb::DeadLetter`.
/// A dead-letter record emitted when a handler exhausts all retry attempts.
///
/// The original error is kept behind an `Arc` so `DeadLetter` stays `Clone`.
/// Use `dead_letter.error.downcast_ref::<MyError>()` to recover the concrete
/// error type returned by the handler. A timeout is a
/// [`HandlerTimedOut`], a panic a [`HandlerPanicked`].
///
/// The original event is [`event`](Self::event), an [`AnyEvent`]: `dl.event.name()` is its type name and
/// `dl.event.downcast_ref::<OriginalEvent>()` recovers it.
///
/// ```
/// # use jaeb::DeadLetter;
/// struct OrderPlaced { id: u64 }
/// fn on_dead_letter(dl: &DeadLetter) {
///     if let Some(order) = dl.event.downcast_ref::<OrderPlaced>() {
///         eprintln!("order {} failed: {}", order.id, dl.error);
///     } else {
///         eprintln!("{} failed: {}", dl.event.name(), dl.error);
///     }
/// }
/// ```
///
/// Subscribe with [`EventBus::subscribe_dead_letters`]; sync and async listeners are both
/// supported (async closures receive a clone, which is cheap: the payload and error are `Arc`s).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DeadLetter {
    /// The subscription that failed to handle the event.
    pub subscription_id: types::SubscriptionId,
    /// Total number of attempts (initial + retries).
    pub attempts: usize,
    /// Error from the last failed attempt.
    pub error: std::sync::Arc<dyn std::error::Error + Send + Sync + 'static>,
    /// The original event (never an `AnyEvent` wrapper, also when a wildcard listener failed).
    pub event: AnyEvent,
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
