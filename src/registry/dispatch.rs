use std::any::{Any, TypeId};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use futures_util::FutureExt;
#[cfg(feature = "trace")]
use tracing::Instrument;
use tracing::{debug, error, warn};

use super::types::{
    DispatchContext, ErasedAsyncHandlerFn, ErasedMiddleware, ErasedProcess, ErasedSyncHandlerFn, EventType, ListenerEntry, ListenerFailure,
    ListenerKind, RegistrySnapshot, TypeSlot,
};
use crate::bus::EventBus;
use crate::error::{EventBusError, HandlerError, HandlerFailure, HandlerPanicked, HandlerResult, HandlerTimedOut, NonRetryable};
use crate::middleware::{MiddlewareDecision, PublishOutcome};
use crate::types::{AnyEvent, DeadLetter, RetryPredicate, WhenFull};
#[cfg(feature = "metrics")]
use metrics::counter;

#[cfg(feature = "metrics")]
use crate::metrics::{PermitWaitTimer, TimerGuard};

fn extract_panic_message(panic_payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = panic_payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "handler panicked".to_string()
    }
}

/// A caught handler panic: never retried, and always logged at ERROR.
fn handler_panic_error(panic_payload: Box<dyn Any + Send>) -> HandlerError {
    Box::new(NonRetryable(Box::new(HandlerPanicked::new(extract_panic_message(panic_payload)))))
}

fn middleware_panic_error(event_name: &'static str, panic_payload: Box<dyn Any + Send>) -> EventBusError {
    EventBusError::MiddlewarePanicked {
        event_name,
        message: extract_panic_message(panic_payload),
    }
}

/// How long a listener may wait for a concurrency permit before the wait is logged.
const PERMIT_WAIT_WARN_AFTER: Duration = Duration::from_secs(5);

/// Why a permit wait ended without a permit.
enum PermitWaitError {
    /// The semaphore was closed by a timed-out shutdown.
    Closed,
    /// `publish_permit_timeout` passed.
    TimedOut(Duration),
}

/// Wait for a `max_concurrent_async` permit or a listener's `max_concurrent` slot, logging `publish.permit_wait` once if it takes long:
/// a wait that never ends is usually a handler awaiting a task that publishes (see the builder docs).
/// `deferred`: the wait runs inside the listener's spawned task (nested publish), not in `publish`.
/// `give_up_after`: the bus's `publish_permit_timeout` (only for waits in `publish`).
/// `kind`: `"listener"` (a `max_concurrent` slot) or `"bus"` (the `max_concurrent_async` permit), the metrics label.
async fn acquire_permit(
    limit: Arc<Semaphore>,
    event_name: &'static str,
    listener: &ListenerEntry,
    deferred: bool,
    give_up_after: Option<Duration>,
    #[cfg_attr(not(feature = "metrics"), allow(unused_variables))] kind: &'static str,
) -> Result<OwnedSemaphorePermit, PermitWaitError> {
    // Fast path without a timer: no per-listener timer cost, and runtimes built without
    // `enable_time` keep working whenever a permit is free.
    let limit = match Arc::clone(&limit).try_acquire_owned() {
        Ok(permit) => return Ok(permit),
        Err(TryAcquireError::Closed) => return Err(PermitWaitError::Closed),
        Err(TryAcquireError::NoPermits) => limit,
    };
    #[cfg(feature = "metrics")]
    let _timer = PermitWaitTimer::start(event_name, listener.metrics_label.clone(), kind);
    let wait = async {
        let mut acquire = std::pin::pin!(limit.acquire_owned());
        match tokio::time::timeout(PERMIT_WAIT_WARN_AFTER, &mut acquire).await {
            Ok(permit) => permit,
            Err(_) => {
                warn!(
                    event = event_name,
                    listener_id = listener.id.as_u64(),
                    handler_name = listener.name,
                    deferred,
                    waited_ms = PERMIT_WAIT_WARN_AFTER.as_millis() as u64,
                    "publish.permit_wait"
                );
                acquire.await
            }
        }
    };
    let Some(timeout) = give_up_after else {
        return wait.await.map_err(|_| PermitWaitError::Closed);
    };
    match tokio::time::timeout(timeout, wait).await {
        Ok(permit) => permit.map_err(|_| PermitWaitError::Closed),
        Err(_) => {
            warn!(
                event = event_name,
                listener_id = listener.id.as_u64(),
                handler_name = listener.name,
                timeout_ms = timeout.as_millis() as u64,
                "publish.permit_timeout"
            );
            #[cfg(feature = "metrics")]
            counter!("eventbus.permit_timeout", "event" => event_name, "handler" => listener.metrics_label.clone(), "kind" => kind).increment(1);
            Err(PermitWaitError::TimedOut(timeout))
        }
    }
}

tokio::task_local! {
    /// Set while an async handler task runs; nested publishes of the same bus defer their permit wait into
    /// the spawned task. One value is enough: it is only scoped around a freshly spawned task, so nested
    /// dispatches awaited inside it never hide it.
    pub(crate) static IN_ASYNC_HANDLER: AsyncTaskScope;
    /// The ids of the buses whose accepted dispatches are running (innermost last) while their middleware
    /// and sync listeners run: their follow-up publishes are accepted during a shutdown drain, and `shutdown`
    /// called from async middleware must not wait for its own publish. A chain, because bus A's dispatch
    /// may await bus B's, whose sync listener publishes back to A.
    pub(crate) static IN_DISPATCH: DispatchChain;
}

/// The value of [`IN_ASYNC_HANDLER`].
#[derive(Clone)]
pub(crate) struct AsyncTaskScope {
    /// The running bus's [`EventBus::id`].
    pub(crate) bus_id: usize,
    /// The `max_concurrent` slots this task holds, plus those of the `publish_and_wait` callers waiting
    /// for it (up the chain): `publish_and_wait` for a listener needing one of them would never return.
    held: Option<Arc<[Arc<Semaphore>]>>,
}

impl AsyncTaskScope {
    /// `true` inside an async listener task of bus `id`.
    pub(crate) fn current_is(id: usize) -> bool {
        IN_ASYNC_HANDLER.try_with(|scope| scope.bus_id == id).unwrap_or(false)
    }

    /// Whether the current task (or a `publish_and_wait` caller waiting for it) holds `slot`.
    fn current_holds(slot: &Arc<Semaphore>) -> bool {
        IN_ASYNC_HANDLER
            .try_with(|scope| scope.held.as_ref().is_some_and(|held| held.iter().any(|s| Arc::ptr_eq(s, slot))))
            .unwrap_or(false)
    }
}

/// The value of [`IN_DISPATCH`]: the innermost dispatching bus plus the ids of the enclosing ones.
/// Split so the common case (no enclosing dispatch) allocates nothing.
#[derive(Clone)]
pub(crate) struct DispatchChain {
    id: usize,
    outer: Option<Arc<[usize]>>,
}

impl DispatchChain {
    /// The chain for a dispatch of bus `id` started from the current task.
    pub(crate) fn enter(id: usize) -> Self {
        let outer = IN_DISPATCH
            .try_with(|cur| cur.outer.iter().flat_map(|o| o.iter().copied()).chain([cur.id]).collect())
            .ok();
        Self { id, outer }
    }

    pub(crate) fn contains(&self, id: usize) -> bool {
        self.id == id || self.outer.as_ref().is_some_and(|o| o.contains(&id))
    }
}

async fn finalize_listener_failure(bus: &EventBus, failure: ListenerFailure) {
    report_failure(&failure, false);
    if let Some(dead_letter) = dead_letter_from_failure(failure) {
        let snapshot = bus.inner.snapshot.load_full();
        deliver_dead_letter(bus, snapshot.as_ref(), dead_letter).await;
    }
}

/// The middlewares one dispatch runs: global (unless `skip_global`) then typed. Fixed by the snapshot for the whole dispatch.
/// Dropped before [`finish`](Self::finish) (the publish future was cancelled), it still gives every middleware that
/// passed its one `after` call, marked `cancelled`.
struct MiddlewareChain<'a> {
    global: &'a [(crate::types::SubscriptionId, ErasedMiddleware)],
    typed: &'a [super::types::TypedMiddlewareSlot],
    event: &'a EventType,
    event_name: &'static str,
    /// How many middlewares (from the front) returned `Continue`: only those get their `after` hook.
    passed: usize,
    /// Async listener tasks spawned so far.
    async_spawned: usize,
    finished: bool,
    /// `None` without middleware: then no `after` hook can run, and the clock read is skipped.
    started: Option<Instant>,
}

impl<'a> MiddlewareChain<'a> {
    fn new(snapshot: &'a RegistrySnapshot, slot: Option<&'a TypeSlot>, skip_global: bool, event: &'a EventType, event_name: &'static str) -> Self {
        let global: &[_] = if skip_global { &[] } else { &snapshot.global_middlewares };
        let typed: &[_] = slot.map_or(&[], |slot| &slot.middlewares);
        Self {
            started: (!global.is_empty() || !typed.is_empty()).then(Instant::now),
            global,
            typed,
            event,
            event_name,
            passed: 0,
            async_spawned: 0,
            finished: false,
        }
    }

    /// Run the middlewares in order. Every publish (dead letters included) passes through here exactly once,
    /// except the no-listener fast path in `dispatch_accepted`, which counts `eventbus.publish` itself.
    async fn run(&mut self) -> Result<(), EventBusError> {
        let (event, event_name) = (self.event, self.event_name);
        #[cfg(feature = "metrics")]
        counter!("eventbus.publish", "event" => event_name).increment(1);

        let global = self.global.iter().map(|(_, mw)| mw);
        let typed = self.typed.iter().map(|mw| &mw.middleware);
        for mw in global.chain(typed) {
            let decision = match &mw.process {
                ErasedProcess::Async(f) => AssertUnwindSafe(f(event_name, Arc::clone(event))).catch_unwind().await,
                ErasedProcess::Sync(f) => catch_unwind(AssertUnwindSafe(|| f(event_name, event))),
            }
            .map_err(|payload| middleware_panic_error(event_name, payload))?;
            if let MiddlewareDecision::Reject(reason) = decision {
                #[cfg(feature = "trace")]
                tracing::trace!(event = event_name, reason = %reason, "middleware.rejected");
                return Err(EventBusError::MiddlewareRejected { event_name, reason });
            }
            self.passed += 1;
        }
        Ok(())
    }

    /// The dispatch ended: call the `after` hooks with its result.
    fn finish(mut self, result: &Result<(), EventBusError>) {
        self.finished = true;
        self.after(result.as_ref().map(|_| ()), false);
    }

    /// Call `after` on every middleware that passed, last first. A panicking hook is logged and skipped.
    fn after(&self, result: Result<(), &EventBusError>, cancelled: bool) {
        if self.passed == 0 {
            return;
        }
        let event_name = self.event_name;
        let outcome = PublishOutcome {
            result,
            elapsed: self.started.map_or(Duration::ZERO, |started| started.elapsed()),
            async_spawned: self.async_spawned,
            cancelled,
        };
        let global = self.global[..self.passed.min(self.global.len())].iter().map(|(_, mw)| mw);
        let typed = self.typed[..self.passed.saturating_sub(self.global.len())]
            .iter()
            .map(|mw| &mw.middleware);
        for mw in typed.rev().chain(global.rev()) {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| (mw.after)(event_name, self.event, &outcome))) {
                error!(
                    event = event_name,
                    panic_message = extract_panic_message(payload),
                    "middleware.after_panicked"
                );
            }
        }
    }
}

impl Drop for MiddlewareChain<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.after(Ok(()), true);
        }
    }
}

/// Run one listener invocation with its retries; the only place that decides when to retry or give up.
/// `condition_panic`: the listener's condition panicked, which fails the first attempt like a handler panic.
async fn run_with_retries<Fut>(
    listener: &ListenerEntry,
    event: &EventType,
    event_name: &'static str,
    dead_letter: bool,
    mut condition_panic: Option<HandlerError>,
    mut attempt: impl FnMut() -> Fut,
) -> Result<(), ListenerFailure>
where
    Fut: Future<Output = HandlerResult>,
{
    let policy = listener.subscription_policy;
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        let result = match condition_panic.take() {
            Some(err) => Err(err),
            None => {
                #[cfg(feature = "metrics")]
                let _timer = TimerGuard::start(event_name, listener.metrics_label.clone());
                attempt().await
            }
        };

        let Err(err) = result else {
            #[cfg(feature = "trace")]
            tracing::trace!(
                event = event_name,
                listener_id = listener.id.as_u64(),
                handler_name = listener.name,
                attempts,
                "handler.completed"
            );
            return Ok(());
        };
        // `NonRetryable` is unwrapped so dead letters and `HandlerFailed` carry the handler's own error.
        let (err, retryable) = match err.downcast::<NonRetryable>() {
            Ok(marker) => (marker.0, false),
            Err(err) => (err, true),
        };
        let exhausted = attempts > policy.max_retries;
        // Cut short (not exhausted): `NonRetryable` (incl. panics), or `retry_if` refused a retry that was still left.
        let permanent = !retryable || (!exhausted && policy.retry_if.is_some_and(|retry| !retry_allowed(retry, err.as_ref())));
        if exhausted || permanent {
            return Err(ListenerFailure {
                event_name,
                subscription_id: listener.id,
                attempts,
                error: Arc::from(err),
                dead_letter,
                event: Arc::clone(event),
                handler_name: listener.name,
                permanent,
                non_retryable: !retryable,
                #[cfg(feature = "metrics")]
                metrics_label: listener.metrics_label.clone(),
            });
        }
        warn!(
            event = event_name,
            listener_id = listener.id.as_u64(),
            handler_name = listener.name,
            attempts,
            // Counts the retry about to run: `retries_left = 1` means exactly one more attempt follows.
            retries_left = policy.max_retries - attempts + 1,
            error = %err,
            "handler.retry"
        );
        #[cfg(feature = "metrics")]
        counter!("eventbus.handler.retry", "event" => event_name, "handler" => listener.metrics_label.clone()).increment(1);
        Box::pin(tokio::time::sleep(policy.retry_delay(attempts - 1))).await;
    }
}

/// Ask the `retry_if` predicate; a panicking predicate counts as "do not retry" so the failure is still reported.
fn retry_allowed(retry: RetryPredicate, err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    catch_unwind(AssertUnwindSafe(|| retry(err))).unwrap_or(false)
}

/// The event as an async listener's erased fns expect it: wrapped in an [`AnyEvent`] for a wildcard listener
/// (one allocation), else the event itself. Failure records keep the original event. Sync listeners wrap on the stack.
fn handler_event(listener: &ListenerEntry, event: &EventType, event_name: &'static str) -> EventType {
    if listener.wildcard {
        Arc::new(AnyEvent::new(event_name, Arc::clone(event)))
    } else {
        Arc::clone(event)
    }
}

/// Evaluate the listener's condition on its [`handler_event`]: `Ok(false)` skips the event (not an invocation),
/// `Err` is the panic as a handler-panic error.
fn condition_holds(
    listener: &ListenerEntry,
    event: &(dyn Any + Send + Sync),
    #[cfg_attr(not(feature = "trace"), allow(unused_variables))] event_name: &'static str,
) -> Result<bool, HandlerError> {
    let holds = catch_unwind(AssertUnwindSafe(|| (listener.condition)(event))).map_err(handler_panic_error)?;
    #[cfg(feature = "trace")]
    if !holds {
        tracing::trace!(
            event = event_name,
            listener_id = listener.id.as_u64(),
            handler_name = listener.name,
            "handler.skipped"
        );
    }
    Ok(holds)
}

/// Run one sync listener with its retries, unless its condition skips the event. A terminal failure is returned, not logged.
async fn run_sync_listener(
    bus: &EventBus,
    listener: &ListenerEntry,
    handler: &ErasedSyncHandlerFn,
    event: &EventType,
    event_name: &'static str,
) -> Result<(), ListenerFailure> {
    // A wildcard listener's `AnyEvent` lives on the stack: no allocation per call.
    let wrapped;
    let handler_event: &(dyn Any + Send + Sync) = if listener.wildcard {
        wrapped = AnyEvent::new(event_name, Arc::clone(event));
        &wrapped
    } else {
        event.as_ref()
    };
    let condition_panic = match condition_holds(listener, handler_event, event_name) {
        Ok(true) => None,
        Ok(false) => return Ok(()),
        Err(err) => Some(err),
    };
    let attempt = || {
        std::future::ready(
            catch_unwind(AssertUnwindSafe(|| handler(handler_event, bus))).unwrap_or_else(|panic_payload| Err(handler_panic_error(panic_payload))),
        )
    };
    // Sync failures propagate to the publisher, never to dead letters.
    run_with_retries(listener, event, event_name, false, condition_panic, attempt).await
}

/// Runs every DeadLetter listener in order, awaited in the current (failing listener's) task: async ones are
/// not spawned and take no permit (the failing task still holds its `max_concurrent_async` permit).
async fn deliver_dead_letter(bus: &EventBus, snapshot: &RegistrySnapshot, dead_letter: DeadLetter) {
    let event_name = std::any::type_name::<DeadLetter>();
    let event = Arc::new(dead_letter) as EventType;

    let slot = snapshot.by_type.get(&TypeId::of::<DeadLetter>()).map(AsRef::as_ref);
    // Global middleware (e.g. an allow-list) must not silently swallow failure records; only typed DeadLetter middleware applies.
    let mut middlewares = MiddlewareChain::new(snapshot, slot, true, &event, event_name);
    let result = middlewares.run().await;
    if let Err(err) = &result {
        // A panicking DeadLetter middleware is a bug that loses failure records: ERROR, not WARN.
        if matches!(err, EventBusError::MiddlewarePanicked { .. }) {
            error!(reason = %err, "dead_letter.dropped");
        } else {
            warn!(reason = %err, "dead_letter.dropped");
        }
    } else {
        deliver_dead_letter_to_listeners(bus, slot, &event, event_name).await;
    }
    middlewares.finish(&result);
}

async fn deliver_dead_letter_to_listeners(bus: &EventBus, slot: Option<&TypeSlot>, event: &EventType, event_name: &'static str) {
    let bus_timeout = bus.inner.handler_timeout;
    bus.inner.waiters.wake(TypeId::of::<DeadLetter>(), event);
    let Some(slot) = slot.filter(|slot| !slot.listeners.is_empty()) else {
        debug!("dead_letter.no_listener");
        return;
    };
    // Dead-letter listener failures are already logged; never propagate or recurse, and keep going.
    for listener in slot.listeners.iter() {
        let result = match &listener.kind {
            ListenerKind::Sync(handler) => run_sync_listener(bus, listener, handler, event, event_name).await,
            ListenerKind::Async(handler) => match condition_holds(listener, event.as_ref(), event_name) {
                Ok(false) => Ok(()),
                holds => {
                    let condition_panic = holds.err();
                    let handler_event = Arc::clone(event);
                    execute_async_listener(
                        Arc::clone(handler),
                        Arc::clone(event),
                        handler_event,
                        event_name,
                        listener,
                        bus_timeout,
                        condition_panic,
                    )
                    .await
                }
            },
        };
        // The failure is only logged: `finalize_listener_failure` is not called, so it never becomes a dead letter.
        if let Err(failure) = result {
            report_failure(&failure, false);
        }
    }
}

/// `handler_event`: what the handler receives ([`handler_event`]); `event` is the original, for the failure record.
async fn execute_async_listener(
    handler: ErasedAsyncHandlerFn,
    event: EventType,
    handler_event: EventType,
    event_name: &'static str,
    listener: &ListenerEntry,
    bus_timeout: Option<Duration>,
    condition_panic: Option<HandlerError>,
) -> Result<(), ListenerFailure> {
    let handler_timeout = listener.subscription_policy.timeout.or(bus_timeout);
    let attempt = || {
        let attempt = AssertUnwindSafe(handler(Arc::clone(&handler_event))).catch_unwind();
        async move {
            let outcome = match handler_timeout {
                Some(timeout) => tokio::time::timeout(timeout, attempt).await.map_err(|_| HandlerTimedOut::new(timeout)),
                None => Ok(attempt.await),
            };
            match outcome {
                Ok(Ok(inner)) => inner,
                Ok(Err(panic_payload)) => Err(handler_panic_error(panic_payload)),
                Err(timed_out) => Err(Box::new(timed_out) as HandlerError),
            }
        }
    };
    run_with_retries(
        listener,
        &event,
        event_name,
        listener.subscription_policy.dead_letter,
        condition_panic,
        attempt,
    )
    .await
}

/// Returns whether a task was spawned (not when the condition skipped the event or a full listener dropped it).
/// Fails with `Stopped` when the bus is shutting down, or `PermitTimeout` when `publish_permit_timeout` passed.
async fn spawn_async_listener(
    listener: &Arc<ListenerEntry>,
    handler: &ErasedAsyncHandlerFn,
    event: EventType,
    event_name: &'static str,
    dispatch_ctx: &DispatchContext<'_>,
) -> Result<bool, EventBusError> {
    // Condition first: a skipped event costs no slot, permit or task. A panic fails the spawned task's first attempt.
    let handler_event = handler_event(listener, &event, event_name);
    let condition_panic = match condition_holds(listener, handler_event.as_ref(), event_name) {
        Ok(true) => None,
        Ok(false) => return Ok(false),
        Err(err) => Some(err),
    };
    let bus = dispatch_ctx.bus.clone();
    // A publish awaited directly inside an async handler of this same bus already holds one of its permits (and
    // maybe this listener's slot), so waiting here could deadlock once all of them are held by publishing handlers:
    // defer the waits into the task.
    // This also covers a handler that awaits another bus's publish whose sync listener publishes back here: the
    // marker survives the awaited dispatch, and the handler's permit is held up the chain, so deferring is the safe choice.
    // Another bus's handler holds none of this bus's permits, so it waits like any publisher.
    // Tasks the handler spawns do not inherit the task-local (Tokio offers no spawn hook), so a handler awaiting
    // a spawned task that publishes here can deadlock at the limit: a documented limitation of
    // `max_concurrent_async`, made visible by the `publish.permit_wait` warning, turned into an error by
    // `publish_permit_timeout`, and otherwise bounded by `handler_timeout` /
    // `shutdown_timeout`.
    let nested = AsyncTaskScope::current_is(bus.id());
    // A panicked condition never calls the handler, so it takes no slot or permit and is always reported.
    let limit = if condition_panic.is_none() { listener.limit.as_ref() } else { None };
    // Per-listener slot first, then the bus permit: no bus permit is held while waiting on one listener.
    let (listener_permit, deferred_listener_limit) = match limit {
        None => (None, None),
        // `publish_and_wait` for a listener whose slot this task (or a caller waiting for it) holds: the slot
        // is only freed once the wait ends, so fail instead of hanging. A plain `publish` just defers (no wait).
        Some(limit)
            if dispatch_ctx.waiter.is_some() && listener.subscription_policy.when_full == WhenFull::Wait && AsyncTaskScope::current_holds(limit) =>
        {
            return Err(EventBusError::WouldDeadlock);
        }
        // A full listener drops the event (not a failure, no dead letter).
        Some(limit) if listener.subscription_policy.when_full == WhenFull::Drop => match Arc::clone(limit).try_acquire_owned() {
            Ok(permit) => (Some(permit), None),
            Err(_) => {
                warn!(
                    event = event_name,
                    listener_id = listener.id.as_u64(),
                    handler_name = listener.name,
                    max_concurrent = listener.subscription_policy.max_concurrent,
                    "handler.dropped"
                );
                #[cfg(feature = "metrics")]
                counter!("eventbus.handler.dropped", "event" => event_name, "handler" => listener.metrics_label.clone()).increment(1);
                return Ok(false);
            }
        },
        Some(limit) if nested => (None, Some(Arc::clone(limit))),
        // Boxed (here and below): only limited listeners wait, and inline the wait would grow every publish future.
        Some(limit) => match Box::pin(acquire_permit(
            Arc::clone(limit),
            event_name,
            listener,
            false,
            bus.inner.publish_permit_timeout,
            "listener",
        ))
        .await
        {
            Ok(permit) => (Some(permit), None),
            // Listener semaphores are never closed; kept for symmetry with the bus permit.
            Err(PermitWaitError::Closed) => return Err(EventBusError::Stopped),
            Err(PermitWaitError::TimedOut(timeout)) => return Err(EventBusError::PermitTimeout { event_name, timeout }),
        },
    };
    // Backpressure: wait for a bus permit before spawning; the task holds it (and the slot) across all retries.
    let async_limit = if condition_panic.is_none() {
        bus.inner.async_limit.as_ref()
    } else {
        None
    };
    let (permit, deferred_limit) = match async_limit {
        Some(limit) if nested => (None, Some(Arc::clone(limit))),
        Some(limit) => match Box::pin(acquire_permit(
            Arc::clone(limit),
            event_name,
            listener,
            false,
            bus.inner.publish_permit_timeout,
            "bus",
        ))
        .await
        {
            Ok(permit) => (Some(permit), None),
            // Closed by a timed-out shutdown.
            Err(PermitWaitError::Closed) => return Err(EventBusError::Stopped),
            Err(PermitWaitError::TimedOut(timeout)) => return Err(EventBusError::PermitTimeout { event_name, timeout }),
        },
        None => (None, None),
    };
    let handler = Arc::clone(handler);
    let listener = Arc::clone(listener);
    let mut report = dispatch_ctx.waiter.map(|waiter| WaiterReport {
        index: waiter.spawned.fetch_add(1, Ordering::Relaxed),
        tx: Some(waiter.tx.clone()),
        event_name,
        subscription_id: listener.id,
        handler_name: listener.name,
    });

    // The new task holds its own slot; a waiting `publish_and_wait` caller also passes on the slots it holds.
    let inherited = dispatch_ctx
        .waiter
        .and_then(|_| IN_ASYNC_HANDLER.try_with(|scope| scope.held.clone()).ok().flatten());
    let held = match (limit, inherited) {
        (None, inherited) => inherited,
        (Some(own), None) => Some(Arc::from([Arc::clone(own)])),
        (Some(own), Some(inherited)) => Some(inherited.iter().cloned().chain([Arc::clone(own)]).collect()),
    };
    let scope = AsyncTaskScope { bus_id: bus.id(), held };

    let task = IN_ASYNC_HANDLER.scope(scope, async move {
        let _listener_permit = match deferred_listener_limit {
            Some(limit) => match acquire_permit(limit, event_name, &listener, true, None, "listener").await {
                Ok(permit) => Some(permit),
                Err(_) => return,
            },
            None => listener_permit,
        };
        let _permit = match deferred_limit {
            Some(limit) => match acquire_permit(limit, event_name, &listener, true, None, "bus").await {
                Ok(permit) => Some(permit),
                Err(_) => return,
            },
            None => permit,
        };
        let result = execute_async_listener(
            handler,
            event,
            handler_event,
            event_name,
            &listener,
            bus.inner.handler_timeout,
            condition_panic,
        )
        .await;
        let failure = match result {
            Ok(()) => None,
            Err(failure) => {
                let reported = report.as_ref().map(|_| failure.to_public());
                // Boxed: the cold failure path (dead-letter delivery) would otherwise double every task's size.
                Box::pin(finalize_listener_failure(&bus, failure)).await;
                reported
            }
        };
        // Sent after the dead letter, so `publish_and_wait` returns once it was delivered. A dropped waiter is fine.
        if let Some(report) = report.take() {
            report.send(failure);
        }
    });

    #[cfg(feature = "trace")]
    let task = task.instrument(dispatch_ctx.parent_span.clone());

    if dispatch_ctx.bus.inner.tracker.spawn_tracked(task) {
        Ok(true)
    } else {
        Err(EventBusError::Stopped)
    }
}

pub(crate) async fn dispatch_with_snapshot(
    snapshot: &RegistrySnapshot,
    slot: Option<&TypeSlot>,
    event: EventType,
    event_name: &'static str,
    dispatch_ctx: &DispatchContext<'_>,
) -> Result<(), EventBusError> {
    #[cfg(feature = "trace")]
    tracing::trace!(event = event_name, "dispatch.start");
    let mut middlewares = MiddlewareChain::new(snapshot, slot, false, &event, event_name);
    let result = async {
        middlewares.run().await?;
        dispatch_ctx.bus.inner.waiters.wake((*event).type_id(), &event);

        let Some(slot) = slot else {
            return Ok(());
        };

        // One ordered walk: async listeners are spawned when reached, sync ones run inline.
        // A terminal sync failure stops every later listener and propagates to the publisher.
        for listener in slot.listeners.iter() {
            #[cfg(feature = "trace")]
            tracing::trace!(
                event = event_name,
                listener_id = listener.id.as_u64(),
                handler_name = listener.name,
                mode = if matches!(listener.kind, ListenerKind::Async(_)) {
                    "async"
                } else {
                    "sync"
                },
                "dispatch.listener"
            );
            match &listener.kind {
                ListenerKind::Async(handler) => {
                    if spawn_async_listener(listener, handler, Arc::clone(&event), event_name, dispatch_ctx).await? {
                        middlewares.async_spawned += 1;
                    }
                }
                ListenerKind::Sync(handler) => {
                    run_sync_listener(dispatch_ctx.bus, listener, handler, &event, event_name)
                        .await
                        .inspect_err(|failure| report_failure(failure, true))
                        .map_err(|f| EventBusError::HandlerFailed(Box::new(f.to_public())))?;
                }
            }
        }
        Ok(())
    }
    .await;
    middlewares.finish(&result);
    result
}

/// A `publish_and_wait` task's report. Dropped unsent while unwinding (a panic outside the handler's own
/// `catch_unwind`, e.g. in a user error's `Display` while logging), it reports a [`HandlerPanicked`] failure, so only a
/// shutdown-timeout abort (dropped without a panic) leaves the waiter short of a report.
struct WaiterReport {
    index: usize,
    tx: Option<tokio::sync::mpsc::UnboundedSender<crate::registry::types::AsyncOutcome>>,
    event_name: &'static str,
    subscription_id: crate::types::SubscriptionId,
    handler_name: Option<&'static str>,
}

impl WaiterReport {
    fn send(mut self, failure: Option<HandlerFailure>) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send((self.index, failure));
        }
    }
}

impl Drop for WaiterReport {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take().filter(|_| std::thread::panicking()) {
            let failure = HandlerFailure {
                event_name: self.event_name,
                subscription_id: self.subscription_id,
                handler_name: self.handler_name,
                // Unknown: the panic hit after the handler ran (or between attempts).
                attempts: 0,
                error: Arc::new(HandlerPanicked::new("listener task panicked outside the handler".to_owned())),
                permanent: true,
            };
            let _ = tx.send((self.index, Some(failure)));
        }
    }
}

/// Log and count a terminal listener failure.
///
/// `returned_to_caller`: the publisher gets the error back (sync listener), so an ordinary failure is
/// a WARN there, as is a `non_retryable` error; other failures nobody else sees (async, dead-letter
/// listeners) and panics are ERROR.
fn report_failure(failure: &ListenerFailure, returned_to_caller: bool) {
    macro_rules! log_failure {
        ($level:ident) => {
            $level!(
                event = failure.event_name,
                listener_id = failure.subscription_id.as_u64(),
                handler_name = failure.handler_name,
                attempts = failure.attempts,
                error = %failure.error,
                "handler.failed"
            )
        };
    }
    // WARN when someone else owns the outcome: the caller (sync) or the handler itself (`non_retryable`, a
    // deliberate decision). Panics (`NonRetryable` internally) and anything nobody else sees stay ERROR.
    if (returned_to_caller || failure.non_retryable) && !failure.error.is::<HandlerPanicked>() {
        log_failure!(warn);
    } else {
        log_failure!(error);
    }

    #[cfg(feature = "metrics")]
    counter!("eventbus.handler.error", "event" => failure.event_name, "handler" => failure.metrics_label.clone()).increment(1);
}

fn dead_letter_from_failure(failure: ListenerFailure) -> Option<DeadLetter> {
    let dead_letter_type_id = TypeId::of::<DeadLetter>();
    if failure.dead_letter && (*failure.event).type_id() != dead_letter_type_id {
        #[cfg(feature = "metrics")]
        counter!("eventbus.dead_letter", "event" => failure.event_name, "handler" => failure.metrics_label.clone()).increment(1);

        Some(DeadLetter {
            subscription_id: failure.subscription_id,
            attempts: failure.attempts,
            error: failure.error,
            event: AnyEvent::new(failure.event_name, failure.event),
            failed_at: std::time::SystemTime::now(),
            handler_name: failure.handler_name,
            permanent: failure.permanent,
        })
    } else {
        None
    }
}
