//! Loom models of the `ScheduledPublish` state machine (pending -> fired | cancelled) and its pending counter:
//! whoever wins the transition (fire, `cancel()` or the task's guard) decrements the counter, exactly once.
//! Run: `RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests` (see `crate::sync`).

use std::sync::Arc;

use futures_util::FutureExt;
use loom::thread;

use crate::sync::{AtomicU8, Notify, Ordering};

use super::super::EventBus;
use super::{FIRED, PENDING, PendingGuard, ScheduledPublish, State};

/// What `publish_after` sets up before spawning its task.
fn schedule(bus: &EventBus) -> (ScheduledPublish, PendingGuard) {
    let state = Arc::new(State {
        status: AtomicU8::new(PENDING),
        cancel: Notify::new(),
        inner: Arc::downgrade(&bus.inner),
        #[cfg(feature = "metrics")]
        event_name: "Ping",
    });
    bus.inner.scheduled_pending.fetch_add(1, Ordering::AcqRel);
    let pending = PendingGuard { state: Arc::clone(&state) };
    (ScheduledPublish { state }, pending)
}

/// Timer firing vs `cancel()` vs a stats reader: exactly one outcome wins, the counter returns to zero
/// and never reads zero while the handle still reports pending.
#[test]
fn fire_races_cancel() {
    loom::model(|| {
        let bus = EventBus::builder().shutdown_timeout_unbounded().build().expect("bus builds");
        let (handle, pending) = schedule(&bus);
        let handle = Arc::new(handle);

        // The task's tail after the timer: fire unless cancelled; `pending` drops either way.
        let task = thread::spawn({
            let state = Arc::clone(&handle.state);
            move || {
                let fired = state.finish(FIRED);
                drop(pending);
                fired
            }
        });
        let reader = thread::spawn({
            let bus = bus.clone();
            let handle = Arc::clone(&handle);
            move || {
                let count = bus.inner.scheduled_pending.load(Ordering::Acquire);
                assert!(count > 0 || !handle.is_pending(), "stats say 0 pending while the handle is pending");
            }
        });
        let cancelled = handle.cancel();
        if cancelled {
            // The task can no longer decrement (it lost the transition): `cancel()` already did.
            assert_eq!(bus.inner.scheduled_pending.load(Ordering::Acquire), 0, "cancel() decremented at once");
        }

        let fired = task.join().expect("thread");
        reader.join().expect("thread");
        assert!(
            fired ^ cancelled,
            "exactly one of fire/cancel wins (fired {fired}, cancelled {cancelled})"
        );
        assert!(!handle.is_pending());
        assert_eq!(bus.inner.scheduled_pending.load(Ordering::Acquire), 0, "pending counter back to zero");
        if cancelled {
            assert!(
                handle.state.cancel.notified().now_or_never().is_some(),
                "cancel left a permit for the task"
            );
        }
    });
}

/// Shutdown/abort (the guard drops without firing) vs `cancel()` and a stats reader: at most one `cancel()`
/// reports success, and the counter never reads zero while the handle still reports pending.
#[test]
fn guard_drop_races_cancel() {
    loom::model(|| {
        let bus = EventBus::builder().shutdown_timeout_unbounded().build().expect("bus builds");
        let (handle, pending) = schedule(&bus);
        let task = thread::spawn(move || drop(pending));
        let count = bus.inner.scheduled_pending.load(Ordering::Acquire);
        assert!(count > 0 || !handle.is_pending(), "stats say 0 pending while the handle is pending");
        let first = handle.cancel();
        if first {
            assert_eq!(bus.inner.scheduled_pending.load(Ordering::Acquire), 0, "cancel() decremented at once");
        }
        task.join().expect("thread");
        assert!(!handle.cancel(), "second cancel never succeeds");
        assert!(!handle.is_pending(), "ended (by cancel: {first})");
        assert_eq!(bus.inner.scheduled_pending.load(Ordering::Acquire), 0, "pending counter back to zero");
    });
}
