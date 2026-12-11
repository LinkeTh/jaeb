//! Delayed publishing: `publish_after` and `ScheduledPublish`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventBusError, HandlerResult, SyncEventHandler};

#[derive(Clone)]
struct Tick;

struct Count(Arc<AtomicUsize>);

impl SyncEventHandler<Tick> for Count {
    fn handle(&self, _event: &Tick, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn bus_with_counter() -> (EventBus, Arc<AtomicUsize>) {
    let bus = EventBus::builder().build().expect("build bus");
    let count = Arc::new(AtomicUsize::new(0));
    let _ = bus.subscribe(Count(Arc::clone(&count))).expect("subscribe");
    (bus, count)
}

#[tokio::test(start_paused = true)]
async fn fires_after_the_delay_and_not_before() {
    let (bus, count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    assert_eq!(bus.stats().scheduled_pending, 1);

    tokio::time::sleep(Duration::from_secs(9)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0, "not before the delay");
    assert!(scheduled.is_pending());

    tokio::time::sleep(Duration::from_secs(2)).await;
    bus.wait_idle().await;
    assert_eq!(count.load(Ordering::SeqCst), 1, "delivered after the delay");
    assert!(!scheduled.is_pending());
    assert!(!scheduled.cancel(), "already fired");
    assert_eq!(bus.stats().scheduled_pending, 0);
}

#[tokio::test(start_paused = true)]
async fn publish_after_fires_at_an_instant() {
    let (bus, count) = bus_with_counter();
    let at = tokio::time::Instant::now() + Duration::from_secs(5);
    let _scheduled = bus
        .publish_after(at.saturating_duration_since(tokio::time::Instant::now()), Tick)
        .expect("schedule");

    tokio::time::sleep_until(at - Duration::from_millis(1)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_millis(2)).await;
    bus.wait_idle().await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_before_firing_prevents_the_publish() {
    let (bus, count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    assert!(scheduled.cancel(), "was pending");
    assert!(!scheduled.is_pending());
    assert!(!scheduled.cancel(), "second cancel is a no-op");

    tokio::time::sleep(Duration::from_secs(20)).await;
    bus.wait_idle().await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(bus.stats().scheduled_pending, 0, "the pending count is released on cancel");
}

#[tokio::test(start_paused = true)]
async fn dropping_the_handle_does_not_cancel() {
    let (bus, count) = bus_with_counter();
    drop(bus.publish_after(Duration::from_secs(1), Tick).expect("schedule"));

    tokio::time::sleep(Duration::from_secs(2)).await;
    bus.wait_idle().await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn wait_idle_and_shutdown_do_not_wait_for_a_pending_delay() {
    let (bus, count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(3600), Tick).expect("schedule");
    let start = tokio::time::Instant::now();

    bus.wait_idle().await;
    assert_eq!(bus.stats().in_flight_async + bus.stats().dispatches_in_flight, 0, "not in flight");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(start.elapsed(), Duration::ZERO, "nothing waited for the delay");

    tokio::time::sleep(Duration::from_secs(7200)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0, "cancelled by shutdown");
    assert!(!scheduled.is_pending());
    assert!(!scheduled.cancel(), "already cancelled by shutdown");
    assert_eq!(bus.stats().scheduled_pending, 0);
}

#[tokio::test(start_paused = true)]
async fn publish_after_on_a_stopped_bus_is_rejected() {
    let (bus, _count) = bus_with_counter();
    bus.shutdown().await.expect("shutdown");
    assert!(matches!(bus.publish_after(Duration::from_secs(1), Tick), Err(EventBusError::Stopped)));
    assert!(matches!(bus.publish_after(Duration::ZERO, Tick), Err(EventBusError::Stopped)));
}

#[tokio::test(start_paused = true)]
async fn reference_event_types_are_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    static TICK: Tick = Tick;
    assert!(matches!(
        bus.publish_after(Duration::from_secs(1), &TICK),
        Err(EventBusError::UnsupportedEventType { .. })
    ));
    assert_eq!(bus.stats().scheduled_pending, 0);
}

#[tokio::test(start_paused = true)]
async fn dropping_every_bus_handle_ends_the_task() {
    let (bus, count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    drop(bus);

    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!scheduled.is_pending(), "the task ended with the bus");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

/// Ordering rule: once shutdown has started, a pending event is not delivered, even if its time already came.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn expired_delay_is_not_delivered_once_shutdown_started() {
    let (bus, count) = bus_with_counter();
    // Due at once, but its task has not run yet (current_thread, no yield before shutdown).
    let scheduled = bus.publish_after(Duration::ZERO, Tick).expect("schedule");
    bus.shutdown().await.expect("shutdown");

    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(!scheduled.is_pending());
}

#[tokio::test(start_paused = true)]
async fn cancel_releases_the_pending_count_at_once() {
    let (bus, _count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    assert_eq!(bus.stats().scheduled_pending, 1);
    assert!(scheduled.cancel(), "was pending");
    // No yield: the background task has not run, so only `cancel()` itself can have decremented.
    assert_eq!(bus.stats().scheduled_pending, 0, "not counted once cancel() returned true");

    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(bus.stats().scheduled_pending, 0, "the task does not decrement a second time");
}

#[tokio::test(start_paused = true)]
async fn not_pending_right_after_shutdown_returns() {
    let (bus, count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    bus.shutdown().await.expect("shutdown");
    assert!(!scheduled.is_pending(), "shutdown cancelled it, even before its task woke up");
    assert!(!scheduled.cancel(), "already cancelled by shutdown");

    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(bus.stats().scheduled_pending, 0);
}

#[tokio::test(start_paused = true)]
async fn not_pending_once_the_bus_is_dropped() {
    let (bus, _count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(10), Tick).expect("schedule");
    drop(bus);
    assert!(!scheduled.is_pending());
    assert!(!scheduled.cancel(), "dropping the bus cancelled it");
}

#[tokio::test]
async fn stats_report_no_pending_right_after_shutdown() {
    let (bus, _count) = bus_with_counter();
    let scheduled = bus.publish_after(Duration::from_secs(60), Tick).expect("schedule");
    tokio::task::yield_now().await;
    assert_eq!(bus.stats().scheduled_pending, 1);
    bus.shutdown().await.expect("shutdown");
    // No yield: the cancelled task has not run yet.
    assert!(!scheduled.is_pending());
    assert_eq!(bus.stats().scheduled_pending, 0, "shutdown cancels every pending scheduled publish");
}
