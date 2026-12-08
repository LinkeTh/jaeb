use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult, SyncEventHandler};
use tokio::sync::Notify;

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct OrderPlaced;

#[derive(Clone, Debug)]
struct SendReceipt;

// ── Handlers ─────────────────────────────────────────────────────────

/// Sync listener that publishes a follow-up event.
struct PublishFollowUp;

impl SyncEventHandler<OrderPlaced> for PublishFollowUp {
    fn handle(&self, _event: &OrderPlaced, bus: &EventBus) -> HandlerResult {
        bus.publish_detached(SendReceipt)?;
        Ok(())
    }
}

struct AsyncReceipt {
    count: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl EventHandler<SendReceipt> for AsyncReceipt {
    async fn handle(&self, _event: &SendReceipt, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.count.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_one();
        Ok(())
    }
}

struct SyncReceipt {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<SendReceipt> for SyncReceipt {
    fn handle(&self, _event: &SendReceipt, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FailingReceipt {
    calls: Arc<AtomicUsize>,
}

impl SyncEventHandler<SendReceipt> for FailingReceipt {
    fn handle(&self, _event: &SendReceipt, _bus: &EventBus) -> HandlerResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("receipt service down".into())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn sync_listener_publishes_follow_up_via_publish_detached() {
    let bus = EventBus::builder().build().expect("valid config");
    let async_count = Arc::new(AtomicUsize::new(0));
    let sync_count = Arc::new(AtomicUsize::new(0));
    let notify = Arc::new(Notify::new());

    let _a = bus.subscribe(PublishFollowUp).expect("subscribe follow-up publisher");
    let _b = bus
        .subscribe(AsyncReceipt {
            count: Arc::clone(&async_count),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe async receipt");
    let _c = bus
        .subscribe(SyncReceipt {
            count: Arc::clone(&sync_count),
        })
        .expect("subscribe sync receipt");

    bus.publish(OrderPlaced).await.expect("publish OrderPlaced");

    tokio::time::timeout(Duration::from_secs(2), notify.notified())
        .await
        .expect("async follow-up listener should run");
    assert_eq!(async_count.load(Ordering::SeqCst), 1);
    assert_eq!(sync_count.load(Ordering::SeqCst), 1);

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn publish_detached_accepted_before_shutdown_is_delivered() {
    let bus = EventBus::builder().build().expect("valid config");
    let async_count = Arc::new(AtomicUsize::new(0));
    let sync_count = Arc::new(AtomicUsize::new(0));

    let _a = bus
        .subscribe(AsyncReceipt {
            count: Arc::clone(&async_count),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe async receipt");
    let _b = bus
        .subscribe(SyncReceipt {
            count: Arc::clone(&sync_count),
        })
        .expect("subscribe sync receipt");

    // On the current-thread test runtime the detached task cannot start before shutdown closes ingress.
    bus.publish_detached(SendReceipt).expect("publish_detached before shutdown");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(sync_count.load(Ordering::SeqCst), 1, "sync listener must run before shutdown returns");
    assert_eq!(
        async_count.load(Ordering::SeqCst),
        1,
        "async listener must finish before shutdown returns"
    );
}

#[derive(Clone, Debug)]
struct Hop(u32);

/// Sync listener that keeps publishing the next hop detached, as a chain of follow-ups.
struct ChainHop {
    seen: Arc<AtomicUsize>,
}

impl SyncEventHandler<Hop> for ChainHop {
    fn handle(&self, event: &Hop, bus: &EventBus) -> HandlerResult {
        self.seen.fetch_add(1, Ordering::SeqCst);
        if event.0 < 3 {
            bus.publish_detached(Hop(event.0 + 1))?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn detached_follow_up_chain_from_sync_listeners_is_delivered_during_shutdown() {
    let bus = EventBus::builder().build().expect("valid config");
    let seen = Arc::new(AtomicUsize::new(0));
    let _a = bus.subscribe(ChainHop { seen: Arc::clone(&seen) }).expect("subscribe chain hop");

    // Hop(0) runs inline; Hop(1..=3) are detached hops that start only after shutdown closed ingress.
    bus.publish(Hop(0)).await.expect("publish first hop");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(seen.load(Ordering::SeqCst), 4, "every hop of an accepted dispatch must be delivered");
}

#[tokio::test]
async fn publish_detached_after_shutdown_returns_stopped() {
    let bus = EventBus::builder().build().expect("valid config");
    bus.shutdown().await.expect("shutdown");

    assert!(matches!(bus.publish_detached(SendReceipt), Err(EventBusError::Stopped)));
}

#[tokio::test]
async fn failing_detached_follow_up_is_logged_not_propagated() {
    let bus = EventBus::builder().build().expect("valid config");
    let calls = Arc::new(AtomicUsize::new(0));

    let _a = bus.subscribe(PublishFollowUp).expect("subscribe follow-up publisher");
    let _b = bus
        .subscribe(FailingReceipt { calls: Arc::clone(&calls) })
        .expect("subscribe failing receipt");

    bus.publish(OrderPlaced)
        .await
        .expect("follow-up failure must not reach the original publisher");
    bus.shutdown().await.expect("shutdown waits for the detached publish and succeeds");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
