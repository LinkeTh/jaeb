use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::sync::{AtomicBool, AtomicUsize, Notify, Ordering};

pub(crate) struct AsyncTaskTracker {
    in_flight: AtomicUsize,
    rejecting_new_tasks: AtomicBool,
    /// Flipped to `true` once on shutdown timeout; every tracked task stops at its next await point.
    cancel: watch::Sender<bool>,
    notify: Notify,
}

/// Decrements `in_flight` when a tracked task finishes, is cancelled, or panics.
struct InFlightGuard(Arc<AsyncTaskTracker>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.notify.notify_waiters();
        }
    }
}

impl AsyncTaskTracker {
    pub(crate) fn new() -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            rejecting_new_tasks: AtomicBool::new(false),
            cancel: watch::Sender::new(false),
            notify: Notify::new(),
        }
    }

    pub(crate) fn spawn_tracked<F>(self: &Arc<Self>, fut: F) -> bool
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Some(guard) = self.track() else { return false };
        // `wait_for` checks the current value first, so a task spawned after cancellation stops immediately.
        let mut cancel = self.cancel.subscribe();
        tokio::spawn(async move {
            let _guard = guard;
            tokio::select! {
                biased;
                _ = cancel.wait_for(|&cancelled| cancelled) => {}
                () = fut => {}
            }
        });
        true
    }

    /// Count a new task as in flight, unless shutdown timed out; the guard releases it.
    fn track(self: &Arc<Self>) -> Option<InFlightGuard> {
        if self.rejecting_new_tasks.load(Ordering::Acquire) {
            return None;
        }
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        Some(InFlightGuard(Arc::clone(self)))
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// `true` once a shutdown timed out (tasks were or will be aborted).
    pub(crate) fn is_rejecting_new_tasks(&self) -> bool {
        self.rejecting_new_tasks.load(Ordering::Acquire)
    }

    pub(crate) fn reject_new_tasks(&self) {
        self.rejecting_new_tasks.store(true, Ordering::Release);
    }

    /// Wait until no tracked task is running.
    pub(crate) async fn wait_idle(&self) {
        loop {
            let notified = self.notify.notified();
            if self.in_flight() == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) async fn shutdown(&self, timeout: Option<Duration>) -> bool {
        if self.in_flight() == 0 {
            return false;
        }

        let wait = self.wait_idle();
        let Some(timeout) = timeout else {
            wait.await;
            return false;
        };
        if tokio::time::timeout(timeout, wait).await.is_ok() {
            return false;
        }
        self.reject_new_tasks();
        self.cancel.send_replace(true);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::AsyncTaskTracker;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Barrier;

    #[tokio::test]
    async fn tracker_drains_fast_tasks() {
        let tracker = Arc::new(AsyncTaskTracker::new());
        let barrier = Arc::new(Barrier::new(2));

        tracker.spawn_tracked({
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
            }
        });

        barrier.wait().await;
        let timed_out = tracker.shutdown(Some(Duration::from_secs(1))).await;
        assert!(!timed_out, "tracker shutdown should complete without timeout");
        assert_eq!(tracker.in_flight(), 0, "in_flight should be 0 after completion");
    }

    #[tokio::test]
    async fn tracker_cancels_long_running_tasks_on_timeout() {
        let tracker = Arc::new(AsyncTaskTracker::new());
        assert!(tracker.spawn_tracked(std::future::pending()));

        let timed_out = tracker.shutdown(Some(Duration::from_millis(20))).await;
        assert!(timed_out, "shutdown should report timeout");
        assert!(!tracker.spawn_tracked(async {}), "no task may be spawned after timeout");

        tokio::time::timeout(Duration::from_secs(1), tracker.shutdown(None))
            .await
            .expect("cancelled task should release in_flight");
        assert_eq!(tracker.in_flight(), 0, "in_flight should return to 0 after cancellation");
    }
}

#[cfg(all(test, jaeb_loom))]
mod loom_tests;
