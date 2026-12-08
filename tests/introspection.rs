use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventHandler, HandlerResult, SyncEventHandler};

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct EventA;

#[derive(Clone, Debug)]
struct EventB;

// ── Handlers ─────────────────────────────────────────────────────────

struct SyncHandlerA;
impl SyncEventHandler<EventA> for SyncHandlerA {
    fn handle(&self, _event: &EventA, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
    fn name(&self) -> Option<&'static str> {
        Some("handler-a")
    }
}

struct SyncHandlerB;
impl SyncEventHandler<EventB> for SyncHandlerB {
    fn handle(&self, _event: &EventB, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

struct SlowAsyncHandler {
    started: Arc<AtomicBool>,
}
impl EventHandler<EventA> for SlowAsyncHandler {
    async fn handle(&self, _event: &EventA, _bus: &EventBus) -> HandlerResult {
        self.started.store(true, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(10)).await;
        Ok(())
    }
    fn name(&self) -> Option<&'static str> {
        Some("slow-async")
    }
}

struct BlockingAsyncHandler {
    starts: Arc<AtomicUsize>,
    release: Arc<tokio::sync::Notify>,
}

impl EventHandler<EventA> for BlockingAsyncHandler {
    async fn handle(&self, _event: &EventA, _bus: &EventBus) -> HandlerResult {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.release.notified().await;
        Ok(())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn stats_empty_bus() {
    let bus = EventBus::builder().build().expect("valid config");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions, 0);
    assert!(stats.registered_event_types.is_empty());
    assert!(stats.subscriptions_by_event.is_empty());
    assert_eq!(stats.dispatches_in_flight, 0);
    assert_eq!(stats.in_flight_async, 0);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_after_subscriptions() {
    let bus = EventBus::builder().build().expect("valid config");

    let _sub_a = bus.subscribe(SyncHandlerA).expect("subscribe a");
    let _sub_b = bus.subscribe(SyncHandlerB).expect("subscribe b");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions, 2);
    assert_eq!(stats.registered_event_types.len(), 2);

    // EventA should have 1 listener named "handler-a"
    let event_a_name = stats
        .registered_event_types
        .iter()
        .find(|n| n.contains("EventA"))
        .expect("EventA should be registered");
    let a_listeners = &stats.subscriptions_by_event[event_a_name];
    assert_eq!(a_listeners.len(), 1);
    assert_eq!(a_listeners[0].name, Some("handler-a"));

    // EventB's listener has no name(), so it is named after its type
    let event_b_name = stats
        .registered_event_types
        .iter()
        .find(|n| n.contains("EventB"))
        .expect("EventB should be registered");
    let b_listeners = &stats.subscriptions_by_event[event_b_name];
    assert_eq!(b_listeners.len(), 1);
    assert_eq!(b_listeners[0].name, Some("SyncHandlerB"));

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_in_flight_async() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(100))
        .build()
        .expect("valid config");
    let started = Arc::new(AtomicBool::new(false));

    let _sub = bus
        .subscribe(SlowAsyncHandler {
            started: Arc::clone(&started),
        })
        .expect("subscribe");

    bus.publish(EventA).await.expect("publish");

    // Wait for the async handler to start running.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("handler should have started");

    let stats = bus.stats();
    assert!(
        stats.in_flight_async >= 1,
        "expected at least 1 in-flight async task, got {}",
        stats.in_flight_async
    );

    // Shutdown with timeout — the slow handler will be aborted.
    let _ = bus.shutdown().await;
}

#[tokio::test]
async fn stats_still_work_after_shutdown() {
    let bus = EventBus::builder().build().expect("valid config");
    let _sub = bus.subscribe(SyncHandlerA).expect("subscribe a");

    bus.shutdown().await.expect("shutdown");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions, 1);
    assert_eq!(stats.listeners_for::<EventA>().len(), 1);
    assert!(stats.listeners_for::<EventB>().is_empty());
    assert_eq!(stats.in_flight_async, 0);
}

#[tokio::test]
async fn stats_in_flight_async_counts_per_listener_tasks() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(100))
        .build()
        .expect("valid config");

    let starts = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());

    for _ in 0..3 {
        let _sub = bus
            .subscribe(BlockingAsyncHandler {
                starts: Arc::clone(&starts),
                release: Arc::clone(&release),
            })
            .expect("subscribe");
    }

    bus.publish(EventA).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(2), async {
        while starts.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("all async listeners should start");

    let stats = bus.stats();
    assert!(
        stats.in_flight_async >= 3,
        "expected at least 3 in-flight async tasks for 3 listeners, got {}",
        stats.in_flight_async
    );

    for _ in 0..3 {
        release.notify_one();
    }

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_after_unsubscribe() {
    let bus = EventBus::builder().build().expect("valid config");

    let sub = bus.subscribe(SyncHandlerA).expect("subscribe");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions, 1);

    sub.unsubscribe().expect("unsubscribe");

    let stats = bus.stats();
    assert_eq!(stats.total_subscriptions, 0);
    // Event type should still be tracked but with empty listener list removed.
    // After removing the last listener for a type, the entry is cleaned up.
    assert!(stats.registered_event_types.is_empty());

    bus.shutdown().await.expect("shutdown");
}

struct PassAll;

impl jaeb::SyncMiddleware for PassAll {
    fn process(&self, _: &'static str, _: &(dyn std::any::Any + Send + Sync)) -> jaeb::MiddlewareDecision {
        jaeb::MiddlewareDecision::Continue
    }
}

impl jaeb::TypedSyncMiddleware<EventA> for PassAll {
    fn process(&self, _: &'static str, _: &EventA) -> jaeb::MiddlewareDecision {
        jaeb::MiddlewareDecision::Continue
    }
}

#[tokio::test]
async fn stats_report_middleware_counts() {
    let bus = EventBus::builder().build().expect("valid config");
    let _g = bus.add_sync_middleware(PassAll).expect("global middleware");
    let _t = bus.add_typed_sync_middleware::<EventA, _>(PassAll).expect("typed middleware");

    let stats = bus.stats();
    assert_eq!(stats.global_middlewares, 1);
    assert_eq!(stats.typed_middlewares.get(std::any::type_name::<EventA>()), Some(&1));
    assert_eq!(stats.typed_middlewares.get(std::any::type_name::<EventB>()), None);
}

#[tokio::test]
async fn stats_expose_policy_and_mode_in_dispatch_order() {
    let bus = EventBus::builder().build().expect("valid config");
    let async_policy = jaeb::SubscriptionPolicy::default()
        .with_order(5)
        .with_max_retries(2)
        .with_timeout(Duration::from_millis(250))
        .with_dead_letter(false);
    let _async = bus
        .subscribe_with_policy::<EventA, _, _>(|_: EventA, _: EventBus| async { Ok(()) }, async_policy)
        .expect("subscribe async");
    let _sync = bus
        .subscribe_with_policy(SyncHandlerA, jaeb::SubscriptionPolicy::default().with_order(-1))
        .expect("subscribe sync");

    let stats = bus.stats();
    let listeners = stats.listeners_for::<EventA>();
    assert_eq!(listeners.len(), 2);
    // Dispatch order: order -1 (sync) before order 5 (async), not registration order.
    assert!(!listeners[0].is_async);
    assert_eq!(listeners[0].policy.order, -1);
    assert!(listeners[1].is_async);
    assert_eq!(listeners[1].policy.order, 5);
    assert_eq!(listeners[1].policy.max_retries, 2);
    assert_eq!(listeners[1].policy.timeout, Some(Duration::from_millis(250)));
    assert!(!listeners[1].policy.dead_letter);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_maps_iterate_sorted_by_event_name() {
    let bus = EventBus::builder().build().expect("valid config");
    // Register B before A: the map must still iterate A, B.
    let _b = bus.subscribe(SyncHandlerB).expect("subscribe b");
    let _a = bus.subscribe(SyncHandlerA).expect("subscribe a");

    let keys: Vec<_> = bus.stats().subscriptions_by_event.keys().copied().collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted);
    assert_eq!(keys.len(), 2);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_report_the_effective_sync_policy_and_name() {
    let bus = EventBus::builder().build().expect("valid config");
    // timeout and dead_letter only apply to async listeners, so a sync listener reports them as off.
    let policy = jaeb::SubscriptionPolicy::default()
        .with_timeout(Duration::from_millis(50))
        .with_dead_letter(true);
    let _sub = bus.subscribe_with_policy(SyncHandlerA, policy).expect("subscribe");

    let stats = bus.stats();
    let info = &stats.listeners_for::<EventA>()[0];
    assert_eq!(info.policy.timeout, None);
    assert!(!info.policy.dead_letter);
    assert_eq!(info.name, Some("handler-a"));
    assert_eq!(info.policy.name, Some("handler-a"), "policy.name is the effective name from name()");
    bus.shutdown().await.expect("shutdown");
}
