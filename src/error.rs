use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::types::SubscriptionId;

/// The error type returned by [`EventHandler::handle`](crate::EventHandler::handle)
/// and [`SyncEventHandler::handle`](crate::SyncEventHandler::handle) on failure.
///
/// This is a type-erased, heap-allocated error that can carry any `Send +
/// Sync` error value.
pub type HandlerError = Box<dyn std::error::Error + Send + Sync + 'static>;
/// The result type for handler methods.
///
/// Return `Ok(())` to indicate success, or `Err(e)` to signal a failure that
/// will be processed according to the listener's subscription policy.
pub type HandlerResult = Result<(), HandlerError>;

/// Marks a handler error as permanent: the listener is not retried, whatever its
/// [`max_retries`](crate::SubscriptionPolicy::max_retries).
///
/// The failure is otherwise handled as usual: an async listener emits a
/// [`DeadLetter`](crate::DeadLetter) (if enabled), a sync listener makes
/// [`publish`](crate::EventBus::publish) return
/// [`HandlerFailed`](EventBusError::HandlerFailed). The bus unwraps the marker,
/// so `DeadLetter::error` and `HandlerFailed::error` hold the inner error
/// (`downcast_ref::<MyError>()` works as for any other failure).
///
/// Build one with [`non_retryable`].
#[derive(Debug)]
pub struct NonRetryable(pub HandlerError);

impl fmt::Display for NonRetryable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for NonRetryable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// Wrap `err` as a [`NonRetryable`] handler error, so the listener is not retried.
///
/// ```
/// use jaeb::{HandlerResult, non_retryable};
///
/// fn validate(amount: u64) -> HandlerResult {
///     if amount == 0 {
///         return Err(non_retryable("order is empty"));
///     }
///     Ok(())
/// }
/// assert!(validate(0).is_err());
/// ```
pub fn non_retryable(err: impl Into<HandlerError>) -> HandlerError {
    Box::new(NonRetryable(err.into()))
}

/// The error a listener fails with when it panics.
///
/// Found in [`DeadLetter::error`](crate::DeadLetter::error) and
/// [`HandlerFailed`](EventBusError::HandlerFailed)'s `error` via
/// `error.downcast_ref::<HandlerPanicked>()`. A panic is never retried.
#[derive(Debug, Clone)]
pub struct HandlerPanicked {
    message: String,
}

impl HandlerPanicked {
    pub(crate) fn new(message: String) -> Self {
        Self { message }
    }

    /// The panic message (`"handler panicked"` when the payload is not a string).
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for HandlerPanicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "handler panicked: {}", self.message)
    }
}

impl std::error::Error for HandlerPanicked {}

/// The error an async listener attempt fails with when it exceeds its timeout
/// ([`SubscriptionPolicy::timeout`](crate::SubscriptionPolicy::timeout) or the bus `handler_timeout`).
///
/// Found in [`DeadLetter::error`](crate::DeadLetter::error) via
/// `error.downcast_ref::<HandlerTimedOut>()`. A timeout counts as a failed attempt and is retried.
#[derive(Debug, Clone, Copy)]
pub struct HandlerTimedOut {
    timeout: Duration,
}

impl HandlerTimedOut {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// The timeout that was exceeded.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl fmt::Display for HandlerTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "handler timed out after {:?}", self.timeout)
    }
}

impl std::error::Error for HandlerTimedOut {}

/// Specific reason why an [`EventBus`](crate::EventBus) configuration is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// `max_concurrent_async` or a policy's `max_concurrent` was set to zero.
    ZeroConcurrency,
    /// `handler_timeout` was set to zero, which would fail every async handler invocation.
    ZeroHandlerTimeout,
    /// An async handler was subscribed to [`DeadLetter`](crate::DeadLetter); dead-letter listeners must be sync.
    AsyncDeadLetterListener,
    /// The bus-wide default subscription policy sets retries (`max_retries`, `retry_strategy` or
    /// `retry_if`); retries are configured per listener only.
    RetryInDefaultPolicy,
    /// An exponential [`RetryStrategy`](crate::RetryStrategy) whose `base` is zero (retries
    /// would never wait) or whose `max` is below `base` (every retry would wait a flat `max`).
    #[non_exhaustive]
    InvalidRetryStrategy {
        /// The strategy's `base`.
        base: std::time::Duration,
        /// The strategy's `max`.
        max: std::time::Duration,
    },
    /// A value of this type was inserted into [`Deps`](crate::Deps) more than once;
    /// wrap one of them in a newtype.
    #[non_exhaustive]
    DuplicateDependency {
        /// [`std::any::type_name`] of the duplicated dependency.
        type_name: &'static str,
    },
    /// The event type is a reference (`&X`). This happens with an async closure written
    /// `|e: &X, bus: EventBus| async move { .. }`: it subscribes to `&'static X`, which a
    /// publish of `X` never reaches. Async closures take the event by value (`|e: X, bus: EventBus|`).
    #[non_exhaustive]
    ReferenceEventType {
        /// [`std::any::type_name`] of the rejected event type (starts with `&`).
        type_name: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroConcurrency => write!(
                f,
                "concurrency limit (`max_concurrent_async` or `SubscriptionPolicy::max_concurrent`) must be greater than zero"
            ),
            Self::ZeroHandlerTimeout => write!(
                f,
                "handler timeout (`handler_timeout` or `SubscriptionPolicy::timeout`) must be greater than zero"
            ),
            Self::AsyncDeadLetterListener => write!(f, "DeadLetter listeners must be sync; use subscribe_dead_letters with a SyncEventHandler"),
            Self::RetryInDefaultPolicy => write!(
                f,
                "default_subscription_policy must not set retries; configure max_retries, retry_strategy and retry_if per listener"
            ),
            Self::InvalidRetryStrategy { base, max } => {
                write!(f, "exponential retry strategy needs 0 < base <= max (got base {base:?}, max {max:?})")
            }
            Self::DuplicateDependency { type_name } => write!(f, "duplicate dependency: {type_name} was inserted into Deps more than once"),
            Self::ReferenceEventType { type_name } => {
                let owned = type_name.trim_start_matches('&').trim_start_matches("mut ");
                write!(
                    f,
                    "event type `{type_name}` is a reference: an async closure must take the event by value, \
                     `|e: {owned}, bus: EventBus| async move {{ .. }}`; publish and subscribe the owned type"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Errors returned by [`EventBus`](crate::EventBus) publish and shutdown
/// operations.
///
/// Not `PartialEq`: [`HandlerFailed`](Self::HandlerFailed) carries a type-erased
/// error. Use `matches!` to inspect variants.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum EventBusError {
    /// The bus has been shut down.
    ///
    /// Returned by publish, subscribe and unsubscribe calls made after
    /// [`EventBus::shutdown`](crate::EventBus::shutdown) has been invoked
    /// ([`stats`](crate::EventBus::stats) keeps working). While the shutdown
    /// drain runs, follow-up publishes from the bus's own in-flight work
    /// (async listeners, middleware and sync listeners of an accepted dispatch)
    /// are still accepted.
    Stopped,
    /// Shutdown timed out before all in-flight async tasks completed.
    ///
    /// Remaining tasks were aborted. Returned by
    /// [`EventBus::shutdown`](crate::EventBus::shutdown) when a
    /// [`shutdown_timeout`](crate::EventBusBuilder::shutdown_timeout) elapsed
    /// (30 s by default).
    ShutdownTimeout,
    /// The builder configuration is invalid, or a subscription or publish is invalid
    /// ([`ConfigError::AsyncDeadLetterListener`], [`ConfigError::ReferenceEventType`]).
    #[non_exhaustive]
    InvalidConfig {
        /// What is wrong.
        error: ConfigError,
    },
    /// A middleware rejected the event (`MiddlewareDecision::Reject`) before it reached any listener.
    ///
    /// Always a deliberate decision; a middleware that panics is reported as
    /// [`MiddlewarePanicked`](Self::MiddlewarePanicked) instead.
    #[non_exhaustive]
    MiddlewareRejected {
        /// Type name of the rejected event.
        event_name: &'static str,
        /// The reason the middleware gave.
        reason: String,
    },
    /// A middleware panicked while processing the event; no listener ran.
    ///
    /// A bug in the middleware, not in the caller's event: map it to a server error, not a client error.
    #[non_exhaustive]
    MiddlewarePanicked {
        /// Type name of the event being processed.
        event_name: &'static str,
        /// The panic message (`"handler panicked"` when the payload is not a string).
        message: String,
    },
    /// A required dependency was not found in the [`Deps`](crate::Deps) container.
    ///
    /// `type_name` is the [`std::any::type_name`] of the missing
    /// dependency (e.g. `alloc::sync::Arc<app::Db>`), suitable for diagnostic
    /// messages. `Deps` matches exact types: inserting `Db` does not satisfy
    /// a `Dep<Arc<Db>>`.
    ///
    /// Returned by [`Deps::get_required`](crate::Deps::get_required) and by
    /// [`EventBusBuilder::build`](crate::EventBusBuilder::build) when a
    /// registered handler cannot resolve one of its dependencies.
    #[non_exhaustive]
    MissingDependency {
        /// [`std::any::type_name`] of the missing dependency.
        type_name: String,
    },
    /// A synchronous listener failed terminally (after exhausting its retries,
    /// or by panicking) during [`EventBus::publish`](crate::EventBus::publish).
    ///
    /// Every later listener for the event (sync and async) was skipped; async
    /// listeners spawned earlier keep running. Use
    /// `error.downcast_ref::<MyError>()` to recover the concrete error; a panic
    /// is a [`HandlerPanicked`].
    #[non_exhaustive]
    HandlerFailed {
        /// Type name of the published event.
        event_name: &'static str,
        /// Subscription of the failing listener.
        subscription_id: SubscriptionId,
        /// Listener name, if it has one.
        handler_name: Option<&'static str>,
        /// Total attempts made (1 + retries).
        attempts: usize,
        /// The error returned by the final attempt.
        error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
}

impl fmt::Display for EventBusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => write!(f, "event bus is stopped"),
            Self::ShutdownTimeout => write!(f, "shutdown timed out waiting for in-flight tasks"),
            Self::InvalidConfig { error } => write!(f, "invalid event bus configuration: {error}"),
            Self::MiddlewareRejected { event_name, reason } => write!(f, "middleware rejected {event_name}: {reason}"),
            Self::MiddlewarePanicked { event_name, message } => write!(f, "middleware panicked on {event_name}: {message}"),
            Self::MissingDependency { type_name } => write!(
                f,
                "missing dependency: {type_name} (insert a value of exactly this type into `Deps`; `T` and `Arc<T>` are different types)"
            ),
            Self::HandlerFailed {
                event_name,
                subscription_id,
                handler_name,
                attempts,
                ..
            } => {
                write!(f, "{subscription_id}")?;
                if let Some(name) = handler_name {
                    write!(f, " ('{name}')")?;
                }
                write!(f, " failed for {event_name} after {attempts} attempt(s)")
            }
        }
    }
}

impl std::error::Error for EventBusError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::HandlerFailed { error, .. } => Some(error.as_ref()),
            // InvalidConfig's ConfigError is already in the message: a reason, not a cause.
            Self::Stopped
            | Self::ShutdownTimeout
            | Self::InvalidConfig { .. }
            | Self::MiddlewareRejected { .. }
            | Self::MiddlewarePanicked { .. }
            | Self::MissingDependency { .. } => None,
        }
    }
}

impl From<ConfigError> for EventBusError {
    fn from(err: ConfigError) -> Self {
        Self::InvalidConfig { error: err }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unnamed_handler_failure_names_listener_by_id() {
        let err = EventBusError::HandlerFailed {
            event_name: "app::Ping",
            subscription_id: SubscriptionId::listener(2),
            handler_name: None,
            attempts: 3,
            error: Arc::new(std::io::Error::other("nope")),
        };
        assert_eq!(err.to_string(), "listener #2 failed for app::Ping after 3 attempt(s)");
        assert_eq!(std::error::Error::source(&err).map(ToString::to_string).as_deref(), Some("nope"));
    }

    #[test]
    fn named_handler_failure_keeps_the_same_shape() {
        let err = EventBusError::HandlerFailed {
            event_name: "app::Ping",
            subscription_id: SubscriptionId::listener(2),
            handler_name: Some("pinger"),
            attempts: 1,
            error: Arc::new(std::io::Error::other("nope")),
        };
        assert_eq!(err.to_string(), "listener #2 ('pinger') failed for app::Ping after 1 attempt(s)");
    }
}
