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
    pub(crate) fn delay_for_attempt(&self, attempt: usize) -> Duration {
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

/// What `publish` does with an event for an async listener that is at its
/// [`SubscriptionPolicy::max_concurrent`] limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WhenFull {
    /// Wait for a free slot (the default), in the listener's order slot and before the bus-wide
    /// [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async) permit.
    ///
    /// Slots are handed out first come, first served. The wait logs `publish.permit_wait` after 5 s and honors
    /// [`publish_permit_timeout`](crate::EventBusBuilder::publish_permit_timeout)
    /// ([`EventBusError::PermitTimeout`](crate::EventBusError::PermitTimeout); this and later listeners are skipped).
    /// A publish from inside an async handler of the same bus does not wait: the spawned task waits instead
    /// (as for `max_concurrent_async`), so a listener publishing to itself cannot deadlock.
    /// [`publish_and_wait`](crate::EventBus::publish_and_wait) for a listener whose slot the calling task holds
    /// (its own event type, a wildcard listener's other types, a dead-letter listener running in the failed task),
    /// or a `publish_and_wait` caller waiting for it holds, would never return: it fails with
    /// [`EventBusError::WouldDeadlock`](crate::EventBusError::WouldDeadlock) instead.
    #[default]
    Wait,
    /// Drop the event for this listener (other listeners still get it).
    ///
    /// A drop is not a failure: `publish` still returns `Ok`, no dead letter is created, and it is
    /// logged as a `handler.dropped` warning (and counted in `eventbus.handler.dropped` with the
    /// `metrics` feature); that is one warning per dropped event, so under sustained overload prefer the counter.
    Drop,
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
    /// Applies to both async and sync listeners; a sync retry delays `publish`. Errors wrapped in
    /// [`NonRetryable`](crate::NonRetryable) and handler panics are never retried.
    pub max_retries: usize,
    /// Back-off strategy between retry attempts.
    ///
    /// Defaults to `RetryStrategy::Fixed(`[`DEFAULT_RETRY_DELAY`](Self::DEFAULT_RETRY_DELAY)`)` (100 ms).
    /// Ignored when `max_retries` is `0`.
    pub retry_strategy: RetryStrategy,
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
    /// Most invocations of this async listener that may be queued or running at once.
    ///
    /// What happens to an event that arrives while the listener is full is set by
    /// [`when_full`](Self::when_full): by default ([`WhenFull::Wait`]) `publish` waits for a slot, so with
    /// `max_concurrent = 1` one publisher's events run one at a time in publish order (the slot queue is FIFO).
    /// With [`WhenFull::Drop`] the event is dropped for this listener instead.
    ///
    /// An invocation holds its slot across retries and while its dead letter is delivered. The slot is taken
    /// before the bus-wide [`max_concurrent_async`](crate::EventBusBuilder::max_concurrent_async) permit, so a
    /// listener waiting for a bus permit already holds its own slot.
    ///
    /// Only applies to async listeners; ignored for sync listeners. `None` (the default) is unlimited.
    pub max_concurrent: Option<usize>,
    /// What `publish` does when this listener already has [`max_concurrent`](Self::max_concurrent)
    /// invocations queued or running (default [`WhenFull::Wait`]). Ignored without `max_concurrent`
    /// and for sync listeners.
    pub when_full: WhenFull,
    /// Listener name reported in [`BusStats`], logs, metrics and [`DeadLetter::handler_name`],
    /// overriding the handler's own [`name`](crate::EventHandler::name). Use it to name closures.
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
            && self.when_full == other.when_full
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
    /// The delay of the default [`retry_strategy`](Self::retry_strategy), `RetryStrategy::Fixed(100 ms)`.
    pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(100);

    /// Policy with order `0`, no retries (fixed 100 ms retry strategy) and dead letters enabled.
    pub const fn new() -> Self {
        Self {
            order: 0,
            max_retries: 0,
            retry_strategy: RetryStrategy::Fixed(Self::DEFAULT_RETRY_DELAY),
            dead_letter: true,
            retry_if: None,
            timeout: None,
            max_concurrent: None,
            when_full: WhenFull::Wait,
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
    /// The default is a fixed [`DEFAULT_RETRY_DELAY`](Self::DEFAULT_RETRY_DELAY) (100 ms).
    pub const fn with_retry_strategy(mut self, strategy: RetryStrategy) -> Self {
        self.retry_strategy = strategy;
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

    /// Limit this async listener to `max` invocations queued or running at once (builder-style);
    /// see [`max_concurrent`](Self::max_concurrent) and [`with_when_full`](Self::with_when_full).
    ///
    /// Ignored for sync listeners. Zero is rejected at subscribe time with
    /// [`ConfigError::ZeroConcurrency`](crate::ConfigError::ZeroConcurrency).
    pub const fn with_max_concurrent(mut self, max: usize) -> Self {
        self.max_concurrent = Some(max);
        self
    }

    /// Choose whether `publish` waits for a slot or drops the event when this listener is at its
    /// [`max_concurrent`](Self::max_concurrent) limit (builder-style); see [`WhenFull`].
    ///
    /// ```
    /// use jaeb::{SubscriptionPolicy, WhenFull};
    ///
    /// let policy = SubscriptionPolicy::default().with_max_concurrent(4).with_when_full(WhenFull::Drop);
    /// assert_eq!(policy.when_full, WhenFull::Drop);
    /// ```
    pub const fn with_when_full(mut self, when_full: WhenFull) -> Self {
        self.when_full = when_full;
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
    /// let policy = SubscriptionPolicy::default().with_name("ping-logger");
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
        self.retry_strategy.delay_for_attempt(attempt)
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

/// Any published event, as seen by a wildcard listener ([`EventBus::subscribe_all`](crate::EventBus::subscribe_all),
/// or `subscribe` / `subscribe_with_policy` with `E = AnyEvent`).
///
/// A cheap handle (one `Arc` clone) to the shared event: inspect it with [`name`](Self::name) or
/// [`downcast_ref`](Self::downcast_ref). Wildcard listeners and global middleware
/// ([`add_middleware`](crate::EventBus::add_middleware) with `E = AnyEvent`) receive it; publishing an `AnyEvent`, or
/// waiting for one (`next`, `stream`, `record`), is rejected with
/// [`EventBusError::UnsupportedEventType`](crate::EventBusError::UnsupportedEventType).
///
/// ```
/// use jaeb::{AnyEvent, EventBus, HandlerResult};
///
/// struct OrderPlaced { id: u64 }
///
/// let bus = EventBus::builder().build().expect("build bus");
/// bus.subscribe_all(|event: &AnyEvent, _: &EventBus| -> HandlerResult {
///     if let Some(order) = event.downcast_ref::<OrderPlaced>() {
///         println!("order {}", order.id);
///     } else {
///         println!("other event: {}", event.name());
///     }
///     Ok(())
/// })
/// .expect("subscribe_all");
/// ```
#[derive(Clone)]
pub struct AnyEvent {
    name: &'static str,
    event: crate::registry::EventType,
}

impl AnyEvent {
    pub(crate) fn new(name: &'static str, event: crate::registry::EventType) -> Self {
        Self { name, event }
    }

    /// The event's [`std::any::type_name`].
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The event as `E`, or `None` if it is another type.
    pub fn downcast_ref<E: Event>(&self) -> Option<&E> {
        self.event.downcast_ref()
    }

    /// Whether the event is an `E`.
    pub fn is<E: Event>(&self) -> bool {
        self.event.is::<E>()
    }

    /// The [`TypeId`](std::any::TypeId) of the event (not of `AnyEvent`, which `Any::type_id` would give).
    pub fn event_type_id(&self) -> std::any::TypeId {
        (*self.event).type_id()
    }

    /// The event itself, type-erased.
    pub fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self.event.as_ref()
    }
}

impl fmt::Debug for AnyEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyEvent").field("name", &self.name).finish_non_exhaustive()
    }
}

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
    /// `name` equals [`name`](Self::name). For a sync listener `timeout` and `max_concurrent` are `None`, `when_full` is
    /// the default and `dead_letter` is `false`, since those settings only apply to async listeners. For an async listener a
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
    /// Per-event-type listener details, keyed by the event type name (sorted by name);
    /// each list is in dispatch order.
    ///
    /// The keys are the event types that currently have at least one listener. After
    /// [`shutdown`](crate::EventBus::shutdown) has dropped the listeners, the subscriptions the bus had then.
    ///
    /// Event type names (here, in [`AnyEvent::name`] and in metrics labels) are [`std::any::type_name`] values,
    /// so they follow the module that defines the type (e.g. `jaeb::DeadLetter`). Look entries up
    /// with `std::any::type_name::<E>()` rather than a hand-written string. Type names are not
    /// guaranteed unique: distinct types with the same name (e.g. from two versions of one crate)
    /// share one entry, their listeners merged.
    pub subscriptions_by_event: BTreeMap<&'static str, Vec<HandlerInfo>>,
    /// Number of accepted publish operations currently in progress.
    pub dispatches_in_flight: usize,
    /// Number of async listener invocations currently queued or running.
    pub in_flight_async: usize,
    /// Number of global middlewares (sync and async).
    pub global_middlewares: usize,
    /// Number of typed middlewares per event type name, sorted by name (types without typed middleware are absent).
    pub typed_middlewares: BTreeMap<&'static str, usize>,
    /// Number of scheduled publishes ([`publish_after`](crate::EventBus::publish_after)) still waiting for
    /// their time. They are not in flight:
    /// [`wait_idle`](crate::EventBus::wait_idle) and shutdown do not wait for them.
    pub scheduled_pending: usize,
    /// Wildcard listeners ([`subscribe_all`](crate::EventBus::subscribe_all)), in registration-sorted
    /// dispatch order. They are not repeated in [`subscriptions_by_event`](Self::subscriptions_by_event),
    /// and are counted once in [`total_subscriptions`](Self::total_subscriptions).
    pub wildcard_subscriptions: Vec<HandlerInfo>,
}

impl BusStats {
    /// Total number of listeners: every typed listener plus each wildcard listener once (middlewares are not counted).
    pub fn total_subscriptions(&self) -> usize {
        self.subscriptions_by_event.values().map(Vec::len).sum::<usize>() + self.wildcard_subscriptions.len()
    }

    /// The listeners registered for event type `E`, in dispatch order (empty if none).
    ///
    /// Typed shorthand for `subscriptions_by_event[std::any::type_name::<E>()]`, so it also lists the
    /// listeners of any other type with the same `type_name`.
    pub fn listeners_for<E: Event>(&self) -> &[HandlerInfo] {
        self.subscriptions_by_event.get(std::any::type_name::<E>()).map_or(&[], Vec::as_slice)
    }
}

/// Internal configuration for the event bus runtime.
#[derive(Debug, Clone, Default)]
pub(crate) struct BusConfig {
    pub handler_timeout: Option<Duration>,
    pub max_concurrent_async: Option<usize>,
    pub shutdown_timeout: Option<Duration>,
    pub publish_permit_timeout: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_strategy_delay_for_attempt_fixed() {
        let strategy = RetryStrategy::Fixed(Duration::from_millis(42));
        assert_eq!(strategy.delay_for_attempt(0), Duration::from_millis(42));
        assert_eq!(strategy.delay_for_attempt(1), Duration::from_millis(42));
        assert_eq!(strategy.delay_for_attempt(10), Duration::from_millis(42));
    }

    #[test]
    fn retry_strategy_delay_for_attempt_exponential() {
        let strategy = RetryStrategy::Exponential {
            base: Duration::from_millis(10),
            max: Duration::from_millis(100),
        };
        assert_eq!(strategy.delay_for_attempt(0), Duration::from_millis(10)); // 10 * 2^0
        assert_eq!(strategy.delay_for_attempt(1), Duration::from_millis(20)); // 10 * 2^1
        assert_eq!(strategy.delay_for_attempt(2), Duration::from_millis(40)); // 10 * 2^2
        assert_eq!(strategy.delay_for_attempt(3), Duration::from_millis(80)); // 10 * 2^3
        assert_eq!(strategy.delay_for_attempt(4), Duration::from_millis(100)); // capped at max
        assert_eq!(strategy.delay_for_attempt(10), Duration::from_millis(100)); // still capped
    }

    #[test]
    fn retry_strategy_delay_for_attempt_jitter_bounded() {
        let strategy = RetryStrategy::ExponentialWithJitter {
            base: Duration::from_millis(10),
            max: Duration::from_millis(100),
        };
        // Run several attempts and verify each is bounded.
        for attempt in 0..10 {
            let delay = strategy.delay_for_attempt(attempt);
            let exp_cap = std::cmp::min(
                Duration::from_millis(10).saturating_mul(1u32.checked_shl(attempt as u32).unwrap_or(u32::MAX)),
                Duration::from_millis(100),
            );
            assert!(delay <= exp_cap, "attempt {attempt}: {delay:?} > cap {exp_cap:?}");
        }
    }

    #[test]
    fn jitter_with_huge_delays_does_not_overflow() {
        let strategy = RetryStrategy::ExponentialWithJitter {
            base: Duration::MAX,
            max: Duration::MAX,
        };
        for attempt in [0, 1, 64] {
            assert!(strategy.delay_for_attempt(attempt) <= Duration::MAX);
        }
    }
}
