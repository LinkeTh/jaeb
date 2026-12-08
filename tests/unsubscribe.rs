use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, HandlerResult, SyncEventHandler};

// ── Event / handler types ────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Tick;

struct Counter {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<Tick> for Counter {
    fn handle(&self, _event: &Tick, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn unsubscribe_stops_delivery() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let sub = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe");

    bus.publish(Tick).await.expect("publish");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    sub.unsubscribe().expect("unsubscribe");

    bus.publish(Tick).await.expect("publish after unsubscribe");
    assert_eq!(count.load(Ordering::SeqCst), 1); // unchanged

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn unsubscribe_by_id_stops_delivery() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let sub = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe");
    let id = sub.id();

    bus.publish(Tick).await.expect("publish");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    // Use the bus-level unsubscribe with the raw id.
    let removed = bus.unsubscribe(id).expect("unsubscribe by id");
    assert!(removed);

    bus.publish(Tick).await.expect("publish after unsubscribe");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn unsubscribe_unknown_id_returns_false() {
    let bus = EventBus::builder().build().expect("valid config");

    // Subscribe and immediately unsubscribe to obtain a valid-but-removed id.
    let sub = bus
        .subscribe(Counter {
            count: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe");
    let id = sub.id();
    sub.unsubscribe().expect("first unsubscribe");

    // Now `id` is no longer tracked by the runtime state — should return Ok(false).
    let removed = bus.unsubscribe(id).expect("second unsubscribe");
    assert!(!removed);

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn double_unsubscribe_returns_false_second_time() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let sub = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe");
    let id = sub.id();

    let first = sub.unsubscribe().expect("first unsubscribe");
    assert!(first);

    let second = bus.unsubscribe(id).expect("second unsubscribe");
    assert!(!second);

    bus.shutdown().await.expect("shutdown");
}

/// Concurrent publish and unsubscribe should not panic or deadlock.
///
/// This test exercises the race between publish (which snapshots the
/// listener list) and unsubscribe (which mutates it). The bus uses
/// copy-on-write (`Arc<Vec<Listener>>`) so both operations are safe.
#[tokio::test]
async fn concurrent_publish_and_unsubscribe_is_safe() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    // Register several listeners.
    let mut subs = Vec::new();
    for _ in 0..10 {
        let sub = bus.subscribe(Counter { count: Arc::clone(&count) }).expect("subscribe");
        subs.push(sub);
    }

    let mut tasks = tokio::task::JoinSet::new();

    // Spawn concurrent publishers.
    let bus_pub = bus.clone();
    tasks.spawn(async move {
        for _ in 0..100 {
            let _ = bus_pub.publish(Tick).await;
            tokio::task::yield_now().await;
        }
    });

    // Concurrently unsubscribe half the listeners.
    let bus_unsub = bus.clone();
    tasks.spawn(async move {
        for sub in subs.drain(..5) {
            let _ = bus_unsub.unsubscribe(sub.id());
            tokio::task::yield_now().await;
        }
    });

    // All tasks should complete promptly and without panic.
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(result) = tasks.join_next().await {
            result.expect("concurrent task should not panic");
        }
    })
    .await
    .expect("concurrent publish/unsubscribe timed out");

    // Bus remains operational after the race.
    bus.publish(Tick).await.expect("publish after race should succeed");
    assert!(bus.is_running(), "bus should remain healthy after race");

    // The counter should have been incremented some number of times — we
    // don't assert an exact count because the ordering is non-deterministic.
    assert!(count.load(Ordering::SeqCst) > 0, "at least some events should have been delivered");

    bus.shutdown().await.expect("shutdown");
}

// ── Listener and middleware ids are separate sequences ──────────────────────

#[tokio::test]
async fn listener_and_middleware_ids_are_numbered_separately() {
    let bus = EventBus::builder().build().expect("valid config");
    let mw1 = bus
        .add_sync_middleware(|_: &'static str, _: &(dyn std::any::Any + Send + Sync)| jaeb::MiddlewareDecision::Continue)
        .expect("add middleware");
    let mw2 = bus
        .add_sync_middleware(|_: &'static str, _: &(dyn std::any::Any + Send + Sync)| jaeb::MiddlewareDecision::Continue)
        .expect("add middleware");
    let listener = bus.subscribe(|_: &Tick, _: &EventBus| -> HandlerResult { Ok(()) }).expect("subscribe");

    assert_eq!(listener.id().to_string(), "listener #1", "middleware must not consume listener numbers");
    assert!(!listener.id().is_middleware());
    assert_eq!(mw1.id().to_string(), "middleware #1");
    assert_eq!(mw2.id().to_string(), "middleware #2");
    assert!(mw1.id().is_middleware());
    assert_eq!(mw1.id().as_u64(), listener.id().as_u64(), "same number, different kind");
    assert_ne!(mw1.id(), listener.id());

    // Removing middleware #1 must leave listener #1 registered, and vice versa.
    assert!(bus.unsubscribe(mw1.id()).expect("unsubscribe middleware"));
    let stats = bus.stats();
    assert_eq!(stats.global_middlewares, 1);
    assert_eq!(stats.listeners_for::<Tick>().len(), 1);

    assert!(bus.unsubscribe(listener.id()).expect("unsubscribe listener"));
    let stats = bus.stats();
    assert_eq!(stats.global_middlewares, 1);
    assert!(stats.listeners_for::<Tick>().is_empty());
    assert!(!bus.unsubscribe(mw1.id()).expect("second unsubscribe"), "already removed");
    bus.shutdown().await.expect("shutdown");
}
