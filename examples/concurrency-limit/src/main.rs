//! Concurrency limits.
//!
//! 1. `max_concurrent_async(n)` (builder) caps async handler execution across the whole bus: `publish` waits
//!    for a permit (backpressure), nothing is dropped.
//! 2. `SubscriptionPolicy::with_max_concurrent(n)` caps one async listener. With the default `WhenFull::Wait`
//!    `publish` waits for a free slot; slots are FIFO, so with `n = 1` events run one at a time in publish order.
//! 3. `.with_when_full(WhenFull::Drop)` drops events that arrive while the listener is full instead
//!    (`publish` returns `Ok`, no dead letter, a `handler.dropped` warning).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jaeb::{EventBus, EventHandler, HandlerResult, SubscriptionPolicy, WhenFull};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Work {
    id: u32,
}

// ── Handlers ────────────────────────────────────────────────────────────

struct TrackedHandler {
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl EventHandler<Work> for TrackedHandler {
    async fn handle(&self, event: &Work, _bus: &EventBus) -> HandlerResult {
        let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        // Update peak concurrency.
        self.peak.fetch_max(current, Ordering::SeqCst);

        tokio::time::sleep(Duration::from_millis(100)).await;
        println!("processed work {}", event.id);

        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Records the order in which events are processed.
struct Sequencer {
    processed: Arc<Mutex<Vec<u32>>>,
}

impl EventHandler<Work> for Sequencer {
    async fn handle(&self, event: &Work, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(30)).await;
        self.processed.lock().expect("lock").push(event.id);
        Ok(())
    }
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    bus_wide_limit().await;
    per_listener_wait().await;
    per_listener_drop().await;
}

/// 1. Bus-wide limit: at most 2 async handlers run at once.
async fn bus_wide_limit() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let bus = EventBus::builder().max_concurrent_async(2).build().expect("valid config");

    let _ = bus
        .subscribe::<Work, _, _>(TrackedHandler {
            in_flight: Arc::clone(&in_flight),
            peak: Arc::clone(&peak),
        })
        .expect("subscribe failed");

    // Publish 8 events rapidly.
    for id in 1..=8 {
        bus.publish(Work { id }).await.expect("publish failed");
    }

    bus.shutdown().await.expect("shutdown failed");

    let observed_peak = peak.load(Ordering::SeqCst);
    println!("bus-wide: peak concurrency {observed_peak} (limit was 2)");
    assert!(observed_peak <= 2, "concurrency cap violated");
}

/// 2. Per-listener limit, `WhenFull::Wait` (default): one at a time, in publish order.
async fn per_listener_wait() {
    let bus = EventBus::builder().build().expect("valid config");
    let processed = Arc::new(Mutex::new(Vec::new()));
    let policy = SubscriptionPolicy::default().with_max_concurrent(1);
    bus.subscribe_with_policy(
        Sequencer {
            processed: Arc::clone(&processed),
        },
        policy,
    )
    .expect("subscribe failed");

    for id in 1..=5 {
        // Waits while the listener's single slot is taken.
        bus.publish(Work { id }).await.expect("publish failed");
    }
    bus.shutdown().await.expect("shutdown failed");

    let processed = processed.lock().expect("lock").clone();
    println!("wait: processed {processed:?}");
    assert_eq!(processed, [1, 2, 3, 4, 5], "serialized in publish order");
}

/// 3. Per-listener limit, `WhenFull::Drop`: events arriving while it is busy are dropped.
async fn per_listener_drop() {
    let bus = EventBus::builder().build().expect("valid config");
    let processed = Arc::new(Mutex::new(Vec::new()));
    let policy = SubscriptionPolicy::default().with_max_concurrent(1).with_when_full(WhenFull::Drop);
    bus.subscribe_with_policy(
        Sequencer {
            processed: Arc::clone(&processed),
        },
        policy,
    )
    .expect("subscribe failed");

    for id in 1..=5 {
        // Returns `Ok` at once; events 2..=5 arrive while event 1 is still running and are dropped.
        bus.publish(Work { id }).await.expect("publish failed");
    }
    bus.shutdown().await.expect("shutdown failed");

    let processed = processed.lock().expect("lock").clone();
    println!("drop: processed {processed:?} (the rest were dropped)");
    assert_eq!(processed, [1]);
}
