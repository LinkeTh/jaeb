//! Loom models of `AsyncTaskTracker`'s in-flight counter, idle notification and reject flag.
//! Run: `RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests` (see `crate::sync`).
//! The tokio parts (`spawn`, the cancel `watch`) are not modeled; `track()` is the accounting `spawn_tracked` uses.

use std::sync::Arc;

use futures_util::FutureExt;
use loom::thread;

use super::AsyncTaskTracker;

/// `wait_idle`'s check (register `notified`, then read the count) never misses the last task finishing.
#[test]
fn wait_idle_never_misses_last_task() {
    loom::model(|| {
        let tracker = Arc::new(AsyncTaskTracker::new());
        let first = tracker.track().expect("accepting");
        let second = tracker.track().expect("accepting");
        let t1 = thread::spawn(move || drop(first));
        let t2 = thread::spawn(move || drop(second));

        let notified = tracker.notify.notified();
        let idle = tracker.in_flight() == 0;

        t1.join().expect("thread");
        t2.join().expect("thread");
        assert!(idle || notified.now_or_never().is_some(), "waiter saw work in flight but was never woken");
        assert_eq!(tracker.in_flight(), 0, "counter back to zero");
    });
}

/// Tasks starting while a timed-out shutdown flips the reject flag: the counter never drifts, and once the
/// flag is visible no task is accepted.
#[test]
fn track_races_reject() {
    loom::model(|| {
        let tracker = Arc::new(AsyncTaskTracker::new());
        let spawner = thread::spawn({
            let tracker = Arc::clone(&tracker);
            move || tracker.track().is_some()
        });
        tracker.reject_new_tasks();
        assert!(tracker.track().is_none(), "rejecting tracker accepted a task");
        spawner.join().expect("thread");
        assert_eq!(tracker.in_flight(), 0, "counter back to zero");
    });
}
