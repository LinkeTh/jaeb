//! Handler failures are logged even with default features and no dead-letter listener.

use std::sync::{Arc, Mutex};

use jaeb::{DeadLetter, EventBus, HandlerResult, MiddlewareDecision, RetryStrategy, SubscriptionPolicy, SyncMiddleware};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

type Captured = Arc<Mutex<Vec<(Level, String)>>>;

struct Capture(Captured);

struct MessageVisitor(String);

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        self.0.lock().expect("lock captured").push((*event.metadata().level(), visitor.0));
    }
}

fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&captured)));
    (captured, tracing::subscriber::set_default(subscriber))
}

#[derive(Clone)]
struct Job;

struct RejectDeadLetters;

impl SyncMiddleware<DeadLetter> for RejectDeadLetters {
    fn process(&self, _event: &DeadLetter) -> MiddlewareDecision {
        MiddlewareDecision::Reject("no dead letters".into())
    }
}

/// A global allow-list that only knows `Job`.
struct AllowOnlyJob;

impl SyncMiddleware<jaeb::AnyEvent> for AllowOnlyJob {
    fn process(&self, event: &jaeb::AnyEvent) -> MiddlewareDecision {
        if event.name() == std::any::type_name::<Job>() {
            MiddlewareDecision::Continue
        } else {
            MiddlewareDecision::Reject("not allowed".into())
        }
    }
}

// current_thread: spawned handler tasks run on this thread, under the thread-local subscriber.
#[tokio::test(flavor = "current_thread")]
async fn async_failure_without_dead_letter_listener_logs_error() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move { HandlerResult::Err("boom".into()) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    assert!(
        captured.iter().any(|(level, msg)| *level == Level::ERROR && msg == "handler.failed"),
        "expected error-level handler.failed, got {captured:?}"
    );
}

// The publisher gets a sync failure back, so it is a WARN; a panic is a bug and stays an ERROR.
#[tokio::test(flavor = "current_thread")]
async fn sync_failure_logs_warn_and_sync_panic_logs_error() {
    #[derive(Clone)]
    struct Panics;

    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe::<Job, _, _>(|_: &Job, _: &EventBus| -> HandlerResult { Err("rejected".into()) })
        .expect("subscribe");
    let _ = bus
        .subscribe::<Panics, _, _>(|_: &Panics, _: &EventBus| -> HandlerResult { panic!("bug") })
        .expect("subscribe");

    bus.publish(Job).await.expect_err("sync failure propagates");
    bus.publish(Panics).await.expect_err("sync panic propagates");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    let failed: Vec<_> = captured
        .iter()
        .filter(|(_, msg)| msg == "handler.failed")
        .map(|(level, _)| *level)
        .collect();
    assert_eq!(failed, [Level::WARN, Level::ERROR], "got {captured:?}");
}

// Nobody receives these failures, so they stay ERROR.
#[tokio::test(flavor = "current_thread")]
async fn async_panic_and_dead_letter_listener_failure_log_error() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe_dead_letters(|_: &DeadLetter, _: &EventBus| -> HandlerResult { Err("dead-letter sink down".into()) })
        .expect("subscribe dead letters");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move {
            panic!("async bug");
            #[allow(unreachable_code)]
            HandlerResult::Ok(())
        })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    let failed: Vec<_> = captured
        .iter()
        .filter(|(_, msg)| msg == "handler.failed")
        .map(|(level, _)| *level)
        .collect();
    // First the panicking async listener, then the dead-letter listener that failed on its dead letter.
    assert_eq!(failed, [Level::ERROR, Level::ERROR], "got {captured:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn async_dead_letter_listener_failure_logs_error() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe_dead_letters(|_: DeadLetter, _: EventBus| async move { HandlerResult::Err("async dead-letter sink down".into()) })
        .expect("subscribe dead letters");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move { HandlerResult::Err("boom".into()) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    let failed: Vec<_> = captured
        .iter()
        .filter(|(_, msg)| msg == "handler.failed")
        .map(|(level, _)| *level)
        .collect();
    // The async listener, then the async dead-letter listener; its failure produces no further dead letter.
    assert_eq!(failed, [Level::ERROR, Level::ERROR], "got {captured:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_dead_letter_logs_warning() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus.add_middleware::<DeadLetter, _, _>(RejectDeadLetters).expect("add middleware");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move { HandlerResult::Err("boom".into()) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    assert!(
        captured.iter().any(|(level, msg)| *level == Level::WARN && msg == "dead_letter.dropped"),
        "expected warn-level dead_letter.dropped, got {captured:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn publish_without_listener_logs_debug() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");

    bus.publish(Job).await.expect("publish without listener is ok");

    let captured = captured.lock().expect("lock captured");
    assert!(
        captured.iter().any(|(level, msg)| *level == Level::DEBUG && msg == "publish.no_listener"),
        "expected debug-level publish.no_listener, got {captured:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn global_middleware_does_not_drop_dead_letters() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus.add_middleware(AllowOnlyJob).expect("add middleware");
    let received = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&received);
    let _ = bus
        .subscribe_dead_letters(move |_: &DeadLetter, _: &EventBus| -> HandlerResult {
            *counter.lock().expect("lock counter") += 1;
            Ok(())
        })
        .expect("subscribe dead letters");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move { HandlerResult::Err("boom".into()) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(
        *received.lock().expect("lock received"),
        1,
        "dead letter must bypass the global allow-list"
    );
    let captured = captured.lock().expect("lock captured");
    assert!(
        !captured.iter().any(|(_, msg)| msg == "dead_letter.dropped"),
        "no dead letter may be dropped, got {captured:?}"
    );
}

#[cfg(feature = "trace")]
#[tokio::test(flavor = "current_thread")]
async fn trace_feature_emits_dispatch_events() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe::<Job, _, _>(|_: &Job, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    for expected in ["dispatch.start", "dispatch.listener", "handler.completed"] {
        assert!(
            captured.iter().any(|(level, msg)| *level == Level::TRACE && msg == expected),
            "expected trace-level {expected}, got {captured:?}"
        );
    }
}

// A publish stuck behind `max_concurrent_async` must become visible instead of hanging silently.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn long_permit_wait_logs_warning() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().max_concurrent_async(1).build().expect("valid config");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            HandlerResult::Ok(())
        })
        .expect("subscribe");

    bus.publish(Job).await.expect("first publish takes the only permit");
    bus.publish(Job).await.expect("second publish waits ~10 s for the permit");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    let warnings = captured
        .iter()
        .filter(|(level, msg)| *level == Level::WARN && msg == "publish.permit_wait")
        .count();
    assert_eq!(warnings, 1, "got {captured:?}");
}

// A `non_retryable` error is the handler's deliberate decision (e.g. a declined payment), so it is a WARN.
#[tokio::test(flavor = "current_thread")]
async fn async_non_retryable_failure_logs_warn() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .subscribe::<Job, _, _>(|_: Job, _: EventBus| async move { HandlerResult::Err(jaeb::non_retryable("card declined")) })
        .expect("subscribe");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let captured = captured.lock().expect("lock captured");
    let failed: Vec<_> = captured
        .iter()
        .filter(|(_, msg)| msg == "handler.failed")
        .map(|(level, _)| *level)
        .collect();
    assert_eq!(failed, [Level::WARN], "got {captured:?}");
}

// `handler.retry` logs `retries_left`; computing it must not overflow at `max_retries = usize::MAX`.
#[tokio::test(flavor = "current_thread")]
async fn retry_log_with_max_retries_usize_max_does_not_overflow() {
    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let policy = SubscriptionPolicy::default()
        .with_max_retries(usize::MAX)
        .with_retry_strategy(RetryStrategy::Fixed(std::time::Duration::from_millis(1)));
    let _ = bus
        .subscribe_with_policy(|_: &Job, _: &EventBus| -> HandlerResult { Err("always fails".into()) }, policy)
        .expect("subscribe");

    let result = tokio::time::timeout(std::time::Duration::from_millis(50), bus.publish(Job)).await;
    assert!(result.is_err(), "publish should still be retrying, got {result:?}");
    let captured = captured.lock().expect("lock captured");
    assert!(
        captured.iter().any(|(level, msg)| *level == Level::WARN && msg == "handler.retry"),
        "expected warn-level handler.retry, got {captured:?}"
    );
}

// A commit future dropped mid-publish (here: waiting for a `max_concurrent` slot) must not lose the
// remaining events silently, even when the one in flight is the last: the drop is logged at WARN.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn cancelled_commit_logs_discarded_events() {
    #[derive(Clone)]
    struct Slow;

    let (captured, _guard) = capture();
    let bus = EventBus::builder().build().expect("valid config");
    let gate = Arc::new(tokio::sync::Notify::new());
    let handled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (g, h) = (Arc::clone(&gate), Arc::clone(&handled));
    let _ = bus
        .subscribe_with_policy(
            move |_: Slow, _: EventBus| {
                let (g, h) = (Arc::clone(&g), Arc::clone(&h));
                async move {
                    h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    g.notified().await; // holds the only slot
                    HandlerResult::Ok(())
                }
            },
            SubscriptionPolicy::default().with_max_concurrent(1),
        )
        .expect("subscribe");

    let mut events = bus.transactional();
    events.publish(Slow).expect("buffer");
    // The last event: cancelled while in flight, `pending` is already empty, and it must still be reported.
    events.publish(Slow).expect("buffer"); // waits for the slot
    tokio::time::timeout(std::time::Duration::from_secs(1), events.commit())
        .await
        .expect_err("commit blocks on the second event and is cancelled");

    gate.notify_one();
    bus.shutdown().await.expect("shutdown");
    assert_eq!(
        handled.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the first event was dispatched"
    );

    let captured = captured.lock().expect("lock captured");
    assert!(
        captured
            .iter()
            .any(|(level, msg)| *level == Level::WARN && msg == "transactional.commit_cancelled"),
        "expected warn-level transactional.commit_cancelled, got {captured:?}"
    );
}
