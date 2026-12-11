use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{EventBus, EventHandler, HandlerResult, SyncEventHandler};

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Boom;

#[derive(Clone, Debug)]
struct Safe;

// ── Handlers ─────────────────────────────────────────────────────────

struct PanicHandler;

impl SyncEventHandler<Boom> for PanicHandler {
    fn handle(&self, _event: &Boom, _bus: &EventBus) -> HandlerResult {
        panic!("handler panicked on purpose");
    }
}

struct AsyncPanicHandler;

impl EventHandler<Boom> for AsyncPanicHandler {
    async fn handle(&self, _event: &Boom, _bus: &EventBus) -> HandlerResult {
        panic!("async handler panicked on purpose");
    }
}

struct SafeCounter {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<Safe> for SafeCounter {
    fn handle(&self, event: &Safe, _bus: &EventBus) -> HandlerResult {
        let _ = event;
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

/// A panicking sync handler must not crash the bus.  Subsequent publishes to
/// a different handler should still work.
///
/// NOTE: this test will print a panic backtrace to stderr — that is expected.
#[tokio::test]
async fn panicking_handler_does_not_crash_bus() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(PanicHandler).expect("subscribe panic handler");
    let _ = bus.subscribe(SafeCounter { count: Arc::clone(&count) }).expect("subscribe safe handler");

    // The panic is caught and reported to the publisher.
    let err = bus.publish(Boom).await.expect_err("panic propagates as HandlerFailed");
    let jaeb::EventBusError::HandlerFailed(ref failure) = err else {
        panic!("expected HandlerFailed, got {err:?}");
    };
    assert_eq!(failure.attempts, 1);
    let error = &failure.error;
    assert_eq!(error.to_string(), "handler panicked: handler panicked on purpose");
    let panicked = error.downcast_ref::<jaeb::HandlerPanicked>().expect("a panic is a HandlerPanicked");
    assert_eq!(panicked.message(), "handler panicked on purpose");

    // The bus should still be alive. Publish to a different event type.
    bus.publish(Safe).await.expect("publish Safe after panic");

    assert_eq!(count.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}

/// An async handler that panics should not crash the bus.  The panic is caught
/// by the JoinSet and fed through the dead-letter pipeline.
///
/// NOTE: this test will print a panic backtrace to stderr — that is expected.
#[tokio::test]
async fn async_panicking_handler_does_not_crash_bus() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _ = bus.subscribe(AsyncPanicHandler).expect("subscribe async panic handler");
    let _ = bus.subscribe(SafeCounter { count: Arc::clone(&count) }).expect("subscribe safe handler");

    // Publish the event that triggers a panic in the async handler.
    bus.publish(Boom).await.expect("publish Boom");

    // The bus should still be alive. Publish to a different event type.
    bus.publish(Safe).await.expect("publish Safe after async panic");

    assert_eq!(count.load(Ordering::SeqCst), 1);

    // Shutdown to ensure the async panic task is reaped cleanly.
    bus.shutdown().await.expect("shutdown");
}

struct CountingPanic(Arc<AtomicUsize>);

impl SyncEventHandler<Boom> for CountingPanic {
    fn handle(&self, _event: &Boom, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("counted panic");
    }
}

struct CountingAsyncPanic(Arc<AtomicUsize>);

impl EventHandler<Boom> for CountingAsyncPanic {
    async fn handle(&self, _event: &Boom, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("counted async panic");
    }
}

/// A panic is a bug, not a transient fault: it ends retries at once (sync and async).
#[tokio::test]
async fn panics_are_not_retried() {
    let bus = EventBus::builder().build().expect("valid config");
    let policy = jaeb::SubscriptionPolicy::default().with_max_retries(3);
    let sync_calls = Arc::new(AtomicUsize::new(0));
    let async_calls = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe_with_policy(CountingAsyncPanic(Arc::clone(&async_calls)), policy)
        .expect("subscribe async");
    let _ = bus
        .subscribe_with_policy(CountingPanic(Arc::clone(&sync_calls)), policy)
        .expect("subscribe sync");

    let err = bus.publish(Boom).await.expect_err("sync panic propagates");
    assert!(matches!(err, jaeb::EventBusError::HandlerFailed(ref f) if f.attempts == 1), "got {err:?}");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(sync_calls.load(Ordering::SeqCst), 1);
    assert_eq!(async_calls.load(Ordering::SeqCst), 1);
}
