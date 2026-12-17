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
/// so `DeadLetter::error` and `HandlerFailure::error` hold the inner error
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
/// [`HandlerFailure::error`] via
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

/// Specific reason why an [`EventBus`](crate::EventBus) configuration (builder setting, subscription policy
/// or handler dependency) is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// `max_concurrent_async` or a policy's `max_concurrent` was set to zero.
    ZeroConcurrency,
    /// `handler_timeout` was set to zero, which would fail every async handler invocation.
    ZeroHandlerTimeout,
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
    /// A required dependency was not found in the [`Deps`](crate::Deps) container.
    ///
    /// `Deps` matches exact types: inserting `Db` does not satisfy `get_required::<Arc<Db>>()`.
    /// Returned by [`Deps::get_required`](crate::Deps::get_required), and so by
    /// [`EventBusBuilder::build`](crate::EventBusBuilder::build) when a registered handler
    /// cannot resolve one of its dependencies.
    #[non_exhaustive]
    MissingDependency {
        /// [`std::any::type_name`] of the missing dependency (e.g. `alloc::sync::Arc<app::Db>`).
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
            Self::InvalidRetryStrategy { base, max } => {
                write!(f, "exponential retry strategy needs 0 < base <= max (got base {base:?}, max {max:?})")
            }
            Self::DuplicateDependency { type_name } => write!(f, "duplicate dependency: {type_name} was inserted into Deps more than once"),
            Self::MissingDependency { type_name } => write!(
                f,
                "missing dependency: {type_name} (insert a value of exactly this type into `Deps`; `T` and `Arc<T>` are different types)"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// A listener that failed terminally (after its retries, or by panicking), as reported by
/// [`EventBusError::HandlerFailed`] (a sync listener during `publish`) and
/// [`EventBusError::AsyncHandlersFailed`] (async listeners awaited by `publish_and_wait`).
///
/// Use `error.downcast_ref::<MyError>()` to recover the concrete error.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HandlerFailure {
    /// Type name of the published event.
    pub event_name: &'static str,
    /// Subscription of the failing listener.
    pub subscription_id: SubscriptionId,
    /// Listener name, if it has one.
    pub handler_name: Option<&'static str>,
    /// Total attempts made (1 + retries).
    pub attempts: usize,
    /// The error returned by the final attempt (`NonRetryable` unwrapped; a panic is a [`HandlerPanicked`],
    /// a timeout a [`HandlerTimedOut`]).
    pub error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    /// `true` if retries were cut short (a [`NonRetryable`] error, a refused
    /// [`retry_if`](crate::SubscriptionPolicy::retry_if), a panic), as in
    /// [`DeadLetter::permanent`](crate::DeadLetter::permanent); `false` if the listener ran out of retries.
    pub permanent: bool,
}

impl fmt::Display for HandlerFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.subscription_id)?;
        if let Some(name) = self.handler_name {
            write!(f, " ('{name}')")?;
        }
        write!(f, " failed for {} after {} attempt(s)", self.event_name, self.attempts)
    }
}

impl std::error::Error for HandlerFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_ref())
    }
}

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
    /// (30 s by default), and by [`EventBus::publish_and_wait`](crate::EventBus::publish_and_wait)
    /// when that abort hit one of the listener tasks it was waiting for.
    ShutdownTimeout,
    /// The builder configuration, a subscription policy or a handler dependency is invalid.
    #[non_exhaustive]
    InvalidConfig {
        /// What is wrong.
        error: ConfigError,
    },
    /// The event type cannot be published or subscribed, because no publish of the intended type would reach it:
    ///
    /// - a reference (`&X`, `type_name` starts with `&`). This happens with an async closure written
    ///   `|e: &X, bus: EventBus| async move { .. }`: it subscribes to `&'static X`, which a publish of `X` never
    ///   reaches. Async closures take the event by value (`|e: X, bus: EventBus|`).
    /// - a wrapper: `Arc<X>` or `Box<X>` is a distinct type that listeners of `X` never see. Listeners subscribe
    ///   the inner type `X`; publish an `Arc<X>` with [`publish_arc`](crate::EventBus::publish_arc) and a `Box<X>`
    ///   as `*boxed`. [`AnyEvent`](crate::AnyEvent) is rejected the same way (except by `subscribe`, where it means
    ///   a wildcard listener): forwarding one would publish the wrapper instead of the original event. Detected by
    ///   name (the last path segment before the first `<`), so a user type that is itself named `Arc` or `Box` and
    ///   has generic parameters is rejected too: rename or wrap it.
    #[non_exhaustive]
    UnsupportedEventType {
        /// [`std::any::type_name`] of the rejected event type.
        type_name: &'static str,
    },
    /// [`publish_and_wait`](crate::EventBus::publish_and_wait) would wait for itself.
    ///
    /// Returned when it is called from inside an async listener of the same bus while
    /// [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async) is set: the listener holds a
    /// permit while waiting for tasks that need one. Use [`publish`](crate::EventBus::publish) there, or
    /// drop the limit.
    ///
    /// Also returned when one of its listeners needs a [`max_concurrent`](crate::SubscriptionPolicy::max_concurrent)
    /// slot ([`WhenFull::Wait`](crate::WhenFull::Wait)) held by the calling task (a listener waiting on its own
    /// event type or, for a wildcard listener, on any type; a dead-letter listener on the failed listener's type)
    /// or by a `publish_and_wait` caller waiting for it: that slot is only freed once the wait ends.
    ///
    /// Only calls in the listener's own task are detected: a task the listener spawns and awaits, or a
    /// cycle through another bus (A's listener waits on `B.publish_and_wait`, whose listener waits on A),
    /// can still deadlock at the limit; [`publish_permit_timeout`](crate::EventBusBuilder::publish_permit_timeout)
    /// turns that into an error.
    WouldDeadlock,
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
    /// `publish` gave up waiting for a [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async)
    /// permit (or a listener's [`max_concurrent`](crate::SubscriptionPolicy::max_concurrent) slot) after the [`publish_permit_timeout`](crate::EventBusBuilder::publish_permit_timeout).
    ///
    /// The listener that needed the permit and every later listener for the event were skipped; listeners that
    /// already ran or were spawned are unaffected.
    #[non_exhaustive]
    PermitTimeout {
        /// Type name of the published event.
        event_name: &'static str,
        /// The configured deadline that passed.
        timeout: Duration,
    },
    /// A synchronous listener failed terminally (after exhausting its retries,
    /// or by panicking) during [`EventBus::publish`](crate::EventBus::publish).
    ///
    /// Every later listener for the event (sync and async) was skipped; async
    /// listeners spawned earlier keep running. Use
    /// `failure.error.downcast_ref::<MyError>()` to recover the concrete error; a panic
    /// is a [`HandlerPanicked`]. [`source`](std::error::Error::source) is that error.
    HandlerFailed(Box<HandlerFailure>),
    /// One or more async listeners spawned by
    /// [`EventBus::publish_and_wait`](crate::EventBus::publish_and_wait) failed terminally.
    ///
    /// Every spawned listener has finished (dead letters, if enabled, were already delivered).
    /// `failures` is never empty and is in dispatch order; [`source`](std::error::Error::source)
    /// is the first failure's error.
    #[non_exhaustive]
    AsyncHandlersFailed {
        /// Type name of the published event.
        event_name: &'static str,
        /// The failed listeners, in dispatch order.
        failures: Vec<HandlerFailure>,
    },
}

impl fmt::Display for EventBusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => write!(f, "event bus is stopped"),
            Self::ShutdownTimeout => write!(f, "shutdown timed out waiting for in-flight tasks"),
            Self::InvalidConfig { error } => write!(f, "invalid event bus configuration: {error}"),
            Self::UnsupportedEventType { type_name } if type_name.starts_with('&') => {
                let owned = type_name.trim_start_matches('&').trim_start_matches("mut ");
                write!(
                    f,
                    "event type `{type_name}` is a reference: an async closure must take the event by value, \
                     `|e: {owned}, bus: EventBus| async move {{ .. }}`; publish and subscribe the owned type"
                )
            }
            Self::UnsupportedEventType { type_name } => write!(
                f,
                "event type `{type_name}` is a wrapper (Arc, Box or AnyEvent): listeners subscribe the inner type; \
                 publish an `Arc<E>` with `publish_arc`, a `Box<E>` by `*boxed`; `AnyEvent` is only for wildcard listeners"
            ),
            Self::WouldDeadlock => write!(
                f,
                "publish_and_wait inside an async listener could deadlock (it holds a max_concurrent_async permit or the \
                 max_concurrent slot a listener needs); use publish there"
            ),
            Self::MiddlewareRejected { event_name, reason } => write!(f, "middleware rejected {event_name}: {reason}"),
            Self::MiddlewarePanicked { event_name, message } => write!(f, "middleware panicked on {event_name}: {message}"),
            Self::PermitTimeout { event_name, timeout } => {
                write!(f, "publish of {event_name} timed out after {timeout:?} waiting for a concurrency permit")
            }
            Self::HandlerFailed(failure) => fmt::Display::fmt(failure, f),
            Self::AsyncHandlersFailed { event_name, failures } => {
                write!(f, "{} async listener(s) failed for {event_name}", failures.len())?;
                if let Some(first) = failures.first() {
                    write!(f, "; first: {}", first.subscription_id)?;
                    if let Some(name) = first.handler_name {
                        write!(f, " ('{name}')")?;
                    }
                    write!(f, " after {} attempt(s)", first.attempts)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for EventBusError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::HandlerFailed(failure) => Some(failure.error.as_ref()),
            Self::AsyncHandlersFailed { failures, .. } => failures.first().map(|first| first.error.as_ref() as _),
            // InvalidConfig's ConfigError is already in the message: a reason, not a cause.
            Self::Stopped
            | Self::ShutdownTimeout
            | Self::InvalidConfig { .. }
            | Self::UnsupportedEventType { .. }
            | Self::WouldDeadlock
            | Self::MiddlewareRejected { .. }
            | Self::MiddlewarePanicked { .. }
            | Self::PermitTimeout { .. } => None,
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

    fn failure(id: u64, handler_name: Option<&'static str>, attempts: usize) -> HandlerFailure {
        HandlerFailure {
            event_name: "app::Ping",
            subscription_id: SubscriptionId::listener(id),
            handler_name,
            attempts,
            error: Arc::new(std::io::Error::other(format!("boom {id}"))),
            permanent: false,
        }
    }

    #[test]
    fn unnamed_handler_failure_names_listener_by_id() {
        let err = EventBusError::HandlerFailed(Box::new(failure(2, None, 3)));
        assert_eq!(err.to_string(), "listener #2 failed for app::Ping after 3 attempt(s)");
        assert_eq!(std::error::Error::source(&err).map(ToString::to_string).as_deref(), Some("boom 2"));
    }

    #[test]
    fn named_handler_failure_keeps_the_same_shape() {
        let err = EventBusError::HandlerFailed(Box::new(failure(2, Some("pinger"), 1)));
        assert_eq!(err.to_string(), "listener #2 ('pinger') failed for app::Ping after 1 attempt(s)");
    }

    #[test]
    fn async_handlers_failed_names_count_and_first_failure() {
        let err = EventBusError::AsyncHandlersFailed {
            event_name: "app::Ping",
            failures: vec![failure(3, Some("mailer"), 2), failure(5, None, 2)],
        };
        assert_eq!(
            err.to_string(),
            "2 async listener(s) failed for app::Ping; first: listener #3 ('mailer') after 2 attempt(s)"
        );
        assert_eq!(std::error::Error::source(&err).map(ToString::to_string).as_deref(), Some("boom 3"));
    }

    #[test]
    fn unsupported_event_type_tells_reference_from_wrapper() {
        let reference = EventBusError::UnsupportedEventType { type_name: "&app::Ping" }.to_string();
        assert!(
            reference.contains("is a reference") && reference.contains("|e: app::Ping, bus: EventBus|"),
            "{reference}"
        );
        let wrapper = EventBusError::UnsupportedEventType {
            type_name: "alloc::sync::Arc<app::Ping>",
        }
        .to_string();
        assert!(wrapper.contains("is a wrapper") && wrapper.contains("publish_arc"), "{wrapper}");
    }
}
