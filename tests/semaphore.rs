use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventHandler, HandlerResult};
use tokio::sync::oneshot;

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Ping;

#[derive(Clone, Debug)]
struct Pong;

// ── Handlers ─────────────────────────────────────────────────────────

struct SlowHandler {
    count: Arc<AtomicUsize>,
}

impl EventHandler<Ping> for SlowHandler {
    async fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct PeakHandler {
    current: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl EventHandler<Ping> for PeakHandler {
    async fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        let current = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.current.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

impl EventHandler<Pong> for PeakHandler {
    async fn handle(&self, _event: &Pong, _bus: &EventBus) -> HandlerResult {
        let current = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        self.current.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Hot;

#[derive(Clone, Debug)]
struct Cold;

struct HotBlocker {
    starts: Arc<AtomicUsize>,
    release_rxs: std::sync::Mutex<VecDeque<oneshot::Receiver<()>>>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl EventHandler<Hot> for HotBlocker {
    async fn handle(&self, _event: &Hot, _bus: &EventBus) -> HandlerResult {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let rx = self.release_rxs.lock().expect("lock release rx").pop_front().expect("release rx present");
        let _ = rx.await;
        self.order.lock().expect("lock order").push("hot");
        Ok(())
    }
}

struct ColdRecorder {
    starts: Arc<AtomicUsize>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl EventHandler<Cold> for ColdRecorder {
    async fn handle(&self, _event: &Cold, _bus: &EventBus) -> HandlerResult {
        self.order.lock().expect("lock order").push("cold");
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

/// When async concurrency is limited and shutdown aborts waiting tasks,
/// the semaphore path must not panic — it should gracefully skip
/// execution for tasks that cannot acquire a permit.
#[tokio::test]
async fn semaphore_limited_bus_shuts_down_cleanly() {
    let bus = EventBus::builder()
        .max_concurrent_async(1)
        .shutdown_timeout(Duration::from_millis(100))
        .build()
        .expect("valid config");

    let count = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(SlowHandler { count: Arc::clone(&count) }).expect("subscribe");

    // Publish several events — with concurrency limit of 1, most will be
    // queued behind the semaphore.
    for _ in 0..5 {
        bus.publish(Ping).await.expect("publish");
    }

    // Shutdown with a short timeout — this will abort tasks still waiting
    // for a semaphore permit. The important assertion is that no panic occurs.
    let _ = bus.shutdown().await;

    // At least the first handler should have run.
    assert!(count.load(Ordering::SeqCst) >= 1);
}

/// Verify that async handlers behind a semaphore execute correctly
/// under normal (non-shutdown) conditions.
#[tokio::test]
async fn semaphore_limited_handlers_execute_normally() {
    let bus = EventBus::builder().max_concurrent_async(2).build().expect("valid config");

    let count = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(SlowHandler { count: Arc::clone(&count) }).expect("subscribe");

    for _ in 0..4 {
        bus.publish(Ping).await.expect("publish");
    }

    // Shutdown drains in-flight async handlers deterministically.
    bus.shutdown().await.expect("shutdown");

    assert_eq!(count.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn global_async_limit_is_shared_across_event_types() {
    let bus = EventBus::builder().max_concurrent_async(2).build().expect("valid config");

    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe::<Ping, _, _>(PeakHandler {
            current: Arc::clone(&current),
            peak: Arc::clone(&peak),
        })
        .expect("subscribe ping");
    let _ = bus
        .subscribe::<Pong, _, _>(PeakHandler {
            current: Arc::clone(&current),
            peak: Arc::clone(&peak),
        })
        .expect("subscribe pong");

    for _ in 0..4 {
        bus.publish(Ping).await.expect("publish ping");
        bus.publish(Pong).await.expect("publish pong");
    }

    bus.shutdown().await.expect("shutdown");

    assert!(peak.load(Ordering::SeqCst) <= 2, "global async limit should be shared across event types");
}

#[tokio::test]
async fn single_listener_can_use_full_async_concurrency_limit() {
    let bus = EventBus::builder().max_concurrent_async(2).build().expect("valid config");

    let current = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe::<Ping, _, _>(PeakHandler {
            current: Arc::clone(&current),
            peak: Arc::clone(&peak),
        })
        .expect("subscribe ping");

    for _ in 0..4 {
        bus.publish(Ping).await.expect("publish ping");
    }

    bus.shutdown().await.expect("shutdown");

    assert_eq!(
        peak.load(Ordering::SeqCst),
        2,
        "single listener should be able to use the full async concurrency limit"
    );
}

/// With the limit reached, `publish` itself waits for a permit (backpressure)
/// instead of spawning unbounded waiting tasks. The limit is global, so a
/// publish of a different event type waits too.
#[tokio::test]
async fn publish_waits_for_permit_when_async_limit_reached() {
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hot_starts = Arc::new(AtomicUsize::new(0));
    let cold_starts = Arc::new(AtomicUsize::new(0));
    let (release_tx, release_rx) = oneshot::channel();

    let _ = bus
        .subscribe(HotBlocker {
            starts: Arc::clone(&hot_starts),
            release_rxs: std::sync::Mutex::new(VecDeque::from([release_rx])),
            order: Arc::clone(&order),
        })
        .expect("subscribe hot");
    let _ = bus
        .subscribe(ColdRecorder {
            starts: Arc::clone(&cold_starts),
            order: Arc::clone(&order),
        })
        .expect("subscribe cold");

    bus.publish(Hot).await.expect("first publish returns while handler is blocked");

    let mut second = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Cold).await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second).await.is_err(),
        "second publish should wait while the only permit is held"
    );
    assert_eq!(cold_starts.load(Ordering::SeqCst), 0);

    release_tx.send(()).expect("release hot");
    tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("second publish should complete after release")
        .expect("join")
        .expect("publish cold");

    bus.shutdown().await.expect("shutdown");
    assert_eq!(*order.lock().expect("lock order"), vec!["hot", "cold"]);
}

#[derive(Clone, Debug)]
struct Flaky;

struct FailOnceHandler {
    attempts: Arc<AtomicUsize>,
}

impl EventHandler<Flaky> for FailOnceHandler {
    async fn handle(&self, _event: &Flaky, _bus: &EventBus) -> HandlerResult {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err("first attempt fails".into());
        }
        Ok(())
    }
}

/// The permit is held for the whole task, including the retry backoff.
#[tokio::test(start_paused = true)]
async fn async_permit_is_held_across_retries() {
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");

    let attempts = Arc::new(AtomicUsize::new(0));
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cold_starts = Arc::new(AtomicUsize::new(0));
    let policy = jaeb::SubscriptionPolicy::default()
        .with_max_retries(1)
        .with_retry_strategy(jaeb::RetryStrategy::Fixed(Duration::from_millis(100)));
    let _ = bus
        .subscribe_with_policy(
            FailOnceHandler {
                attempts: Arc::clone(&attempts),
            },
            policy,
        )
        .expect("subscribe flaky");
    let _ = bus
        .subscribe(ColdRecorder {
            starts: Arc::clone(&cold_starts),
            order: Arc::clone(&order),
        })
        .expect("subscribe cold");

    bus.publish(Flaky).await.expect("first publish takes the only permit");

    let mut second = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Cold).await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut second).await.is_err(),
        "second publish must wait while the first task sits in its retry backoff"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "first attempt ran, retry still pending");
    assert_eq!(cold_starts.load(Ordering::SeqCst), 0);

    tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("second publish should complete after the retry")
        .expect("join")
        .expect("publish cold");
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "permit released only after the retry finished");

    bus.shutdown().await.expect("shutdown");
    assert_eq!(cold_starts.load(Ordering::SeqCst), 1);
}

// ── Nested publish under a full limit ────────────────────────────────

#[derive(Clone, Debug)]
struct Outer;

#[derive(Clone, Debug)]
struct Inner;

struct RepublishHandler;

impl EventHandler<Outer> for RepublishHandler {
    async fn handle(&self, _event: &Outer, bus: &EventBus) -> HandlerResult {
        bus.publish(Inner).await?;
        Ok(())
    }
}

struct InnerCounter {
    count: Arc<AtomicUsize>,
}

impl EventHandler<Inner> for InnerCounter {
    async fn handle(&self, _event: &Inner, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn handler_publishing_async_event_does_not_deadlock_at_limit() {
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));
    let _outer = bus.subscribe(RepublishHandler).expect("subscribe outer");
    let _inner = bus.subscribe(InnerCounter { count: Arc::clone(&count) }).expect("subscribe inner");

    bus.publish(Outer).await.expect("publish outer");
    tokio::time::timeout(Duration::from_secs(2), async {
        while count.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("nested publish must not deadlock while the only permit is held");
    bus.shutdown().await.expect("shutdown");
}

// ── Publish blocked on a permit while shutdown times out ─────────────

#[derive(Clone, Debug)]
struct Stuck;

#[derive(Clone, Debug)]
struct Late;

struct StuckHandler;

impl EventHandler<Stuck> for StuckHandler {
    async fn handle(&self, _event: &Stuck, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(())
    }
}

struct LateHandler;

impl EventHandler<Late> for LateHandler {
    async fn handle(&self, _event: &Late, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

#[tokio::test]
async fn publish_waiting_for_permit_returns_stopped_when_shutdown_times_out() {
    let bus = EventBus::builder()
        .max_concurrent_async(1)
        .shutdown_timeout(Duration::from_millis(100))
        .build()
        .expect("valid config");
    let _stuck = bus.subscribe(StuckHandler).expect("subscribe stuck");
    let _late = bus.subscribe(LateHandler).expect("subscribe late");

    bus.publish(Stuck).await.expect("first publish takes the only permit");
    let waiting = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Late).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let shutdown = bus.shutdown().await;
    assert!(matches!(shutdown, Err(jaeb::EventBusError::ShutdownTimeout)), "got {shutdown:?}");
    let result = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("blocked publish must wake up after shutdown")
        .expect("join");
    assert!(matches!(result, Err(jaeb::EventBusError::Stopped)), "got {result:?}");
}

/// A runtime without the time driver must still publish under `max_concurrent_async` when a permit is free.
#[test]
fn free_permit_needs_no_timer() {
    #[derive(Clone)]
    struct Tick;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime without enable_time");
    runtime.block_on(async {
        let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = bus
            .subscribe(move |_: Tick, _: EventBus| {
                let tx = tx.clone();
                async move {
                    tx.send(()).expect("receiver alive");
                    HandlerResult::Ok(())
                }
            })
            .expect("subscribe");

        bus.publish(Tick).await.expect("publish takes the free permit without a timer");
        rx.recv().await.expect("listener ran");
    });
}
