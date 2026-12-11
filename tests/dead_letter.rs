use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use jaeb::{DeadLetter, EventBus, EventBusError, EventHandler, HandlerResult, RetryStrategy, SubscriptionPolicy, SyncEventHandler};
use std::sync::Mutex;
use tokio::sync::Notify;

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
struct Alert(String);

// ── Handlers ─────────────────────────────────────────────────────────

struct AlwaysFailSync;

impl SyncEventHandler<Alert> for AlwaysFailSync {
    fn handle(&self, _event: &Alert, _bus: &EventBus) -> HandlerResult {
        Err("sync handler always fails".into())
    }
}

struct AlwaysFailAsync;

impl EventHandler<Alert> for AlwaysFailAsync {
    async fn handle(&self, _event: &Alert, _bus: &EventBus) -> HandlerResult {
        Err("async handler always fails".into())
    }
}

struct DeadLetterCollector {
    letters: Arc<Mutex<Vec<DeadLetter>>>,
    notify: Arc<Notify>,
}

impl SyncEventHandler<DeadLetter> for DeadLetterCollector {
    fn handle(&self, event: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        let mut guard = self.letters.lock().unwrap();
        guard.push(event.clone());
        self.notify.notify_one();
        Ok(())
    }
}

struct DeadLetterCounter {
    seen: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl SyncEventHandler<DeadLetter> for DeadLetterCounter {
    fn handle(&self, _event: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_one();
        Ok(())
    }
}

struct FailingDeadLetterHandler {
    calls: Arc<AtomicUsize>,
}

impl SyncEventHandler<DeadLetter> for FailingDeadLetterHandler {
    fn handle(&self, _event: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("dead letter handler fails too".into())
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn failed_handler_emits_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let seen = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("boom".into())).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(1), notify.notified())
        .await
        .expect("timed out waiting for dead letter");

    assert_eq!(seen.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn closure_dead_letter_listener_receives_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let (sink, signal) = (Arc::clone(&letters), Arc::clone(&notify));
    let _ = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _bus: &EventBus| -> HandlerResult {
            sink.lock().unwrap().push(dl.clone());
            signal.notify_one();
            Ok(())
        })
        .expect("subscribe closure dead-letter listener");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");
    bus.publish(Alert("closure".into())).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(1), notify.notified())
        .await
        .expect("timed out waiting for dead letter");

    bus.shutdown().await.expect("shutdown");
    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);
    assert!(
        guard[0].error.to_string().contains("async handler always fails"),
        "error: {}",
        guard[0].error
    );
}

#[tokio::test]
async fn dead_letter_contains_correct_metadata() {
    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe dead letters");

    let sub = bus.subscribe(AlwaysFailAsync).expect("subscribe");
    let expected_id = sub.id();

    bus.publish(Alert("test".into())).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(1), notify.notified()).await.expect("timed out");

    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);

    let dl = &guard[0];
    assert!(
        dl.event.name().contains("Alert"),
        "event_name should contain 'Alert', got: {}",
        dl.event.name()
    );
    assert_eq!(dl.subscription_id, expected_id);
    assert_eq!(dl.attempts, 1); // no retries → 1 attempt
    assert!(dl.error.to_string().contains("async handler always fails"), "error: {}", dl.error);
}

#[tokio::test]
async fn async_handler_failure_emits_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let seen = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("async boom".into())).await.expect("publish");

    // Shutdown drains in-flight async tasks and delivers their dead
    // letters directly to registered listeners (bypassing the channel).
    bus.shutdown().await.expect("shutdown");

    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn dead_letter_suppressed_when_disabled() {
    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let seen = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe dead letters");

    // Subscribe a handler with dead_letter = false.
    let policy = SubscriptionPolicy::default().with_dead_letter(false);
    let _ = bus.subscribe_with_policy(AlwaysFailAsync, policy).expect("subscribe");

    bus.publish(Alert("suppressed".into())).await.expect("publish");

    // Give the async handler time to fail — no dead letter should arrive.
    let result = tokio::time::timeout(Duration::from_millis(100), notify.notified()).await;
    assert!(result.is_err(), "expected timeout (no dead letter), but notification arrived");

    assert_eq!(seen.load(Ordering::SeqCst), 0);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn dead_letter_handler_failure_does_not_recurse() {
    let bus = EventBus::builder().build().expect("valid config");

    // Subscribe a dead-letter handler that itself fails.
    let calls = Arc::new(AtomicUsize::new(0));
    let _ = bus
        .subscribe_dead_letters(FailingDeadLetterHandler { calls: Arc::clone(&calls) })
        .expect("subscribe dead letters");

    // Register a normal handler that always fails.
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("recurse?".into())).await.expect("publish");

    // If infinite recursion happened, the bus would hang or run out of resources.
    // We just need to successfully shut down within a reasonable timeout.
    tokio::time::timeout(Duration::from_secs(2), bus.shutdown())
        .await
        .expect("shutdown timed out — possible infinite recursion")
        .expect("shutdown");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a failing dead-letter listener must not receive its own dead letter"
    );
}

#[tokio::test]
async fn dead_letter_contains_original_event() {
    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("payload-check".into())).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(1), notify.notified())
        .await
        .expect("timed out waiting for dead letter");

    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);

    let dl = &guard[0];
    let original = dl.event.downcast_ref::<Alert>().expect("event_as recovers the Alert");
    assert!(dl.event.downcast_ref::<String>().is_none(), "event_as for another type is None");
    assert_eq!(original.0, "payload-check");
}

#[tokio::test]
async fn dead_letter_has_timestamp() {
    let before = SystemTime::now();

    let bus = EventBus::builder().build().expect("valid config");
    let notify = Arc::new(Notify::new());
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::clone(&notify),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("timestamp-check".into())).await.expect("publish");

    tokio::time::timeout(Duration::from_secs(1), notify.notified())
        .await
        .expect("timed out waiting for dead letter");

    let after = SystemTime::now();

    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);

    let dl = &guard[0];
    assert!(
        dl.failed_at >= before && dl.failed_at <= after,
        "failed_at ({:?}) should be between before ({:?}) and after ({:?})",
        dl.failed_at,
        before,
        after
    );
}

#[tokio::test]
async fn async_dead_letter_contains_original_event() {
    let bus = EventBus::builder().build().expect("valid config");
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("async-payload".into())).await.expect("publish");

    // Shutdown drains in-flight async tasks and delivers dead letters directly.
    bus.shutdown().await.expect("shutdown");

    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);

    let dl = &guard[0];
    let original = dl.event.downcast_ref::<Alert>().expect("should downcast to Alert");
    assert_eq!(original.0, "async-payload");
    assert!(dl.failed_at <= SystemTime::now(), "failed_at should be in the past");
}

#[derive(Debug, PartialEq)]
struct PaymentDeclined {
    code: u32,
}

impl std::fmt::Display for PaymentDeclined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "payment declined ({})", self.code)
    }
}

impl std::error::Error for PaymentDeclined {}

struct DeclinesPayment;

impl EventHandler<Alert> for DeclinesPayment {
    async fn handle(&self, _event: &Alert, _bus: &EventBus) -> HandlerResult {
        Err(Box::new(PaymentDeclined { code: 51 }))
    }
}

#[tokio::test]
async fn dead_letter_error_downcasts_to_handler_error_type() {
    let bus = EventBus::builder().build().expect("valid config");
    let letters = Arc::new(Mutex::new(Vec::new()));
    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe dead letters");
    let _ = bus.subscribe(DeclinesPayment).expect("subscribe");

    bus.publish(Alert("pay".into())).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let letters = letters.lock().expect("lock letters");
    assert_eq!(letters.len(), 1);
    let err = letters[0].error.downcast_ref::<PaymentDeclined>().expect("concrete handler error type");
    assert_eq!(err, &PaymentDeclined { code: 51 });
}

// ── Sync listener failures propagate to the publisher ───────────────

struct NamedSyncDecline;

impl SyncEventHandler<Alert> for NamedSyncDecline {
    fn handle(&self, _event: &Alert, _bus: &EventBus) -> HandlerResult {
        Err(Box::new(PaymentDeclined { code: 7 }))
    }

    fn name(&self) -> Option<&'static str> {
        Some("named-sync-decline")
    }
}

#[tokio::test]
async fn sync_handler_failure_is_returned_from_publish() {
    let bus = EventBus::builder().build().expect("valid config");
    let seen = Arc::new(AtomicUsize::new(0));
    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe dead letters");
    let sub = bus
        .subscribe_with_policy(
            NamedSyncDecline,
            SubscriptionPolicy::default()
                .with_max_retries(1)
                .with_retry_strategy(jaeb::RetryStrategy::Fixed(Duration::ZERO)),
        )
        .expect("subscribe");

    let err = bus.publish(Alert("sync".into())).await.expect_err("sync failure must propagate");
    let EventBusError::HandlerFailed(ref failure) = err else {
        panic!("expected HandlerFailed, got {err:?}");
    };
    let (subscription_id, handler_name, attempts, error) = (failure.subscription_id, failure.handler_name, failure.attempts, &failure.error);
    assert_eq!(subscription_id, sub.id());
    assert_eq!(handler_name, Some("named-sync-decline"));
    assert_eq!(attempts, 2);
    assert_eq!(error.downcast_ref::<PaymentDeclined>(), Some(&PaymentDeclined { code: 7 }));
    assert!(
        err.to_string().starts_with(&format!("{} ('named-sync-decline') failed for", sub.id())),
        "display: {err}"
    );
    let source = std::error::Error::source(&err).expect("source");
    assert!(source.downcast_ref::<PaymentDeclined>().is_some());

    bus.shutdown().await.expect("shutdown");
    assert_eq!(seen.load(Ordering::SeqCst), 0, "sync failures do not produce dead letters");
}

#[tokio::test]
async fn sync_failure_stops_later_ordered_sync_listeners() {
    let bus = EventBus::builder().build().expect("valid config");
    let ran = Arc::new(AtomicUsize::new(0));
    let ran_clone = Arc::clone(&ran);
    let _ = bus
        .subscribe_with_policy(AlwaysFailSync, SubscriptionPolicy::default().with_order(-10))
        .expect("subscribe failing");
    let _ = bus
        .subscribe_with_policy(
            move |_: &Alert, _: &EventBus| -> HandlerResult {
                ran_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            SubscriptionPolicy::default().with_order(0),
        )
        .expect("subscribe follower");

    let err = bus.publish(Alert("stop".into())).await.expect_err("publish must fail");
    assert!(matches!(err, EventBusError::HandlerFailed(_)), "got {err:?}");
    assert_eq!(ran.load(Ordering::SeqCst), 0, "later-ordered listener must not run");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn failing_dead_letter_listener_does_not_stop_others() {
    let bus = EventBus::builder().build().expect("valid config");
    let seen = Arc::new(AtomicUsize::new(0));
    // Registered first so it runs before the counter.
    let _ = bus
        .subscribe_dead_letters(FailingDeadLetterHandler { calls: Arc::default() })
        .expect("subscribe failing dl");
    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe counter dl");
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("dl".into())).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

// ── Async dead-letter listeners ──────────────────────────────────────

struct AsyncDeadLetterCollector {
    letters: Arc<Mutex<Vec<DeadLetter>>>,
}

impl EventHandler<DeadLetter> for AsyncDeadLetterCollector {
    async fn handle(&self, event: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        tokio::task::yield_now().await;
        self.letters.lock().expect("lock letters").push(event.clone());
        Ok(())
    }
}

#[tokio::test]
async fn async_dead_letter_listener_receives_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let letters = Arc::new(Mutex::new(Vec::new()));
    let _dl = bus
        .subscribe_dead_letters(AsyncDeadLetterCollector {
            letters: Arc::clone(&letters),
        })
        .expect("subscribe async dead-letter listener");
    // An async closure takes the dead letter by value (`DeadLetter: Clone`).
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let _dl_closure = bus
        .subscribe_dead_letters(move |dl: DeadLetter, _bus: EventBus| {
            let tx = tx.clone();
            async move {
                tx.send(dl.event.name().to_string()).expect("receiver alive");
                Ok(())
            }
        })
        .expect("subscribe async dead-letter closure");
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("async-dl".into())).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(
        rx.recv().await.as_deref(),
        Some(std::any::type_name::<Alert>()),
        "async closure must get it too"
    );
    let letters = letters.lock().expect("lock letters");
    assert_eq!(letters.len(), 1, "async dead-letter listener must get the dead letter");
    assert_eq!(letters[0].event.downcast_ref::<Alert>(), Some(&Alert("async-dl".into())));
}

#[tokio::test]
async fn sync_and_async_dead_letter_listeners_run_in_order() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(Mutex::new(Vec::new()));
    let dl_policy = |order| SubscriptionPolicy::default().with_order(order).with_dead_letter(false);
    for (order, label) in [(3, "async-3"), (1, "async-1")] {
        let log = Arc::clone(&log);
        let _ = bus
            .subscribe_with_policy(
                move |_: DeadLetter, _: EventBus| {
                    let log = Arc::clone(&log);
                    async move {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        log.lock().expect("lock log").push(label);
                        Ok(())
                    }
                },
                dl_policy(order),
            )
            .expect("subscribe async dl");
    }
    for (order, label) in [(2, "sync-2"), (0, "sync-0")] {
        let log = Arc::clone(&log);
        let _ = bus
            .subscribe_with_policy(
                move |_: &DeadLetter, _: &EventBus| -> HandlerResult {
                    log.lock().expect("lock log").push(label);
                    Ok(())
                },
                dl_policy(order),
            )
            .expect("subscribe sync dl");
    }
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("order".into())).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(*log.lock().expect("lock log"), ["sync-0", "async-1", "sync-2", "async-3"]);
}

#[tokio::test]
async fn failing_async_dead_letter_listener_times_out_without_recursion() {
    let bus = EventBus::builder()
        .handler_timeout(Duration::from_millis(20))
        .build()
        .expect("valid config");
    let slow_calls = Arc::new(AtomicUsize::new(0));
    let slow_calls_clone = Arc::clone(&slow_calls);
    let _ = bus
        .subscribe_dead_letters(move |_: DeadLetter, _: EventBus| {
            let calls = Arc::clone(&slow_calls_clone);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(())
            }
        })
        .expect("subscribe slow dl");
    let failing_calls = Arc::new(AtomicUsize::new(0));
    let failing_calls_clone = Arc::clone(&failing_calls);
    let _ = bus
        .subscribe_dead_letters(move |_: DeadLetter, _: EventBus| {
            let calls = Arc::clone(&failing_calls_clone);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err("async dead-letter sink down".into())
            }
        })
        .expect("subscribe failing dl");
    let seen = Arc::new(AtomicUsize::new(0));
    let _ = bus
        .subscribe_dead_letters(DeadLetterCounter {
            seen: Arc::clone(&seen),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe counter dl");
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    let result = tokio::time::timeout(Duration::from_secs(5), bus.publish_and_wait(Alert("timeout".into()))).await;
    let err = result
        .expect("dead-letter listener timeout must bound the wait")
        .expect_err("listener fails");
    assert!(matches!(err, EventBusError::AsyncHandlersFailed { .. }), "got {err:?}");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(slow_calls.load(Ordering::SeqCst), 1, "timed-out dl listener runs once (no recursion)");
    assert_eq!(failing_calls.load(Ordering::SeqCst), 1, "failing dl listener runs once (no recursion)");
    assert_eq!(seen.load(Ordering::SeqCst), 1, "only the original failure becomes a dead letter");
}

#[tokio::test]
async fn publish_and_wait_waits_for_async_dead_letter_listener() {
    let bus = EventBus::builder().build().expect("valid config");
    let done = Arc::new(AtomicUsize::new(0));
    let done_clone = Arc::clone(&done);
    let _ = bus
        .subscribe_dead_letters(move |_: DeadLetter, _: EventBus| {
            let done = Arc::clone(&done_clone);
            async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                done.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe async dl");
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    let err = bus.publish_and_wait(Alert("wait".into())).await.expect_err("listener fails");
    assert!(matches!(err, EventBusError::AsyncHandlersFailed { .. }), "got {err:?}");
    assert_eq!(
        done.load(Ordering::SeqCst),
        1,
        "publish_and_wait must return after the async dl listener finished"
    );
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn shutdown_drains_in_progress_async_dead_letter_listener() {
    let bus = EventBus::builder().build().expect("valid config");
    let started = Arc::new(Notify::new());
    let started_clone = Arc::clone(&started);
    let done = Arc::new(AtomicUsize::new(0));
    let done_clone = Arc::clone(&done);
    let _ = bus
        .subscribe_dead_letters(move |_: DeadLetter, _: EventBus| {
            let started = Arc::clone(&started_clone);
            let done = Arc::clone(&done_clone);
            async move {
                started.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                done.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe async dl");
    let _ = bus.subscribe(AlwaysFailAsync).expect("subscribe");

    bus.publish(Alert("drain".into())).await.expect("publish");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("async dl listener must start");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(done.load(Ordering::SeqCst), 1, "shutdown must drain the in-progress async dl listener");
}

#[test]
fn dead_letter_event_name_is_the_public_path() {
    // stats keys, logs and metric labels use this name; it must not leak an internal module.
    assert_eq!(std::any::type_name::<DeadLetter>(), "jaeb::DeadLetter");
}

// ── DeadLetter::permanent ────────────────────────────────────────────────────

#[derive(Clone)]
struct PermanentProbe;

fn reject_all(_: &(dyn std::error::Error + Send + Sync)) -> bool {
    false
}

/// Publish one `PermanentProbe` to an always-failing async listener and return its dead letter.
async fn dead_letter_for(policy: SubscriptionPolicy, fail: fn() -> HandlerResult) -> DeadLetter {
    let bus = EventBus::builder().build().expect("valid config");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DeadLetter>();
    let _dl = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _bus: &EventBus| -> HandlerResult {
            tx.send(dl.clone()).expect("receiver alive");
            Ok(())
        })
        .expect("subscribe dead letters");
    let _sub = bus
        .subscribe_with_policy(move |_: PermanentProbe, _bus: EventBus| async move { fail() }, policy)
        .expect("subscribe");
    bus.publish(PermanentProbe).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    rx.recv().await.expect("dead letter")
}

fn fast_retries(n: usize) -> SubscriptionPolicy {
    SubscriptionPolicy::default()
        .with_max_retries(n)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(1)))
}

#[tokio::test]
async fn dead_letter_permanent_flag() {
    let non_retryable = dead_letter_for(fast_retries(3), || Err(jaeb::non_retryable("declined"))).await;
    assert!(non_retryable.permanent, "NonRetryable is permanent");
    assert_eq!(non_retryable.attempts, 1);
    assert_eq!(non_retryable.error.to_string(), "declined", "error stays the unwrapped inner error");

    let rejected = dead_letter_for(fast_retries(3).with_retry_if(reject_all), || Err("nope".into())).await;
    assert!(rejected.permanent, "a retry_if rejection is permanent");
    assert_eq!(rejected.attempts, 1);

    let panicked = dead_letter_for(fast_retries(3), || panic!("bug")).await;
    assert!(panicked.permanent, "a panic is permanent");

    let exhausted = dead_letter_for(fast_retries(1), || Err("flaky".into())).await;
    assert!(!exhausted.permanent, "running out of retries is not permanent");
    assert_eq!(exhausted.attempts, 2);

    let no_retries = dead_letter_for(fast_retries(0), || Err("flaky".into())).await;
    assert!(!no_retries.permanent, "max_retries = 0 on a retryable error is not permanent");
}

#[tokio::test]
async fn subscribe_with_policy_on_dead_letter_forces_dead_letter_off() {
    let bus = EventBus::builder().build().expect("valid config");
    let _dl = bus
        .subscribe_with_policy::<DeadLetter, _, _>(
            |_: DeadLetter, _: EventBus| async { Ok(()) },
            SubscriptionPolicy::default().with_order(-5).with_dead_letter(true),
        )
        .expect("subscribe dead-letter listener");
    let stats = bus.stats();
    let policy = stats.listeners_for::<DeadLetter>()[0].policy;
    assert_eq!(policy.order, -5);
    assert!(!policy.dead_letter, "a dead-letter listener never emits dead letters");
}
