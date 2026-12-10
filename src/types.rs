use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

pub(crate) use crate::DeadLetter;

/// Unique identifier for a listener or middleware registration.
///
/// Assigned by the bus at subscription time and remains stable for the
/// lifetime of the registration. Obtain it from
/// [`Subscription::id`](crate::Subscription::id) or
/// [`SubscriptionGuard::id`](crate::SubscriptionGuard::id).
///
/// Listeners and middleware are numbered separately (each from 1), so an id
/// also records which kind it names: displayed as `listener #N` or `middleware #N`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubscriptionId {
    middleware: bool,
    n: u64,
}

// Compact `{:?}` (shows up inside HandlerFailed / DeadLetter debug output): `SubscriptionId(listener #2)`.
impl fmt::Debug for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SubscriptionId({self})")
    }
}

impl SubscriptionId {
    pub(crate) const fn listener(n: u64) -> Self {
        Self { middleware: false, n }
    }

    pub(crate) const fn middleware(n: u64) -> Self {
        Self { middleware: true, n }
    }

    /// The number within its kind (listeners and middleware are counted separately,
    /// so a listener and a middleware can share a number; compare whole ids instead).
    ///
    /// Useful for logging and tracing; do not rely on the magnitude or
    /// sequence of values.
    pub const fn as_u64(self) -> u64 {
        self.n
    }

    /// `true` if this id names a middleware registration, `false` for a listener.
    pub const fn is_middleware(self) -> bool {
        self.middleware
    }
}

impl fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.middleware { "middleware" } else { "listener" };
        write!(f, "{kind} #{}", self.n)
    }
}

/// Strategy for computing the delay between retry attempts.
///
/// Used by [`SubscriptionPolicy`] to control back-off behaviour when a
/// handler fails and is eligible for retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RetryStrategy {
    /// Wait a fixed duration between each retry.
    Fixed(Duration),

    /// Exponential back-off: the delay doubles on each attempt, capped at
    /// `max`.
    ///
    /// The delay for attempt *n* (0-indexed) is `min(base * 2^n, max)`.
    Exponential {
        /// Initial delay (attempt 0).
        base: Duration,
        /// Upper bound on the delay.
        max: Duration,
    },

    /// Exponential back-off with random jitter added to each delay.
    ///
    /// The computed delay is `rand(0 ..= min(base * 2^n, max))`.
    ///
    /// Jitter comes from hashing a process-wide counter with a randomly seeded
    /// [`RandomState`](std::collections::hash_map::RandomState) — lightweight but
    /// **not** cryptographically random.
    ExponentialWithJitter {
        /// Initial delay (attempt 0).
        base: Duration,
        /// Upper bound on the delay before jitter.
        max: Duration,
    },
}

impl RetryStrategy {
    /// Compute the delay for the given zero-based retry attempt.
    pub fn delay_for_attempt(&self, attempt: usize) -> Duration {
        let (base, max, jitter) = match *self {
            RetryStrategy::Fixed(d) => return d,
            RetryStrategy::Exponential { base, max } => (base, max, false),
            RetryStrategy::ExponentialWithJitter { base, max } => (base, max, true),
        };
        let factor = 1u64.checked_shl(u32::try_from(attempt).unwrap_or(u32::MAX)).unwrap_or(u64::MAX);
        let capped = base.saturating_mul(u32::try_from(factor).unwrap_or(u32::MAX)).min(max);
        if !jitter {
            return capped;
        }
        // Simple jitter: pick a random fraction of the capped delay.
        // We use `RandomState` (per-process random seed) hashed with a
        // counter to get decent distribution without pulling in `rand`.
        let nanos = u64::try_from(capped.as_nanos()).unwrap_or(u64::MAX);
        if nanos == 0 {
            Duration::ZERO
        } else {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let tick = COUNTER.fetch_add(1, Ordering::Relaxed);
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(tick);
            let entropy = hasher.finish();
            let jittered = entropy % nanos.saturating_add(1);
            Duration::from_nanos(jittered)
        }
    }
}

/// Subscription policy shared by async and sync listeners.
///
/// Controls ordering ([`order`](Self::order)), retries
/// ([`max_retries`](Self::max_retries) / [`retry_strategy`](Self::retry_strategy))
/// and dead-letter emission ([`dead_letter`](Self::dead_letter)).
///
/// The struct is `#[non_exhaustive]`: build it from [`Default`] with the
/// `with_*` methods.
///
/// ```
/// use std::time::Duration;
/// use jaeb::{RetryStrategy, SubscriptionPolicy};
///
/// let policy = SubscriptionPolicy::default()
///     .with_order(10)
///     .with_max_retries(3)
///     .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)))
///     .with_dead_letter(false);
/// assert_eq!(policy.max_retries, 3);
/// ```
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct SubscriptionPolicy {
    /// Listener order, as in Spring's `@Order`: **lower runs first** (default `0`; ties keep registration order).
    ///
    /// Sync and async listeners share one order: async ones are spawned and sync ones
    /// run inline as they are reached, so a failing sync listener stops all later ones.
    pub order: i32,
    /// Number of additional attempts after the first failure (0 = no retries).
    ///
    /// Applies to both async and sync listeners, set per listener (a bus-wide
    /// [`default_subscription_policy`](crate::EventBusBuilder::default_subscription_policy)
    /// must not set it); a sync retry delays `publish`. Errors wrapped in
    /// [`NonRetryable`](crate::NonRetryable) and handler panics are never retried.
    pub max_retries: usize,
    /// Optional back-off strategy between retry attempts.
    ///
    /// `None` waits a fixed 100 ms between attempts. Ignored when `max_retries` is `0`.
    pub retry_strategy: Option<RetryStrategy>,
    /// Emit a [`DeadLetter`] event after all attempts are exhausted.
    ///
    /// Only applies to async listeners: a terminally failing sync listener
    /// makes [`EventBus::publish`](crate::EventBus::publish) return
    /// [`EventBusError::HandlerFailed`](crate::EventBusError::HandlerFailed)
    /// instead, so this flag is ignored for sync listeners.
    /// Automatically forced to `false` for dead-letter listeners.
    pub dead_letter: bool,
    /// Optional predicate deciding whether a failed attempt is retried.
    ///
    /// Called with the attempt's error while retries remain; returning `false`
    /// makes that attempt the last one. `None` retries every error. An error
    /// wrapped in [`NonRetryable`](crate::NonRetryable) is never retried and
    /// skips the predicate.
    ///
    /// Async handler timeouts reach the predicate as
    /// [`HandlerTimedOut`](crate::HandlerTimedOut) (downcastable; match it to keep
    /// retrying timeouts). Panics are never retried and never reach the predicate.
    /// A panicking predicate counts as `false`.
    pub retry_if: Option<RetryPredicate>,
    /// Per-attempt timeout for this listener, overriding the bus-wide
    /// [`handler_timeout`](crate::EventBusBuilder::handler_timeout).
    ///
    /// Only applies to async listeners (sync listeners run inline and cannot be
    /// cancelled), so it is ignored for sync listeners. `None` uses the bus setting.
    pub timeout: Option<Duration>,
    /// Most invocations of this async listener that may be queued or running at once; an event that
    /// arrives while the listener is full is **dropped** for this listener (other listeners still get it).
    ///
    /// A drop is not a failure: `publish` still returns `Ok`, no dead letter is created, and it is
    /// logged as a `handler.dropped` warning (and counted in `eventbus.handler.dropped` with the
    /// `metrics` feature); that is one warning per dropped event, so under sustained overload prefer the
    /// counter. An invocation holds its slot across retries and while its dead letter is delivered. Unlike the bus-wide
    /// [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async), which makes `publish`
    /// wait, this limit never waits. A listener waiting for a bus permit already holds its own slot.
    ///
    /// Only applies to async listeners; ignored for sync listeners. `None` (the default) is unlimited.
    pub max_concurrent: Option<usize>,
    /// Listener name reported in [`BusStats`], logs, metrics and [`DeadLetter::handler_name`],
    /// overriding the handler's own [`name`](crate::EventHandler::name). Use it to name closures.
    ///
    /// Ignored in the bus-wide
    /// [`default_subscription_policy`](crate::EventBusBuilder::default_subscription_policy)
    /// (it would give every listener the same name).
    pub name: Option<&'static str>,
}

/// Predicate for [`SubscriptionPolicy::retry_if`]: return `true` to retry the error.
pub type RetryPredicate = fn(&(dyn std::error::Error + Send + Sync + 'static)) -> bool;

// Manual impl: predicates compare by function address (`fn_addr_eq`), which rustc warns about in a derive.
impl PartialEq for SubscriptionPolicy {
    fn eq(&self, other: &Self) -> bool {
        self.order == other.order
            && self.max_retries == other.max_retries
            && self.retry_strategy == other.retry_strategy
            && self.dead_letter == other.dead_letter
            && match (self.retry_if, other.retry_if) {
                (Some(a), Some(b)) => std::ptr::fn_addr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.timeout == other.timeout
            && self.max_concurrent == other.max_concurrent
            && self.name == other.name
    }
}

impl Eq for SubscriptionPolicy {}

impl Default for SubscriptionPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl SubscriptionPolicy {
    /// Delay used between retries when no [`RetryStrategy`] is set.
    pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(100);

    /// Policy with order `0`, no retries, no retry strategy and dead letters enabled.
    pub const fn new() -> Self {
        Self {
            order: 0,
            max_retries: 0,
            retry_strategy: None,
            dead_letter: true,
            retry_if: None,
            timeout: None,
            max_concurrent: None,
            name: None,
        }
    }

    /// Set the listener order (builder-style). Lower runs first, as in Spring's `@Order`.
    pub const fn with_order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }

    /// Set the maximum number of retries (builder-style). `0` disables retries.
    pub const fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Set a custom [`RetryStrategy`] (builder-style).
    ///
    /// Without one, retries wait [`DEFAULT_RETRY_DELAY`](Self::DEFAULT_RETRY_DELAY) (100 ms).
    pub const fn with_retry_strategy(mut self, strategy: RetryStrategy) -> Self {
        self.retry_strategy = Some(strategy);
        self
    }

    /// Enable or disable dead-letter emission for this policy (builder-style).
    ///
    /// Async listeners only; ignored for sync listeners (their failures are returned from `publish`).
    pub const fn with_dead_letter(mut self, dead_letter: bool) -> Self {
        self.dead_letter = dead_letter;
        self
    }

    /// Retry only errors for which `predicate` returns `true` (builder-style).
    ///
    /// ```
    /// use jaeb::SubscriptionPolicy;
    ///
    /// fn transient(err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    ///     err.downcast_ref::<std::io::Error>().is_some()
    /// }
    ///
    /// let policy = SubscriptionPolicy::default().with_max_retries(3).with_retry_if(transient);
    /// assert!(policy.retry_if.is_some());
    /// ```
    pub const fn with_retry_if(mut self, predicate: RetryPredicate) -> Self {
        self.retry_if = Some(predicate);
        self
    }

    /// Set a per-attempt timeout for this async listener (builder-style).
    ///
    /// Overrides the bus-wide [`handler_timeout`](crate::EventBusBuilder::handler_timeout);
    /// ignored for sync listeners. A zero timeout is rejected at subscribe time with
    /// [`ConfigError::ZeroHandlerTimeout`](crate::ConfigError::ZeroHandlerTimeout).
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Drop events for this async listener while `max` invocations are already queued or running
    /// (builder-style); see [`max_concurrent`](Self::max_concurrent).
    ///
    /// Ignored for sync listeners. Zero is rejected at subscribe time with
    /// [`ConfigError::ZeroConcurrency`](crate::ConfigError::ZeroConcurrency).
    pub const fn with_max_concurrent(mut self, max: usize) -> Self {
        self.max_concurrent = Some(max);
        self
    }

    /// Name the listener (builder-style), e.g. a closure handler that has no name of its own.
    ///
    /// ```
    /// use jaeb::{EventBus, HandlerResult, SubscriptionPolicy};
    ///
    /// struct Ping;
    ///
    /// let bus = EventBus::builder().build().expect("build bus");
    /// let policy = bus.default_policy().with_name("ping-logger");
    /// let sub = bus
    ///     .subscribe_with_policy(|_: &Ping, _: &EventBus| -> HandlerResult { Ok(()) }, policy)
    ///     .expect("subscribe");
    /// assert_eq!(sub.name(), Some("ping-logger"));
    /// ```
    pub const fn with_name(mut self, name: &'static str) -> Self {
        self.name = Some(name);
        self
    }

    /// Delay before the retry following zero-based failed attempt `attempt`.
    pub(crate) fn retry_delay(&self, attempt: usize) -> Duration {
        self.retry_strategy
            .unwrap_or(RetryStrategy::Fixed(Self::DEFAULT_RETRY_DELAY))
            .delay_for_attempt(attempt)
    }
}

/// Marker trait for all publishable event types.
///
/// Any type that is `Send + Sync + 'static` automatically implements `Event`
/// via a blanket implementation, so no manual implementation is required.
/// Only async closure handlers (`Fn(E, EventBus) -> Fut`) additionally need `E: Clone`.
///
/// # Examples
///
/// ```
/// // No derive or impl needed — the blanket impl does it automatically.
/// // `Clone` is only required for async closure handlers (`|e: E, bus| async move { .. }`).
/// struct OrderPlaced { pub order_id: u64 }
/// // OrderPlaced: Event is satisfied automatically.
/// ```
pub trait Event: Send + Sync + 'static {}
impl<T: Send + Sync + 'static> Event for T {}

/// Information about a single registered handler, as reported by
/// [`BusStats`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HandlerInfo {
    /// The unique subscription identifier.
    pub subscription_id: SubscriptionId,
    /// The listener's effective name (from `name()` or the policy override), if any.
    pub name: Option<&'static str>,
    /// The listener's effective subscription policy (`order`, retries, `dead_letter`, `timeout`, `max_concurrent`, `name`).
    ///
    /// `name` equals [`name`](Self::name). For a sync listener `timeout` and `max_concurrent` are `None` and `dead_letter`
    /// is `false`, since those settings only apply to async listeners. For an async listener a
    /// `timeout` of `None` means the bus `handler_timeout` applies.
    pub policy: SubscriptionPolicy,
    /// `true` for an async listener (spawned), `false` for a sync one (runs inline).
    pub is_async: bool,
}

/// A point-in-time snapshot of the event bus internal state.
///
/// Obtained via [`EventBus::stats()`](crate::EventBus::stats).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BusStats {
    /// Total number of listeners across all event types (middlewares are not counted).
    pub total_subscriptions: usize,
    /// Per-event-type listener details, keyed by the event type name (sorted by name);
    /// each list is in dispatch order.
    ///
    /// Event type names (here, in [`registered_event_types`](Self::registered_event_types),
    /// in [`DeadLetter::event_name`] and in metrics labels) are [`std::any::type_name`] values,
    /// so they follow the module that defines the type (e.g. `jaeb::DeadLetter`). Look entries up
    /// with `std::any::type_name::<E>()` rather than a hand-written string.
    pub subscriptions_by_event: BTreeMap<&'static str, Vec<HandlerInfo>>,
    /// The type names of all event types that currently have at least one
    /// registered listener.
    pub registered_event_types: Vec<&'static str>,
    /// Number of accepted publish operations currently in progress.
    pub dispatches_in_flight: usize,
    /// Number of async listener invocations currently queued or running.
    pub in_flight_async: usize,
    /// Number of global middlewares (sync and async).
    pub global_middlewares: usize,
    /// Number of typed middlewares per event type name, sorted by name (types without typed middleware are absent).
    pub typed_middlewares: BTreeMap<&'static str, usize>,
}

impl BusStats {
    /// The listeners registered for event type `E`, in dispatch order (empty if none).
    ///
    /// Typed shorthand for `subscriptions_by_event[std::any::type_name::<E>()]`.
    pub fn listeners_for<E: Event>(&self) -> &[HandlerInfo] {
        self.subscriptions_by_event.get(std::any::type_name::<E>()).map_or(&[], Vec::as_slice)
    }
}

/// Internal configuration for the event bus runtime.
#[derive(Debug, Clone, Default)]
pub(crate) struct BusConfig {
    pub handler_timeout: Option<Duration>,
    pub max_concurrent_async: Option<usize>,
    pub default_policy: SubscriptionPolicy,
    pub shutdown_timeout: Option<Duration>,
}
