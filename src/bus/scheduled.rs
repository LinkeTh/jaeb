use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::time::Instant;

use crate::error::EventBusError;
use crate::sync::{AtomicU8, Notify, Ordering};
use crate::types::Event;

use super::{EventBus, Inner};

const PENDING: u8 = 0;
const FIRED: u8 = 1;
const CANCELLED: u8 = 2;

struct State {
    status: AtomicU8,
    cancel: Notify,
    /// For `scheduled_pending` and the stopped check in `is_pending`; never keeps the bus alive.
    inner: Weak<Inner>,
    /// `eventbus.scheduled.cancelled` label.
    #[cfg(feature = "metrics")]
    event_name: &'static str,
}

impl State {
    /// Leave `PENDING` for `to`; `false` if the publish already fired or was cancelled.
    ///
    /// The winner of this transition (and only it) stops counting the publish as pending, so the count is
    /// already down when `cancel()` returns.
    fn finish(&self, to: u8) -> bool {
        if self.status.compare_exchange(PENDING, to, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        if let Some(inner) = self.inner.upgrade() {
            inner.scheduled_pending.fetch_sub(1, Ordering::AcqRel);
        }
        #[cfg(feature = "metrics")]
        {
            // Not tied to the bus: a gauge shared by every bus, so it moves by deltas.
            metrics::gauge!("eventbus.scheduled.pending").decrement(1.0);
            if to == CANCELLED {
                metrics::counter!("eventbus.scheduled.cancelled", "event" => self.event_name).increment(1);
            }
        }
        true
    }

    /// Shutdown has started or every bus handle is gone: a still-`PENDING` publish will never fire.
    fn bus_stopped(&self) -> bool {
        self.inner.upgrade().is_none_or(|inner| inner.is_stopped())
    }
}

/// Handle to an event scheduled with [`EventBus::publish_after`].
///
/// Dropping the handle does **not** cancel the publish: it detaches it. Keep the handle
/// to [`cancel`](Self::cancel) it.
pub struct ScheduledPublish {
    state: Arc<State>,
}

impl ScheduledPublish {
    /// Cancel the scheduled publish.
    ///
    /// Returns `true` if it was still pending and will now never be published, `false` if it
    /// already fired, was cancelled before, or was cancelled by [`shutdown`](EventBus::shutdown) (or by
    /// dropping the bus). On `true`, [`BusStats::scheduled_pending`](crate::BusStats::scheduled_pending)
    /// no longer counts it.
    pub fn cancel(&self) -> bool {
        // Checked first: shutdown already cancelled it even if its task has not woken up yet.
        let by_shutdown = self.state.bus_stopped();
        let cancelled = self.state.finish(CANCELLED);
        if cancelled {
            // `notify_one` stores a permit, so a task not yet waiting still sees it.
            self.state.cancel.notify_one();
        }
        cancelled && !by_shutdown
    }

    /// `true` until the publish fires, is cancelled, or is cancelled by shutdown or by dropping the bus
    /// (`false` as soon as `shutdown` has started, before the background task has noticed).
    pub fn is_pending(&self) -> bool {
        self.state.status.load(Ordering::Acquire) == PENDING && !self.state.bus_stopped()
    }
}

impl std::fmt::Debug for ScheduledPublish {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduledPublish").field("pending", &self.is_pending()).finish()
    }
}

/// Ends the scheduled publish as cancelled if its task ends without firing (shutdown, bus dropped, task aborted).
struct PendingGuard {
    state: Arc<State>,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        // A no-op if it already fired or `cancel()` won (each did its own pending decrement).
        self.state.finish(CANCELLED);
    }
}

impl EventBus {
    /// Publish `event` once `delay` has elapsed (at once for `Duration::ZERO`), from a background task.
    ///
    /// To publish at an [`Instant`](tokio::time::Instant) `at`, pass `at.saturating_duration_since(Instant::now())`.
    ///
    /// When the time comes the event is dispatched exactly like [`publish_detached`](Self::publish_detached):
    /// the caller sees no result, and a dispatch failure (middleware rejection, terminal sync listener failure)
    /// is logged as `publish_after.failed` (ERROR).
    ///
    /// Scheduled publishes are in-memory only, not durable:
    /// - While waiting they are not in-flight work: [`wait_idle`](Self::wait_idle) and the
    ///   [`shutdown`](Self::shutdown) drain do not wait for them, and they do not keep the bus alive.
    ///   [`BusStats::scheduled_pending`](crate::BusStats::scheduled_pending) counts them.
    /// - [`shutdown`](Self::shutdown) cancels every pending one (one WARN `publish_after.cancelled` with the
    ///   `count`); dropping every `EventBus` handle cancels them too.
    /// - Ordering with shutdown: an event is delivered only if its time came and its background task
    ///   accepted it (as `publish_detached` does) before shutdown started. From then on it is a normal
    ///   in-flight publish that the shutdown drain waits for. Once shutdown has started, a pending event is
    ///   never delivered, even if its time has already passed.
    ///
    /// Dropping the returned [`ScheduledPublish`] does not cancel the publish.
    ///
    /// # Panics
    ///
    /// Panics when called outside a Tokio runtime. The runtime must have the time driver
    /// enabled (`enable_time` / `enable_all`, the default of `#[tokio::main]`), or the background task panics.
    ///
    /// # Errors
    ///
    /// [`EventBusError::Stopped`] once [`shutdown`](Self::shutdown) has started (also from inside the bus's own
    /// listeners), [`EventBusError::UnsupportedEventType`] if `E` is a reference type or a wrapper.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use jaeb::{EventBus, SyncEventHandler, HandlerResult};
    ///
    /// struct Reminder;
    ///
    /// struct OnReminder;
    ///
    /// impl SyncEventHandler<Reminder> for OnReminder {
    ///     fn handle(&self, _event: &Reminder, _bus: &EventBus) -> HandlerResult {
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread", start_paused = true)]
    /// # async fn main() -> Result<(), jaeb::EventBusError> {
    /// let bus = EventBus::builder().build()?;
    /// let _sub = bus.subscribe(OnReminder)?;
    ///
    /// let scheduled = bus.publish_after(Duration::from_secs(60), Reminder)?;
    /// assert!(scheduled.is_pending());
    /// assert!(scheduled.cancel(), "cancelled before it fired");
    ///
    /// // Not cancelled, but shutdown cancels it: it is never delivered.
    /// let _detached = bus.publish_after(Duration::from_secs(60), Reminder)?;
    /// bus.shutdown().await
    /// # }
    /// ```
    pub fn publish_after<E: Event>(&self, delay: Duration, event: E) -> Result<ScheduledPublish, EventBusError> {
        // Saturates: a delay too large to represent never fires (in practice).
        let at = Instant::now()
            .checked_add(delay)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(86_400 * 365 * 30));
        // No exception for the bus's own work during the drain: a delayed event could never be delivered.
        if self.inner.is_stopped() {
            return Err(EventBusError::Stopped);
        }
        super::subscribe::reject_unsupported_event_type::<E>()?;

        let state = Arc::new(State {
            status: AtomicU8::new(PENDING),
            cancel: Notify::new(),
            inner: Arc::downgrade(&self.inner),
            #[cfg(feature = "metrics")]
            event_name: std::any::type_name::<E>(),
        });
        self.inner.scheduled_pending.fetch_add(1, Ordering::AcqRel);
        #[cfg(feature = "metrics")]
        metrics::gauge!("eventbus.scheduled.pending").increment(1.0);
        let pending = PendingGuard { state: Arc::clone(&state) };
        // Obtained now, so a shutdown that starts before the task first runs is still seen.
        let stopping = self.stopping();
        let weak = self.downgrade();
        let task_state = Arc::clone(&state);
        let task = async move {
            tokio::select! {
                // Shutdown wins a tie with the timer.
                biased;
                () = stopping => return,
                () = task_state.cancel.notified() => return,
                () = tokio::time::sleep_until(at) => {}
            }
            let Ok(bus) = weak.upgrade() else { return };
            // Closed means shutdown started: cancelled, not delivered.
            let Ok(dispatch) = bus.begin_owned_dispatch() else { return };
            if !task_state.finish(FIRED) {
                return; // cancelled concurrently
            }
            drop(pending);
            let tracker = Arc::clone(&bus.inner.tracker);
            let publish = async move {
                let _dispatch = dispatch;
                if let Err(err) = bus.dispatch_accepted(std::sync::Arc::new(event), None).await {
                    tracing::error!(event = std::any::type_name::<E>(), error = %err, "publish_after.failed");
                }
            };
            #[cfg(feature = "trace")]
            let publish = tracing::Instrument::instrument(publish, tracing::Span::current());
            // Rejected only after a timed-out shutdown; dropping the task releases the dispatch guard.
            let _ = tracker.spawn_tracked(publish);
        };

        #[cfg(feature = "trace")]
        let task = tracing::Instrument::instrument(task, tracing::Span::current());

        tokio::spawn(task);
        Ok(ScheduledPublish { state })
    }

    /// Called once when shutdown first closes the bus: every pending scheduled publish is cancelled.
    pub(super) fn log_cancelled_scheduled(&self) {
        let count = self.inner.scheduled_pending.load(Ordering::Acquire);
        if count > 0 {
            tracing::warn!(count, "publish_after.cancelled");
        }
    }
}

#[cfg(all(test, jaeb_loom))]
mod loom_tests;
