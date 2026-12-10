use std::any::{Any, TypeId};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, TryAcquireError};

use futures_util::FutureExt;
#[cfg(feature = "trace")]
use tracing::Instrument;
use tracing::{debug, error, warn};

use super::types::{
    DispatchContext, ErasedAsyncHandlerFn, ErasedMiddleware, ErasedSyncHandlerFn, EventType, ListenerEntry, ListenerFailure, ListenerKind,
    RegistrySnapshot, TypeSlot,
};
use crate::bus::EventBus;
use crate::error::{EventBusError, HandlerError, HandlerPanicked, HandlerResult, HandlerTimedOut, NonRetryable};
use crate::middleware::MiddlewareDecision;
use crate::types::{DeadLetter, RetryPredicate};
#[cfg(feature = "metrics")]
use metrics::counter;

#[cfg(feature = "metrics")]
use crate::metrics::TimerGuard;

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

/// Wait for a `max_concurrent_async` permit, logging `publish.permit_wait` once if it takes long:
/// a wait that never ends is usually a handler awaiting a task that publishes (see the builder docs).
/// `deferred`: the wait runs inside the listener's spawned task (nested publish), not in `publish`.
async fn acquire_permit(
    limit: Arc<Semaphore>,
    event_name: &'static str,
    listener: &ListenerEntry,
    deferred: bool,
) -> Result<OwnedSemaphorePermit, AcquireError> {
    // Fast path without a timer: no per-listener timer cost, and runtimes built without
    // `enable_time` keep working whenever a permit is free.
    let limit = match Arc::clone(&limit).try_acquire_owned() {
        Ok(permit) => return Ok(permit),
        Err(TryAcquireError::Closed) => return limit.acquire_owned().await,
        Err(TryAcquireError::NoPermits) => limit,
    };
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
}

tokio::task_local! {
    /// Set (to the running bus's [`EventBus::id`]) while an async handler task runs; nested publishes
    /// defer their permit wait into the spawned task.
    pub(crate) static IN_ASYNC_HANDLER: usize;
    /// Set (to the running bus's [`EventBus::id`]) while an accepted dispatch runs its middleware and
    /// sync listeners: their follow-up publishes are accepted during a shutdown drain, and `shutdown`
    /// called from async middleware must not wait for its own publish.
    pub(crate) static IN_DISPATCH: usize;
}

async fn finalize_listener_failure(bus: &EventBus, failure: ListenerFailure) {
    report_failure(&failure, false);
    if let Some(dead_letter) = dead_letter_from_failure(failure) {
        let snapshot = bus.inner.snapshot.load_full();
        deliver_dead_letter(snapshot.as_ref(), dead_letter).await;
    }
}

/// Run global (unless `skip_global`) then typed middlewares. Every publish (dead letters included) passes through here exactly once,
/// except the no-listener fast path in `dispatch_accepted`, which counts `eventbus.publish` itself.
async fn run_middlewares(
    snapshot: &RegistrySnapshot,
    slot: Option<&TypeSlot>,
    event: &EventType,
    event_name: &'static str,
    skip_global: bool,
) -> Result<(), EventBusError> {
    #[cfg(feature = "metrics")]
    counter!("eventbus.publish", "event" => event_name).increment(1);

    let global = snapshot.global_middlewares.iter().filter(|_| !skip_global).map(|(_, mw)| mw);
    let typed = slot.into_iter().flat_map(|slot| slot.middlewares.iter()).map(|mw| &mw.middleware);

    for mw in global.chain(typed) {
        let decision = match mw {
            ErasedMiddleware::Async(f) => AssertUnwindSafe(f(event_name, Arc::clone(event))).catch_unwind().await,
            ErasedMiddleware::Sync(f) => catch_unwind(AssertUnwindSafe(|| f(event_name, event.as_ref()))),
        }
        .map_err(|payload| middleware_panic_error(event_name, payload))?;
        if let MiddlewareDecision::Reject(reason) = decision {
            #[cfg(feature = "trace")]
            tracing::trace!(event = event_name, reason = %reason, "middleware.rejected");
            return Err(EventBusError::MiddlewareRejected { event_name, reason });
        }
    }
    Ok(())
}

/// Run one listener invocation with its retries; the only place that decides when to retry or give up.
async fn run_with_retries<Fut>(
    listener: &ListenerEntry,
    event: &EventType,
    event_name: &'static str,
    dead_letter: bool,
    mut attempt: impl FnMut() -> Fut,
) -> Result<(), ListenerFailure>
where
    Fut: Future<Output = HandlerResult>,
{
    let policy = listener.subscription_policy;
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        let result = {
            #[cfg(feature = "metrics")]
            let _timer = TimerGuard::start(event_name, listener.metrics_label.clone());
            attempt().await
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
        tokio::time::sleep(policy.retry_delay(attempts - 1)).await;
    }
}

/// Ask the `retry_if` predicate; a panicking predicate counts as "do not retry" so the failure is still reported.
fn retry_allowed(retry: RetryPredicate, err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    catch_unwind(AssertUnwindSafe(|| retry(err))).unwrap_or(false)
}

/// Run one sync listener with its retries. A terminal failure is returned, not logged.
async fn run_sync_listener(
    listener: &ListenerEntry,
    handler: &ErasedSyncHandlerFn,
    event: &EventType,
    event_name: &'static str,
) -> Result<(), ListenerFailure> {
    let attempt = || {
        std::future::ready(
            catch_unwind(AssertUnwindSafe(|| handler(event.as_ref()))).unwrap_or_else(|panic_payload| Err(handler_panic_error(panic_payload))),
        )
    };
    // Sync failures propagate to the publisher, never to dead letters.
    run_with_retries(listener, event, event_name, false, attempt).await
}

async fn deliver_dead_letter(snapshot: &RegistrySnapshot, dead_letter: DeadLetter) {
    let event_name = std::any::type_name::<DeadLetter>();
    let event = Arc::new(dead_letter) as EventType;

    let slot = snapshot.by_type.get(&TypeId::of::<DeadLetter>()).map(AsRef::as_ref);
    // Global middleware (e.g. an allow-list) must not silently swallow failure records; only typed DeadLetter middleware applies.
    if let Err(err) = run_middlewares(snapshot, slot, &event, event_name, true).await {
        // A panicking DeadLetter middleware is a bug that loses failure records: ERROR, not WARN.
        if matches!(err, EventBusError::MiddlewarePanicked { .. }) {
            error!(reason = %err, "dead_letter.dropped");
        } else {
            warn!(reason = %err, "dead_letter.dropped");
        }
        return;
    }

    let Some(slot) = slot.filter(|slot| !slot.listeners.is_empty()) else {
        debug!("dead_letter.no_listener");
        return;
    };
    // Dead-letter listener failures are already logged; never propagate or recurse, and keep going.
    for listener in slot.listeners.iter() {
        // Async dead-letter listeners are rejected at subscribe time.
        if let ListenerKind::Sync(handler) = &listener.kind
            && let Err(failure) = run_sync_listener(listener, handler, &event, event_name).await
        {
            report_failure(&failure, false);
        }
    }
}

async fn execute_async_listener(
    handler: ErasedAsyncHandlerFn,
    event: EventType,
    event_name: &'static str,
    listener: &ListenerEntry,
    bus_timeout: Option<Duration>,
) -> Result<(), ListenerFailure> {
    let handler_timeout = listener.subscription_policy.timeout.or(bus_timeout);
    let attempt = || {
        let attempt = AssertUnwindSafe(handler(Arc::clone(&event))).catch_unwind();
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
    run_with_retries(listener, &event, event_name, listener.subscription_policy.dead_letter, attempt).await
}

/// Returns `false` when the listener was not spawned because the bus is shutting down.
async fn spawn_async_listener(
    listener: &ListenerEntry,
    handler: &ErasedAsyncHandlerFn,
    event: EventType,
    event_name: &'static str,
    dispatch_ctx: &DispatchContext<'_>,
) -> bool {
    // Per-listener limit: never waits; a full listener drops the event (not a failure, no dead letter).
    let listener_permit = match listener.limit.as_ref().map(|limit| Arc::clone(limit).try_acquire_owned()) {
        Some(Err(_)) => {
            warn!(
                event = event_name,
                listener_id = listener.id.as_u64(),
                handler_name = listener.name,
                max_concurrent = listener.subscription_policy.max_concurrent,
                "handler.dropped"
            );
            #[cfg(feature = "metrics")]
            counter!("eventbus.handler.dropped", "event" => event_name, "handler" => listener.metrics_label.clone()).increment(1);
            return true;
        }
        Some(Ok(permit)) => Some(permit),
        None => None,
    };
    let bus = dispatch_ctx.bus.clone();
    // Backpressure: wait for a permit before spawning; the task holds it across all retries.
    // A publish awaited directly inside an async handler of this same bus already holds one of its permits, so
    // waiting here could deadlock once all permits are held by publishing handlers: defer the wait into the task.
    // Another bus's handler holds none of this bus's permits, so it waits like any publisher.
    // shortcut: the task-local is not inherited by tasks the handler spawns, so a handler that
    // spawns a task to publish and awaits it can still deadlock at the limit; documented on the builder,
    // made visible by the `publish.permit_wait` warning and bounded by `handler_timeout` / `shutdown_timeout`.
    let nested = IN_ASYNC_HANDLER.try_with(|id| *id == bus.id()).unwrap_or(false);
    let (permit, deferred_limit) = match &bus.inner.async_limit {
        Some(limit) if nested => (None, Some(Arc::clone(limit))),
        Some(limit) => match acquire_permit(Arc::clone(limit), event_name, listener, false).await {
            Ok(permit) => (Some(permit), None),
            // Closed by a timed-out shutdown.
            Err(_) => return false,
        },
        None => (None, None),
    };
    let handler = Arc::clone(handler);
    let listener = listener.clone();

    let task = IN_ASYNC_HANDLER.scope(bus.id(), async move {
        let _listener_permit = listener_permit;
        let _permit = match deferred_limit {
            Some(limit) => match acquire_permit(limit, event_name, &listener, true).await {
                Ok(permit) => Some(permit),
                Err(_) => return,
            },
            None => permit,
        };
        if let Err(failure) = execute_async_listener(handler, event, event_name, &listener, bus.inner.handler_timeout).await {
            finalize_listener_failure(&bus, failure).await;
        }
    });

    #[cfg(feature = "trace")]
    let task = task.instrument(dispatch_ctx.parent_span.clone());

    dispatch_ctx.bus.inner.tracker.spawn_tracked(task)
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
    run_middlewares(snapshot, slot, &event, event_name, false).await?;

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
                if !spawn_async_listener(listener, handler, Arc::clone(&event), event_name, dispatch_ctx).await {
                    return Err(EventBusError::Stopped);
                }
            }
            ListenerKind::Sync(handler) => {
                run_sync_listener(listener, handler, &event, event_name)
                    .await
                    .inspect_err(|failure| report_failure(failure, true))
                    .map_err(|f| EventBusError::HandlerFailed {
                        event_name: f.event_name,
                        subscription_id: f.subscription_id,
                        handler_name: f.handler_name,
                        attempts: f.attempts,
                        error: f.error,
                    })?;
            }
        }
    }
    Ok(())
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
            event_name: failure.event_name,
            subscription_id: failure.subscription_id,
            attempts: failure.attempts,
            error: failure.error,
            event: failure.event,
            failed_at: std::time::SystemTime::now(),
            handler_name: failure.handler_name,
            permanent: failure.permanent,
        })
    } else {
        None
    }
}
