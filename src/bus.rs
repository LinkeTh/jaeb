mod builder;
mod next;
mod publish;
#[cfg(feature = "testing")]
mod recorder;
mod scheduled;
mod stream;
mod subscribe;
mod transactional;

#[cfg(all(test, jaeb_loom))]
mod loom_tests;

pub use builder::EventBusBuilder;
pub use next::NextEvent;
#[cfg(feature = "testing")]
pub use recorder::{Recorder, WaitTimeout};
pub use scheduled::ScheduledPublish;
pub use stream::{EventStream, Lagged};
pub use transactional::TransactionalEvents;

use crate::sync::{AtomicU64, AtomicUsize, Notify, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use crate::error::EventBusError;
use crate::registry::dispatch::{AsyncTaskScope, IN_DISPATCH};
use crate::registry::{AsyncTaskTracker, MutableRegistry, NextWaiters, RegistrySnapshot};
use crate::types::{BusConfig, BusStats, SubscriptionId};
use arc_swap::ArcSwap;
use tokio::sync::{Semaphore, watch};

const DISPATCH_CLOSED_BIT: usize = 1usize << (usize::BITS - 1);
const DISPATCH_COUNT_MASK: usize = DISPATCH_CLOSED_BIT - 1;

pub(super) struct Inner {
    pub(super) snapshot: ArcSwap<RegistrySnapshot>,
    pub(super) registry: Mutex<MutableRegistry>,
    /// Pending `next()` futures; outside the snapshot so they never rebuild it.
    pub(super) waiters: NextWaiters,
    pub(super) tracker: Arc<AsyncTaskTracker>,
    pub(super) async_limit: Option<Arc<Semaphore>>,
    pub(super) shutdown_timeout: Option<Duration>,
    pub(super) handler_timeout: Option<Duration>,
    pub(crate) publish_permit_timeout: Option<Duration>,
    pub(super) dispatch_state: AtomicUsize,
    pub(super) dispatches_drained: Notify,
    /// Drains waiting on `dispatches_drained` ([`Inner::register_drain_waiter`]): the last finishing dispatch
    /// only notifies (a mutex lock) when one is registered.
    pub(super) drain_waiters: AtomicUsize,
    /// Flipped to `true` when shutdown starts; [`EventBus::stopping`] futures hold only a receiver.
    pub(super) stopping: watch::Sender<bool>,
    /// Set once when shutdown starts (bounded `shutdown_timeout` only); see [`EventBus::shutdown_deadline`].
    pub(super) shutdown_deadline: OnceLock<tokio::time::Instant>,
    pub(super) next_listener_id: AtomicU64,
    pub(super) next_middleware_id: AtomicU64,
    /// Scheduled publishes (`publish_after`) still waiting for their time.
    pub(super) scheduled_pending: AtomicUsize,
}

impl Inner {
    pub(super) fn is_stopped(&self) -> bool {
        self.dispatch_state.load(Ordering::Acquire) & DISPATCH_CLOSED_BIT != 0
    }

    pub(super) fn dispatches_in_flight(&self) -> usize {
        self.dispatch_state.load(Ordering::Acquire) & DISPATCH_COUNT_MASK
    }

    /// Register, then create `dispatches_drained.notified()`, then check [`drained_after_register`](Self::drained_after_register):
    /// either that check sees the last dispatch gone, or the last guard drop sees this registration and notifies.
    pub(super) fn register_drain_waiter(&self) -> DrainWaiter<'_> {
        self.drain_waiters.fetch_add(1, Ordering::Relaxed);
        DrainWaiter(self)
    }

    /// Dispatches in flight, read with an RMW: if it precedes the last guard drop's decrement, that drop
    /// synchronizes with it and so sees the registration (sequenced before); otherwise it reads zero.
    pub(super) fn drained_after_register(&self) -> bool {
        self.dispatch_state.fetch_add(0, Ordering::AcqRel) & DISPATCH_COUNT_MASK == 0
    }

    pub(super) fn close_dispatches(&self) -> bool {
        loop {
            let state = self.dispatch_state.load(Ordering::Acquire);
            if state & DISPATCH_CLOSED_BIT != 0 {
                return false;
            }
            let new_state = state | DISPATCH_CLOSED_BIT;
            if self
                .dispatch_state
                .compare_exchange_weak(state, new_state, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                // Deadline before the signal, so a woken `stopping()` waiter already sees it.
                if let Some(deadline) = self.shutdown_timeout.and_then(|t| tokio::time::Instant::now().checked_add(t)) {
                    let _ = self.shutdown_deadline.set(deadline);
                }
                self.stopping.send_replace(true);
                return true;
            }
        }
    }
}

/// The central in-process event bus.
///
/// `EventBus` is a cheap-to-clone handle backed by a shared `Arc`. All clones
/// refer to the same underlying runtime state and share the same listener
/// registry, middleware pipeline, and configuration.
///
/// Use [`EventBus::builder()`] to construct and configure a bus.
///
/// # Thread safety
///
/// `EventBus` is `Clone + Send + Sync` and can be freely shared across threads
/// and tasks.
///
/// # Shutdown
///
/// Call [`shutdown`](Self::shutdown) to gracefully stop the bus. After
/// shutdown, publish and subscribe operations return [`EventBusError::Stopped`],
/// with two exceptions: while the drain runs, listeners and middleware still handling
/// an accepted event may publish follow-ups (they are delivered and drained too), and
/// [`stats`](Self::stats) keeps working so the final state can be inspected.
#[derive(Clone)]
pub struct EventBus {
    pub(super) inner: Arc<Inner>,
}

/// Non-owning bus handle stored inside registered listeners, so the
/// registry → listener → bus reference cycle cannot keep a dropped bus alive.
#[derive(Clone)]
pub(crate) struct WeakEventBus(Weak<Inner>);

impl WeakEventBus {
    /// The bus for a listener invocation, or an error if every `EventBus` handle was dropped.
    pub(crate) fn upgrade(&self) -> Result<EventBus, crate::error::HandlerError> {
        self.0
            .upgrade()
            .map(|inner| EventBus { inner })
            .ok_or_else(|| "event bus was dropped".into())
    }
}

impl std::fmt::Debug for EventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBus").field("shutdown_called", &self.inner.is_stopped()).finish()
    }
}

impl EventBus {
    /// Identity of the shared bus state, stable while any handle or running task keeps it alive.
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    pub(crate) fn downgrade(&self) -> WeakEventBus {
        WeakEventBus(Arc::downgrade(&self.inner))
    }

    /// Return an [`EventBusBuilder`] for constructing a customised bus.
    pub fn builder() -> EventBusBuilder {
        EventBusBuilder::new()
    }

    pub(super) fn from_config(config: BusConfig) -> Self {
        #[cfg(feature = "metrics")]
        crate::metrics::describe();
        let tracker = Arc::new(AsyncTaskTracker::new());
        let inner = Arc::new(Inner {
            snapshot: ArcSwap::from_pointee(RegistrySnapshot::default()),
            registry: Mutex::new(MutableRegistry::new()),
            waiters: NextWaiters::default(),
            tracker,
            // Tokio panics above MAX_PERMITS (~2.3e18); that many permits is unlimited anyway.
            async_limit: config
                .max_concurrent_async
                .map(|n| Arc::new(Semaphore::new(n.min(Semaphore::MAX_PERMITS)))),
            shutdown_timeout: config.shutdown_timeout,
            handler_timeout: config.handler_timeout,
            publish_permit_timeout: config.publish_permit_timeout,
            dispatch_state: AtomicUsize::new(0),
            dispatches_drained: Notify::new(),
            drain_waiters: AtomicUsize::new(0),
            stopping: watch::Sender::new(false),
            shutdown_deadline: OnceLock::new(),
            next_listener_id: AtomicU64::new(1),
            next_middleware_id: AtomicU64::new(1),
            scheduled_pending: AtomicUsize::new(0),
        });

        Self { inner }
    }

    pub(super) fn next_listener_id(&self) -> SubscriptionId {
        SubscriptionId::listener(self.inner.next_listener_id.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) fn next_middleware_id(&self) -> SubscriptionId {
        SubscriptionId::middleware(self.inner.next_middleware_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Lock the mutable registry. Never held across an `.await`.
    ///
    /// Poisoning is recovered: every registry mutation is completed before the snapshot is refreshed.
    fn lock_registry(&self) -> MutexGuard<'_, MutableRegistry> {
        self.inner.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apply `f` to the registry under its lock and, if it reports a change, publish a fresh snapshot.
    ///
    /// Stopped is checked again under the lock so nothing is registered after `shutdown` closed the bus.
    pub(super) fn mutate(&self, f: impl FnOnce(&mut MutableRegistry) -> bool) -> Result<bool, EventBusError> {
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        let mut registry = self.lock_registry();
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        let changed = f(&mut registry);
        if !changed {
            return Ok(false);
        }
        let old = self.inner.snapshot.swap(Arc::new(registry.snapshot()));
        // Drop the old snapshot after unlocking: it may free a listener whose `SubscriptionGuard` unsubscribes (re-locks).
        drop(registry);
        drop(old);
        Ok(true)
    }

    /// `true` inside this bus's own work (an async listener task, or the middleware and sync listeners of an
    /// accepted dispatch), also when reached through another bus's dispatch that this work awaits.
    fn in_own_work(&self) -> bool {
        let id = self.id();
        AsyncTaskScope::current_is(id) || IN_DISPATCH.try_with(|chain| chain.contains(id)).unwrap_or(false)
    }

    /// `true` inside this bus's own work while a shutdown drains without having timed out.
    ///
    /// Such publishes are still accepted (as in Spring, in-flight work may publish follow-ups): the caller is
    /// either a tracked async task or holds an accepted dispatch, so the new work is counted before the drain
    /// can see zero in flight.
    fn in_own_work_during_drain(&self) -> bool {
        self.in_own_work() && !self.inner.tracker.is_rejecting_new_tasks()
    }

    pub(super) fn begin_dispatch(&self) -> Result<DispatchGuard<'_>, EventBusError> {
        loop {
            let state = self.inner.dispatch_state.load(Ordering::Acquire);
            if state & DISPATCH_CLOSED_BIT != 0 && !self.in_own_work_during_drain() {
                return Err(EventBusError::Stopped);
            }
            if self
                .inner
                .dispatch_state
                .compare_exchange_weak(state, state + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(DispatchGuard { inner: self.inner.as_ref() });
            }
        }
    }

    /// [`begin_dispatch`](Self::begin_dispatch) for a dispatch that runs in a spawned task.
    pub(super) fn begin_owned_dispatch(&self) -> Result<OwnedDispatchGuard, EventBusError> {
        // The count taken here is released by `OwnedDispatchGuard::drop` instead.
        std::mem::forget(self.begin_dispatch()?);
        Ok(OwnedDispatchGuard(Arc::clone(&self.inner)))
    }

    async fn wait_for_dispatches_to_drain(&self, timeout: Option<Duration>) -> bool {
        if self.inner.dispatches_in_flight() == 0 {
            return false;
        }

        let wait = async {
            let _registered = self.inner.register_drain_waiter();
            loop {
                let notified = self.inner.dispatches_drained.notified();
                if self.inner.drained_after_register() {
                    return;
                }
                notified.await;
            }
        };

        if let Some(timeout) = timeout {
            tokio::time::timeout(timeout, wait).await.is_err()
        } else {
            wait.await;
            false
        }
    }

    fn remaining_timeout(deadline: Option<tokio::time::Instant>) -> Option<Duration> {
        deadline.map(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
    }

    /// Explicitly remove a listener or middleware by its [`SubscriptionId`].
    ///
    /// Returns `Ok(true)` if the subscription was found and removed, `Ok(false)`
    /// if it was already absent.
    ///
    /// Prefer using the [`Subscription`](crate::Subscription) handle returned by the `subscribe_*`
    /// and `add_*middleware*` methods — calling
    /// [`Subscription::unsubscribe`](crate::Subscription::unsubscribe) is
    /// equivalent and does not require storing the id separately.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::Stopped`] if the bus has already been shut down.
    pub fn unsubscribe(&self, subscription_id: SubscriptionId) -> Result<bool, EventBusError> {
        self.mutate(|registry| registry.remove_subscription(subscription_id))
    }

    /// Gracefully shut down the bus.
    ///
    /// Shutdown proceeds in the following order:
    /// 1. The bus is marked as stopped; subsequent publish/subscribe calls
    ///    return [`EventBusError::Stopped`]. Pending [`publish_after`](Self::publish_after)
    ///    events are cancelled, not waited for.
    /// 2. Accepted dispatch tasks finish middleware and spawn any async listener work.
    /// 3. Tracked async listener tasks are awaited.
    /// 4. If the [`shutdown_timeout`](EventBusBuilder::shutdown_timeout) (30 s unless
    ///    configured otherwise) passes, remaining async tasks are
    ///    aborted mid-run (at their next `.await`, so their side effects may be half done)
    ///    and shutdown returns [`EventBusError::ShutdownTimeout`].
    /// 5. Every listener and middleware is dropped (the bus can never call them again), so
    ///    a listener that holds a clone of the bus no longer keeps it alive.
    ///    [`stats`](Self::stats) still reports the subscriptions the bus had. This happens only
    ///    when a `shutdown` call runs to the end: a cancelled call leaves them registered.
    ///
    /// `shutdown` may be called more than once or concurrently: every call
    /// waits for the same drain (steps 2-4), or returns at once once a drain
    /// has timed out, and returns the same result, so a
    /// repeated call returns `Ok(())` (not [`EventBusError::Stopped`]), or
    /// [`EventBusError::ShutdownTimeout`] if the drain timed out.
    ///
    /// While steps 2-3 run, listeners and middleware of this bus that are still handling an accepted
    /// event (async listener tasks, and the sync listeners and middleware of an accepted `publish` or
    /// `publish_detached`) may keep publishing follow-up events (as in Spring); those are delivered and
    /// waited for too. Everyone else gets
    /// [`EventBusError::Stopped`]. Listeners that keep publishing to each other forever therefore
    /// keep the drain going until the `shutdown_timeout` (30 s by default) aborts them; with
    /// [`shutdown_timeout_unbounded`](EventBusBuilder::shutdown_timeout_unbounded) shutdown never finishes.
    ///
    /// When called from inside this bus's own work (an async listener, or the middleware and sync
    /// listeners of an accepted publish), waiting would include the caller's own work and never finish. Instead the bus is
    /// marked stopped (step 1), steps 2-4 run in a background task, and `shutdown`
    /// returns `Ok(())` immediately; a timeout there is only logged.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::ShutdownTimeout`] if the configured
    /// `shutdown_timeout` elapsed before all async tasks completed.
    pub async fn shutdown(&self) -> Result<(), EventBusError> {
        let first_close = self.inner.close_dispatches();
        if first_close {
            self.log_cancelled_scheduled();
        }

        if self.in_own_work() {
            if first_close {
                let bus = self.clone();
                tokio::spawn(async move {
                    if let Err(err) = bus.drain_after_close().await {
                        tracing::error!(error = %err, "bus.shutdown.failed");
                    }
                });
            }
            return Ok(());
        }

        self.drain_after_close().await
    }

    async fn drain_after_close(&self) -> Result<(), EventBusError> {
        // Pending `next()` futures can no longer be fed once the drain ends: resolve them to `Stopped`. A guard, so a
        // cancelled `shutdown()` (e.g. under `tokio::time::timeout`) or the early return below cannot leave them hanging.
        struct ClearWaiters<'a>(&'a EventBus);
        impl Drop for ClearWaiters<'_> {
            fn drop(&mut self) {
                self.0.inner.waiters.clear();
            }
        }
        let _clear_waiters = ClearWaiters(self);

        // An earlier drain already timed out (only a timeout sets this): don't wait the full timeout again.
        if self.inner.tracker.is_rejecting_new_tasks() {
            self.release_handlers();
            return Err(EventBusError::ShutdownTimeout);
        }
        // Set by the first `close_dispatches` (none = unbounded): a later call after a cancelled one keeps the deadline
        // `shutdown_deadline()` reported instead of starting a new one.
        let deadline = self.inner.shutdown_deadline.get().copied();

        let mut timed_out = self.wait_for_dispatches_to_drain(Self::remaining_timeout(deadline)).await;
        if timed_out {
            if let Some(limit) = &self.inner.async_limit {
                limit.close();
            }
            self.inner.tracker.reject_new_tasks();
            timed_out |= self.inner.tracker.shutdown(Some(Duration::ZERO)).await;
        } else {
            timed_out |= self.inner.tracker.shutdown(Self::remaining_timeout(deadline)).await;
        }

        self.release_handlers();

        // Sticky: a call that finds tasks aborted by an earlier or concurrent call's timeout reports it too.
        if timed_out || self.inner.tracker.is_rejecting_new_tasks() {
            Err(EventBusError::ShutdownTimeout)
        } else {
            Ok(())
        }
    }

    /// Drop every listener and middleware once the drain is over: a stopped bus never calls them again, and a
    /// listener holding an `EventBus` clone would otherwise keep the bus (and whatever it captures) alive forever.
    /// Work still running after a timeout keeps the snapshot it loaded, so this cannot pull a handler from under it.
    fn release_handlers(&self) {
        let mut registry = self.lock_registry();
        let old_registry = registry.release_handlers();
        let old_snapshot = self.inner.snapshot.swap(Arc::new(registry.snapshot()));
        // Drop after unlocking: a handler's drop may re-lock (e.g. a `SubscriptionGuard` it owns).
        drop(registry);
        drop((old_registry, old_snapshot));
    }

    /// Return `true` until [`shutdown`](Self::shutdown) has been called.
    ///
    /// This only reports whether the bus still accepts work; it is not a health
    /// check of the listeners. It performs only an atomic load.
    pub fn is_running(&self) -> bool {
        !self.inner.is_stopped()
    }

    /// A future that resolves once [`shutdown`](Self::shutdown) has started (immediately if it already has),
    /// or once every `EventBus` handle has been dropped.
    ///
    /// Long-running async listeners can race their work against it to checkpoint and return early
    /// instead of being aborted at the [`shutdown_timeout`](EventBusBuilder::shutdown_timeout).
    /// The future does not keep the bus alive, is cheap to create and cancel-safe.
    ///
    /// ```
    /// use jaeb::{EventBus, EventHandler, HandlerResult};
    ///
    /// struct Import;
    ///
    /// struct Importer;
    ///
    /// impl EventHandler<Import> for Importer {
    ///     async fn handle(&self, _event: &Import, bus: &EventBus) -> HandlerResult {
    ///         let work = tokio::time::sleep(std::time::Duration::from_secs(3600));
    ///         tokio::select! {
    ///             () = work => Ok(()),
    ///             () = bus.stopping() => {
    ///                 // Save progress here; `bus.shutdown_deadline()` says how long there is.
    ///                 Ok(())
    ///             }
    ///         }
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bus = EventBus::builder().build().expect("build bus");
    /// let _sub = bus.subscribe(Importer).expect("subscribe");
    /// bus.publish(Import).await.expect("publish");
    /// bus.shutdown().await.expect("the importer stops early");
    /// # }
    /// ```
    pub fn stopping(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stopping = self.inner.stopping.subscribe();
        async move {
            // An `Err` means the sender was dropped with the bus: treat that as stopping too.
            let _ = stopping.wait_for(|stopping| *stopping).await;
        }
    }

    /// When the shutdown drain will abort the remaining async listener tasks.
    ///
    /// `None` while the bus is running and when the shutdown timeout is unbounded
    /// ([`shutdown_timeout_unbounded`](EventBusBuilder::shutdown_timeout_unbounded)); otherwise
    /// the moment the first [`shutdown`](Self::shutdown) call started plus the `shutdown_timeout`.
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bus = jaeb::EventBus::builder().build().expect("build bus");
    /// assert!(bus.shutdown_deadline().is_none());
    /// bus.shutdown().await.expect("shutdown");
    /// assert!(bus.shutdown_deadline().is_some()); // 30 s default timeout
    /// # }
    /// ```
    pub fn shutdown_deadline(&self) -> Option<tokio::time::Instant> {
        self.inner.shutdown_deadline.get().copied()
    }

    /// Whether a publish from the current task would be accepted: running, or the bus's own work during the
    /// shutdown drain (mirrors [`begin_dispatch`](Self::begin_dispatch)).
    #[cfg_attr(not(feature = "persistence"), allow(dead_code))]
    pub(crate) fn accepts_publish(&self) -> bool {
        !self.inner.is_stopped() || self.in_own_work_during_drain()
    }

    /// Wait until no publish is dispatching and no async listener task is running.
    ///
    /// `publish` may return before its async listeners finish; await this to know
    /// that they (and any follow-up events they published) are done. It returns
    /// immediately when the bus is already idle, and does not stop new work: a
    /// publish from another task can make the bus busy again right after it returns.
    /// Wrap it in [`tokio::time::timeout`] to bound the wait.
    ///
    /// Called from inside this bus's own work (an async listener, or a middleware or
    /// sync listener of a running publish) it returns immediately: the caller itself
    /// keeps the bus busy, so waiting would never end.
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bus = jaeb::EventBus::builder().build().expect("build bus");
    /// bus.wait_idle().await;
    /// # }
    /// ```
    pub async fn wait_idle(&self) {
        if self.in_own_work() {
            return;
        }
        loop {
            self.wait_for_dispatches_to_drain(None).await;
            self.inner.tracker.wait_idle().await;
            // An async task may have published a follow-up before it finished.
            if self.inner.dispatches_in_flight() == 0 {
                return;
            }
        }
    }

    /// Return a point-in-time snapshot of the bus internal state as
    /// [`BusStats`].
    ///
    /// Useful for observability, health checks, and debugging. The snapshot is
    /// computed under a brief registry lock and reflects the state at the
    /// moment of the call.
    ///
    /// Unlike the other operations it keeps working after [`shutdown`](Self::shutdown), so the final
    /// state (e.g. what was still in flight after a [`ShutdownTimeout`](EventBusError::ShutdownTimeout))
    /// can be inspected.
    pub fn stats(&self) -> BusStats {
        let mut stats = self
            .lock_registry()
            .stats(self.inner.tracker.in_flight(), self.inner.dispatches_in_flight());
        // Shutdown cancels every pending scheduled publish; their tasks decrement the counter only when they next run
        // (zeroing it here would underflow then), so a stopped bus reports 0 like `ScheduledPublish::is_pending`.
        stats.scheduled_pending = if self.inner.is_stopped() {
            0
        } else {
            self.inner.scheduled_pending.load(Ordering::Acquire)
        };
        stats
    }
}

pub(super) struct DispatchGuard<'a> {
    inner: &'a Inner,
}

impl DispatchGuard<'_> {
    fn finish_inner(inner: &Inner) {
        let prev = inner.dispatch_state.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev & DISPATCH_COUNT_MASK > 0, "dispatch counter underflow");
        // Only a registered drain needs the wake-up (a mutex lock); see `Inner::drained_after_register`.
        if (prev & DISPATCH_COUNT_MASK) == 1 && inner.drain_waiters.load(Ordering::Relaxed) != 0 {
            inner.dispatches_drained.notify_waiters();
        }
    }
}

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        Self::finish_inner(self.inner);
    }
}

/// A registered drain waiter (see [`Inner::register_drain_waiter`]); unregisters on drop.
pub(super) struct DrainWaiter<'a>(&'a Inner);

impl Drop for DrainWaiter<'_> {
    fn drop(&mut self) {
        self.0.drain_waiters.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Owning variant of [`DispatchGuard`], for dispatches accepted now but run in a spawned task.
pub(super) struct OwnedDispatchGuard(Arc<Inner>);

impl Drop for OwnedDispatchGuard {
    fn drop(&mut self) {
        DispatchGuard::finish_inner(&self.0);
    }
}
