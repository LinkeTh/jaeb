use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult, SyncEventHandler, SyncMiddleware};

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Work {
    value: usize,
}

// ── Handlers ─────────────────────────────────────────────────────────

struct NoOpSync;

impl SyncEventHandler<Work> for NoOpSync {
    fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

struct SyncAccumulator {
    sum: Arc<AtomicUsize>,
}

impl SyncEventHandler<Work> for SyncAccumulator {
    fn handle(&self, event: &Work, _bus: &EventBus) -> HandlerResult {
        self.sum.fetch_add(event.value, Ordering::SeqCst);
        Ok(())
    }
}

struct SlowAsync {
    done: Arc<AtomicUsize>,
}

impl EventHandler<Work> for SlowAsync {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.done.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct VerySlowAsync {
    done: Arc<AtomicUsize>,
}

impl EventHandler<Work> for VerySlowAsync {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_secs(5)).await;
        self.done.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Counts starts (not completions), so a spawn the bus should have refused is visible at once.
struct CountsStartsSlowAsync {
    started: Arc<AtomicUsize>,
}

impl EventHandler<Work> for CountsStartsSlowAsync {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        self.started.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(())
    }
}

struct BlockingAsyncMiddleware {
    started: Arc<AtomicUsize>,
    release: Arc<tokio::sync::Notify>,
}

impl jaeb::Middleware<jaeb::AnyEvent> for BlockingAsyncMiddleware {
    async fn process(&self, _event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.release.notified().await;
        jaeb::MiddlewareDecision::Continue
    }
}

struct SleepingSyncMiddleware {
    started: Arc<AtomicUsize>,
    release: Arc<tokio::sync::Notify>,
}

impl SyncMiddleware<jaeb::AnyEvent> for SleepingSyncMiddleware {
    fn process(&self, _event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        self.started.fetch_add(1, Ordering::SeqCst);
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(self.release.notified()));
        jaeb::MiddlewareDecision::Continue
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn shutdown_stops_new_operations() {
    let bus = EventBus::builder().build().expect("valid config");
    tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown timed out")
        .expect("shutdown");

    let reg_err = match bus.subscribe(NoOpSync) {
        Ok(_) => panic!("subscribe after shutdown unexpectedly succeeded"),
        Err(err) => err,
    };
    assert!(matches!(reg_err, EventBusError::Stopped));

    let pub_err = bus.publish(Work { value: 1 }).await.expect_err("publish after shutdown");
    assert!(matches!(pub_err, EventBusError::Stopped));
}

#[tokio::test]
async fn unsubscribe_after_shutdown_returns_stopped() {
    let bus = EventBus::builder().build().expect("valid config");
    let sum = Arc::new(AtomicUsize::new(0));

    let sub = bus.subscribe(SyncAccumulator { sum: Arc::clone(&sum) }).expect("subscribe");
    let id = sub.id();

    tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown timed out")
        .expect("shutdown");

    let err = bus.unsubscribe(id).expect_err("unsubscribe after shutdown");
    assert!(matches!(err, EventBusError::Stopped));
}

#[tokio::test]
async fn shutdown_waits_for_inflight_async_handlers() {
    let bus = EventBus::builder().build().expect("valid config");
    let done = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(SlowAsync { done: Arc::clone(&done) }).expect("subscribe");

    bus.publish(Work { value: 1 }).await.expect("publish");

    // Immediately shut down — the async handler is still sleeping.
    tokio::time::timeout(Duration::from_secs(3), bus.shutdown())
        .await
        .expect("shutdown timed out")
        .expect("shutdown");

    // Shutdown should have waited for the in-flight handler.
    assert_eq!(done.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shutdown_returns_timeout_when_tasks_aborted() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(50))
        .build()
        .expect("valid config");

    let done = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(VerySlowAsync { done: Arc::clone(&done) }).expect("subscribe");

    bus.publish(Work { value: 1 }).await.expect("publish");

    // The async handler sleeps for 5s but timeout is 50ms — tasks will be aborted.
    let result = tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown call timed out");
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)));

    // The handler should not have completed.
    assert_eq!(done.load(Ordering::SeqCst), 0);

    // The bus should be fully stopped afterward.
    let err = bus.publish(Work { value: 2 }).await.expect_err("publish after shutdown");
    assert!(matches!(err, EventBusError::Stopped));
}

#[tokio::test]
async fn shutdown_succeeds_when_tasks_finish_before_deadline() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_secs(5))
        .build()
        .expect("valid config");

    let done = Arc::new(AtomicUsize::new(0));

    // SlowAsync sleeps 100ms, well within the 5s deadline.
    let _ = bus.subscribe(SlowAsync { done: Arc::clone(&done) }).expect("subscribe");

    bus.publish(Work { value: 1 }).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(3), bus.shutdown())
        .await
        .expect("shutdown timed out")
        .expect("shutdown should succeed when tasks finish in time");

    assert_eq!(done.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shutdown_timeout_blocks_async_spawns_from_accepted_publish_still_in_middleware() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(50))
        .build()
        .expect("valid config");

    let middleware_started = Arc::new(AtomicUsize::new(0));
    let middleware_release = Arc::new(tokio::sync::Notify::new());
    let handler_started = Arc::new(AtomicUsize::new(0));

    let _mw = bus
        .add_middleware(BlockingAsyncMiddleware {
            started: Arc::clone(&middleware_started),
            release: Arc::clone(&middleware_release),
        })
        .expect("add middleware");

    let _sub = bus
        .subscribe(CountsStartsSlowAsync {
            started: Arc::clone(&handler_started),
        })
        .expect("subscribe");

    let publish_task = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Work { value: 1 }).await }
    });

    tokio::time::timeout(Duration::from_secs(2), async {
        while middleware_started.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("middleware should start");

    let result = tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown call timed out");
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)));

    middleware_release.notify_one();

    let publish_result = tokio::time::timeout(Duration::from_secs(2), publish_task)
        .await
        .expect("publish task timed out")
        .expect("publish task panicked");
    // The async listener was not spawned, so the publisher must not see a false success.
    assert!(matches!(publish_result, Err(EventBusError::Stopped)), "got {publish_result:?}");

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        handler_started.load(Ordering::SeqCst),
        0,
        "async handler should not spawn after shutdown timeout"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_timeout_rejects_async_spawn_after_sync_middleware_completes() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(50))
        .build()
        .expect("valid config");

    let middleware_started = Arc::new(AtomicUsize::new(0));
    let middleware_release = Arc::new(tokio::sync::Notify::new());
    let handler_started = Arc::new(AtomicUsize::new(0));

    let _mw = bus
        .add_middleware(SleepingSyncMiddleware {
            started: Arc::clone(&middleware_started),
            release: Arc::clone(&middleware_release),
        })
        .expect("add middleware");

    let _sub = bus
        .subscribe(CountsStartsSlowAsync {
            started: Arc::clone(&handler_started),
        })
        .expect("subscribe");

    let publish_task = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Work { value: 1 }).await }
    });

    tokio::time::timeout(Duration::from_secs(2), async {
        while middleware_started.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("middleware should start");

    let result = tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown call timed out");
    assert!(matches!(result, Err(EventBusError::ShutdownTimeout)));

    middleware_release.notify_one();

    let publish_result = tokio::time::timeout(Duration::from_secs(2), publish_task)
        .await
        .expect("publish task timed out")
        .expect("publish task panicked");
    // The async listener was not spawned, so the publisher must not see a false success.
    assert!(matches!(publish_result, Err(EventBusError::Stopped)), "got {publish_result:?}");

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        handler_started.load(Ordering::SeqCst),
        0,
        "async handler should not spawn after timeout rejection"
    );
}

// ── Shutdown from inside an async listener ───────────────────────────

struct ShutdownFromListener {
    done: Arc<tokio::sync::Notify>,
}

impl EventHandler<Work> for ShutdownFromListener {
    async fn handle(&self, _event: &Work, bus: &EventBus) -> HandlerResult {
        bus.shutdown().await.expect("shutdown from listener should succeed");
        self.done.notify_one();
        Ok(())
    }
}

#[tokio::test]
async fn shutdown_from_async_listener_does_not_hang() {
    let bus = EventBus::builder().build().expect("valid config");
    let done = Arc::new(tokio::sync::Notify::new());
    let _ = bus.subscribe(ShutdownFromListener { done: Arc::clone(&done) }).expect("subscribe");

    bus.publish(Work { value: 1 }).await.expect("publish");
    tokio::time::timeout(Duration::from_secs(1), done.notified())
        .await
        .expect("shutdown inside an async listener should return promptly");

    assert!(matches!(bus.publish(Work { value: 2 }).await, Err(EventBusError::Stopped)));
    bus.shutdown().await.expect("second shutdown waits for the same drain");
}

struct GatedAsync {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    done: Arc<AtomicUsize>,
}

impl EventHandler<Work> for GatedAsync {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        self.started.notify_one();
        self.release.notified().await;
        self.done.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn concurrent_second_shutdown_waits_for_async_listeners() {
    let bus = EventBus::builder().build().expect("valid config");
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let done = Arc::new(AtomicUsize::new(0));
    let _ = bus
        .subscribe(GatedAsync {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            done: Arc::clone(&done),
        })
        .expect("subscribe");

    bus.publish(Work { value: 1 }).await.expect("publish");
    started.notified().await;

    let first = tokio::spawn({
        let bus = bus.clone();
        async move { bus.shutdown().await }
    });
    while bus.is_running() {
        tokio::task::yield_now().await;
    }

    // The bus is already closed; this call must still wait for the listener.
    let second = tokio::spawn({
        let bus = bus.clone();
        let done = Arc::clone(&done);
        async move {
            bus.shutdown().await.expect("second shutdown");
            done.load(Ordering::SeqCst)
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "second shutdown returned while a listener was still running");

    release.notify_one();
    let done_seen = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("second shutdown timed out")
        .expect("second shutdown task");
    assert_eq!(done_seen, 1, "second shutdown must return only after the listener finished");
    first.await.expect("first shutdown task").expect("first shutdown");
}

struct ShutdownFromMiddleware {
    bus: EventBus,
}

impl jaeb::Middleware<jaeb::AnyEvent> for ShutdownFromMiddleware {
    async fn process(&self, _event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        self.bus.shutdown().await.expect("shutdown from middleware should succeed");
        jaeb::MiddlewareDecision::Continue
    }
}

#[tokio::test]
async fn shutdown_from_async_middleware_does_not_hang() {
    let bus = EventBus::builder().build().expect("valid config");
    let _mw = bus.add_middleware(ShutdownFromMiddleware { bus: bus.clone() }).expect("add middleware");

    tokio::time::timeout(Duration::from_secs(1), bus.publish(Work { value: 1 }))
        .await
        .expect("shutdown inside an async middleware should return promptly")
        .expect("publish accepted before shutdown");

    assert!(matches!(bus.publish(Work { value: 2 }).await, Err(EventBusError::Stopped)));
    tokio::time::timeout(Duration::from_secs(1), bus.shutdown())
        .await
        .expect("outer shutdown should not hang")
        .expect("outer shutdown");
}

// ── Shutdown outcome and bus identity ────────────────────────────────

struct NeverFinishes;

impl EventHandler<Work> for NeverFinishes {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn shutdown_after_timed_out_shutdown_reports_timeout() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(20))
        .build()
        .expect("valid config");
    let _sub = bus.subscribe(NeverFinishes).expect("subscribe");
    bus.publish(Work { value: 1 }).await.expect("publish");

    assert!(
        matches!(bus.shutdown().await, Err(EventBusError::ShutdownTimeout)),
        "first shutdown must time out"
    );
    assert!(
        matches!(bus.shutdown().await, Err(EventBusError::ShutdownTimeout)),
        "a later shutdown must not report Ok after listeners were aborted"
    );
}

struct ShutsDownOtherBus {
    other: EventBus,
    other_done: Arc<AtomicUsize>,
    seen_done: Arc<AtomicUsize>,
}

impl jaeb::Middleware<jaeb::AnyEvent> for ShutsDownOtherBus {
    async fn process(&self, _event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        self.other.shutdown().await.expect("other bus shutdown");
        self.seen_done.store(self.other_done.load(Ordering::SeqCst), Ordering::SeqCst);
        jaeb::MiddlewareDecision::Continue
    }
}

struct FinishesLater(Arc<AtomicUsize>);

impl EventHandler<Work> for FinishesLater {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn shutdown_of_another_bus_from_async_middleware_waits() {
    let other_done = Arc::new(AtomicUsize::new(0));
    let seen_done = Arc::new(AtomicUsize::new(0));

    let other = EventBus::builder().build().expect("valid config");
    let _sub = other.subscribe(FinishesLater(Arc::clone(&other_done))).expect("subscribe");
    other.publish(Work { value: 1 }).await.expect("publish to other bus");

    let bus = EventBus::builder().build().expect("valid config");
    let _mw = bus
        .add_middleware(ShutsDownOtherBus {
            other: other.clone(),
            other_done: Arc::clone(&other_done),
            seen_done: Arc::clone(&seen_done),
        })
        .expect("add middleware");
    tokio::time::timeout(Duration::from_secs(2), bus.publish(Work { value: 1 }))
        .await
        .expect("publish should not hang")
        .expect("publish");

    assert_eq!(seen_done.load(Ordering::SeqCst), 1, "shutdown of another bus must wait for its listeners");
}

// ── Follow-up publishes from in-flight async listeners during shutdown ──

#[derive(Clone)]
struct FollowUp;

struct PublishFollowUpAfterRelease {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl EventHandler<Work> for PublishFollowUpAfterRelease {
    async fn handle(&self, _event: &Work, bus: &EventBus) -> HandlerResult {
        self.started.notify_one();
        self.release.notified().await;
        bus.publish(FollowUp).await?;
        bus.publish_detached(FollowUp)?;
        Ok(())
    }
}

#[tokio::test]
async fn in_flight_async_listener_can_publish_follow_ups_during_shutdown() {
    let bus = EventBus::builder().build().expect("valid config");
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let delivered = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe(PublishFollowUpAfterRelease {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        })
        .expect("subscribe work listener");
    let _ = bus
        .subscribe::<FollowUp, _, _>({
            let delivered = Arc::clone(&delivered);
            move |_: FollowUp, _: EventBus| {
                let delivered = Arc::clone(&delivered);
                async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    delivered.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            }
        })
        .expect("subscribe follow-up listener");
    let _ = bus
        .subscribe_dead_letters({
            let failed = Arc::clone(&failed);
            move |_: &jaeb::DeadLetter, _: &EventBus| -> HandlerResult {
                failed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe dead letters");

    bus.publish(Work { value: 1 }).await.expect("publish work");
    started.notified().await;

    let shutdown = tokio::spawn({
        let bus = bus.clone();
        async move { bus.shutdown().await }
    });
    tokio::task::yield_now().await;
    assert!(!bus.is_running(), "shutdown should have closed the bus");
    assert!(matches!(bus.publish(Work { value: 2 }).await, Err(EventBusError::Stopped)));

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), shutdown)
        .await
        .expect("shutdown should finish")
        .expect("shutdown task should not panic")
        .expect("shutdown should succeed");

    assert_eq!(
        delivered.load(Ordering::SeqCst),
        2,
        "both follow-ups must be delivered before shutdown returns"
    );
    assert_eq!(failed.load(Ordering::SeqCst), 0, "the work listener must not fail");
}

#[derive(Clone)]
struct LongJob;

fn subscribe_minute_long_job(bus: &EventBus) {
    let _ = bus
        .subscribe::<LongJob, _, _>(|_: LongJob, _: EventBus| async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            HandlerResult::Ok(())
        })
        .expect("subscribe");
}

#[tokio::test(start_paused = true)]
async fn shutdown_times_out_after_30s_by_default() {
    let bus = EventBus::builder().build().expect("valid config");
    subscribe_minute_long_job(&bus);
    bus.publish(LongJob).await.expect("publish");

    let started = tokio::time::Instant::now();
    let err = bus.shutdown().await.expect_err("a 60 s handler exceeds the default 30 s");
    assert!(matches!(err, EventBusError::ShutdownTimeout), "got {err:?}");
    assert_eq!(started.elapsed(), jaeb::EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn unbounded_shutdown_waits_for_slow_handlers() {
    let bus = EventBus::builder().shutdown_timeout_unbounded().build().expect("valid config");
    subscribe_minute_long_job(&bus);
    bus.publish(LongJob).await.expect("publish");

    let started = tokio::time::Instant::now();
    bus.shutdown().await.expect("unbounded shutdown drains the handler");
    assert!(started.elapsed() >= Duration::from_secs(60));
}

#[tokio::test]
async fn reference_event_after_shutdown_reports_stopped() {
    let bus = EventBus::builder().build().expect("valid config");
    bus.shutdown().await.expect("shutdown");
    let err = bus.publish("literal").await.expect_err("bus is stopped");
    assert!(
        matches!(err, EventBusError::Stopped),
        "stopped wins over the reference check, got {err:?}"
    );
    let err = bus.publish_detached("literal").expect_err("bus is stopped");
    assert!(matches!(err, EventBusError::Stopped), "got {err:?}");
}

/// A dispatch stuck in middleware keeps the bus from draining; a repeated shutdown must not wait the timeout again.
#[tokio::test(start_paused = true)]
async fn repeated_shutdown_after_timeout_returns_immediately() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_secs(1))
        .build()
        .expect("valid config");
    let started = Arc::new(AtomicUsize::new(0));
    let _mw = bus
        .add_middleware(BlockingAsyncMiddleware {
            started: Arc::clone(&started),
            release: Arc::new(tokio::sync::Notify::new()),
        })
        .expect("add middleware");
    let _publish = tokio::spawn({
        let bus = bus.clone();
        async move { bus.publish(Work { value: 1 }).await }
    });
    while started.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }

    let first = tokio::time::Instant::now();
    assert!(
        matches!(bus.shutdown().await, Err(EventBusError::ShutdownTimeout)),
        "first shutdown must time out"
    );
    assert_eq!(first.elapsed(), Duration::from_secs(1));

    let second = tokio::time::Instant::now();
    assert!(
        matches!(bus.shutdown().await, Err(EventBusError::ShutdownTimeout)),
        "second shutdown must report the timeout"
    );
    assert_eq!(second.elapsed(), Duration::ZERO, "second shutdown must not wait the timeout again");
}

#[tokio::test]
async fn huge_shutdown_timeout_does_not_overflow() {
    let bus = EventBus::builder().shutdown_timeout(Duration::MAX).build().expect("valid config");
    bus.shutdown().await.expect("shutdown with Duration::MAX timeout");
}

// ── Cross-bus chain during a drain ───────────────────────────────────

#[derive(Clone)]
struct Ping;

/// Bus A middleware: on `Work`, waits for `release`, then awaits a publish on bus B.
struct AwaitsOtherBusPublish {
    other: EventBus,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl jaeb::Middleware<jaeb::AnyEvent> for AwaitsOtherBusPublish {
    async fn process(&self, event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        if event.is::<Work>() {
            self.started.notify_one();
            self.release.notified().await;
            self.other.publish(Ping).await.expect("publish on bus B");
        }
        jaeb::MiddlewareDecision::Continue
    }
}

/// A's middleware awaits `B.publish`, whose sync listener publishes back to A while A drains: that is still A's own
/// in-flight work, so it must be accepted and delivered, not rejected as `Stopped`.
#[tokio::test]
async fn publish_back_through_other_bus_dispatch_is_accepted_during_drain() {
    let bus_a = EventBus::builder().build().expect("valid config");
    let bus_b = EventBus::builder().build().expect("valid config");
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let rejected = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::new(AtomicUsize::new(0));

    let _mw = bus_a
        .add_middleware(AwaitsOtherBusPublish {
            other: bus_b.clone(),
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        })
        .expect("add middleware");
    let _ = bus_a
        .subscribe({
            let delivered = Arc::clone(&delivered);
            move |_: &FollowUp, _: &EventBus| -> HandlerResult {
                delivered.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe follow-up on A");
    let _ = bus_b
        .subscribe({
            let bus_a = bus_a.clone();
            let rejected = Arc::clone(&rejected);
            move |_: &Ping, _: &EventBus| -> HandlerResult {
                if bus_a.publish_detached(FollowUp).is_err() {
                    rejected.fetch_add(1, Ordering::SeqCst);
                }
                Ok(())
            }
        })
        .expect("subscribe ping on B");

    let publish = tokio::spawn({
        let bus_a = bus_a.clone();
        async move { bus_a.publish(Work { value: 1 }).await }
    });
    started.notified().await;

    let shutdown = tokio::spawn({
        let bus_a = bus_a.clone();
        async move { bus_a.shutdown().await }
    });
    tokio::task::yield_now().await;
    assert!(!bus_a.is_running(), "shutdown should have closed bus A");

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), publish)
        .await
        .expect("publish should finish")
        .expect("publish task should not panic")
        .expect("publish was accepted before shutdown");
    tokio::time::timeout(Duration::from_secs(1), shutdown)
        .await
        .expect("shutdown should finish")
        .expect("shutdown task should not panic")
        .expect("shutdown should succeed");

    assert_eq!(rejected.load(Ordering::SeqCst), 0, "A's own work reached through B must not get Stopped");
    assert_eq!(
        delivered.load(Ordering::SeqCst),
        1,
        "the follow-up must be delivered before shutdown returns"
    );
}

/// Holds a clone of the bus (the user-side listener -> bus cycle) and a token to observe its own drop.
struct HoldsBus {
    _bus: EventBus,
    token: Arc<()>,
}

impl SyncEventHandler<Work> for HoldsBus {
    fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

impl EventHandler<Work> for HoldsBus {
    async fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

impl SyncMiddleware<jaeb::AnyEvent> for HoldsBus {
    fn process(&self, _event: &jaeb::AnyEvent) -> jaeb::MiddlewareDecision {
        jaeb::MiddlewareDecision::Continue
    }
}

fn holds_bus(bus: &EventBus, token: &Arc<()>) -> HoldsBus {
    HoldsBus {
        _bus: bus.clone(),
        token: Arc::clone(token),
    }
}

#[tokio::test]
async fn shutdown_drops_listeners_and_middleware_that_hold_the_bus() {
    let bus = EventBus::builder().build().expect("valid config");
    let token = Arc::new(());

    let _sync = bus.subscribe::<Work, _, jaeb::SyncMode>(holds_bus(&bus, &token)).expect("subscribe sync");
    let _async = bus
        .subscribe::<Work, _, jaeb::AsyncMode>(holds_bus(&bus, &token))
        .expect("subscribe async");
    let _wildcard = bus
        .subscribe_all({
            let held = holds_bus(&bus, &token);
            move |_event: &jaeb::AnyEvent, _bus: &EventBus| {
                let _ = &held.token;
                Ok(())
            }
        })
        .expect("subscribe_all");
    let _middleware = bus
        .add_middleware::<jaeb::AnyEvent, _, _>(holds_bus(&bus, &token))
        .expect("add middleware");
    bus.publish(Work { value: 1 }).await.expect("publish");
    assert_eq!(Arc::strong_count(&token), 5, "four handlers hold the token before shutdown");

    bus.shutdown().await.expect("shutdown");

    assert_eq!(Arc::strong_count(&token), 1, "shutdown must drop every listener and middleware");
    assert_eq!(
        bus.stats().total_subscriptions(),
        3,
        "stats still report the subscriptions after shutdown"
    );
    assert_eq!(bus.stats().global_middlewares, 1, "stats still report the middleware after shutdown");
}

#[tokio::test]
async fn shutdown_drops_listeners_after_a_timeout() {
    let bus = EventBus::builder()
        .shutdown_timeout(Duration::from_millis(50))
        .build()
        .expect("valid config");
    let token = Arc::new(());
    let _held = bus
        .subscribe::<Work, _, jaeb::SyncMode>(holds_bus(&bus, &token))
        .expect("subscribe holder");
    let _slow = bus
        .subscribe(VerySlowAsync {
            done: Arc::new(AtomicUsize::new(0)),
        })
        .expect("subscribe slow");
    bus.publish(Work { value: 1 }).await.expect("publish");

    let err = bus.shutdown().await.expect_err("slow listener must time out");
    assert!(matches!(err, EventBusError::ShutdownTimeout), "unexpected error: {err:?}");
    assert_eq!(Arc::strong_count(&token), 1, "a timed-out shutdown must still drop the listeners");
}

/// Owns the guard of its own subscription: dropping it after shutdown unsubscribes, which must not deadlock.
struct OwnsGuard {
    _guard: std::sync::Mutex<Option<jaeb::SubscriptionGuard>>,
    token: Arc<()>,
}

impl SyncEventHandler<Work> for OwnsGuard {
    fn handle(&self, _event: &Work, _bus: &EventBus) -> HandlerResult {
        let _ = &self.token;
        Ok(())
    }
}

#[tokio::test]
async fn shutdown_drops_a_listener_that_owns_a_subscription_guard() {
    let bus = EventBus::builder().build().expect("valid config");
    let token = Arc::new(());
    let other = bus.subscribe(NoOpSync).expect("subscribe other").into_guard();
    let _owner = bus
        .subscribe(OwnsGuard {
            _guard: std::sync::Mutex::new(Some(other)),
            token: Arc::clone(&token),
        })
        .expect("subscribe owner");

    tokio::time::timeout(Duration::from_secs(1), bus.shutdown())
        .await
        .expect("shutdown must not deadlock on a guard dropped with its listener")
        .expect("shutdown");
    assert_eq!(Arc::strong_count(&token), 1, "the listener owning the guard is dropped");
}
