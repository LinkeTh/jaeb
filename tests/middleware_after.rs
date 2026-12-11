//! Middleware `after` hooks: run once the dispatch ends, in reverse order, for every middleware that let the event through.

use std::sync::{Arc, Mutex};

use jaeb::{DeadLetter, EventBus, EventBusError, HandlerResult, Middleware, MiddlewareDecision, PublishOutcome, SyncMiddleware};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

#[derive(Clone)]
struct Order {
    id: u64,
}

type Log = Arc<Mutex<Vec<String>>>;

fn describe(outcome: &PublishOutcome<'_>) -> String {
    let result = match outcome.result {
        Ok(()) => "ok".to_string(),
        Err(EventBusError::HandlerFailed(_)) => "handler_failed".to_string(),
        Err(EventBusError::MiddlewareRejected { reason, .. }) => format!("rejected({reason})"),
        Err(other) => format!("{other:?}"),
    };
    format!("{result} spawned={}", outcome.async_spawned)
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("lock log").clone()
}

/// Global sync middleware: `reject` makes `process` reject, `panic_after` makes `after` panic.
struct GlobalSync {
    name: &'static str,
    log: Log,
    reject: bool,
    panic_after: bool,
}

impl GlobalSync {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: Arc::clone(log),
            reject: false,
            panic_after: false,
        }
    }
}

impl SyncMiddleware<jaeb::AnyEvent> for GlobalSync {
    fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        if self.reject {
            MiddlewareDecision::Reject(self.name.to_string())
        } else {
            MiddlewareDecision::Continue
        }
    }

    fn after(&self, _event: &jaeb::AnyEvent, outcome: &PublishOutcome<'_>) {
        if self.panic_after {
            panic!("after of {} panicked", self.name);
        }
        self.log.lock().expect("lock log").push(format!("{} {}", self.name, describe(outcome)));
    }
}

struct GlobalAsync(&'static str, Log);

impl Middleware<jaeb::AnyEvent> for GlobalAsync {
    async fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        tokio::task::yield_now().await;
        MiddlewareDecision::Continue
    }

    fn after(&self, _event: &jaeb::AnyEvent, outcome: &PublishOutcome<'_>) {
        self.1.lock().expect("lock log").push(format!("{} {}", self.0, describe(outcome)));
    }
}

/// Typed middleware: logs the order id it receives as `&Order`.
struct TypedSync(&'static str, Log);

impl SyncMiddleware<Order> for TypedSync {
    fn process(&self, _event: &Order) -> MiddlewareDecision {
        MiddlewareDecision::Continue
    }

    fn after(&self, event: &Order, outcome: &PublishOutcome<'_>) {
        self.1
            .lock()
            .expect("lock log")
            .push(format!("{} id={} {}", self.0, event.id, describe(outcome)));
    }
}

struct TypedAsync(&'static str, Log);

impl Middleware<Order> for TypedAsync {
    async fn process(&self, _event: &Order) -> MiddlewareDecision {
        tokio::task::yield_now().await;
        MiddlewareDecision::Continue
    }

    fn after(&self, event: &Order, outcome: &PublishOutcome<'_>) {
        self.1
            .lock()
            .expect("lock log")
            .push(format!("{} id={} {}", self.0, event.id, describe(outcome)));
    }
}

#[tokio::test]
async fn after_sees_ok_and_async_spawned_count() {
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("g", &log)).expect("add middleware");
    for _ in 0..2 {
        bus.subscribe::<Order, _, _>(|_: Order, _: EventBus| async move { HandlerResult::Ok(()) })
            .expect("subscribe async");
    }
    bus.subscribe::<Order, _, _>(|_: &Order, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe sync");

    bus.publish(Order { id: 1 }).await.expect("publish");

    assert_eq!(entries(&log), ["g ok spawned=2"]);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn after_runs_in_reverse_order_across_global_and_typed() {
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("g1", &log)).expect("add g1");
    bus.add_middleware(GlobalAsync("g2", Arc::clone(&log))).expect("add g2");
    bus.add_middleware::<Order, _, _>(TypedSync("t1", Arc::clone(&log))).expect("add t1");
    bus.add_middleware::<Order, _, _>(TypedAsync("t2", Arc::clone(&log))).expect("add t2");
    bus.subscribe::<Order, _, _>(|_: &Order, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe");

    bus.publish(Order { id: 7 }).await.expect("publish");

    assert_eq!(
        entries(&log),
        ["t2 id=7 ok spawned=0", "t1 id=7 ok spawned=0", "g2 ok spawned=0", "g1 ok spawned=0"]
    );
}

#[tokio::test]
async fn after_sees_terminal_sync_listener_failure() {
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware::<Order, _, _>(TypedSync("t", Arc::clone(&log)))
        .expect("add middleware");
    bus.subscribe::<Order, _, _>(|_: &Order, _: &EventBus| -> HandlerResult { Err("boom".into()) })
        .expect("subscribe");
    // Never reached: the sync failure stops the walk, so it is not counted as spawned.
    bus.subscribe_with_policy::<Order, _, _>(
        |_: Order, _: EventBus| async move { HandlerResult::Ok(()) },
        jaeb::SubscriptionPolicy::default().with_order(1),
    )
    .expect("subscribe async");

    let err = bus.publish(Order { id: 3 }).await.expect_err("sync listener fails");

    assert!(matches!(err, EventBusError::HandlerFailed(_)), "got {err:?}");
    assert_eq!(entries(&log), ["t id=3 handler_failed spawned=0"]);
}

#[tokio::test]
async fn rejecting_middleware_and_later_ones_get_no_after() {
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("first", &log)).expect("add first");
    bus.add_middleware(GlobalSync {
        reject: true,
        ..GlobalSync::new("rejecter", &log)
    })
    .expect("add rejecter");
    bus.add_middleware::<Order, _, _>(TypedSync("later", Arc::clone(&log)))
        .expect("add later");

    let err = bus.publish(Order { id: 1 }).await.expect_err("rejected");

    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }), "got {err:?}");
    assert_eq!(entries(&log), ["first rejected(rejecter) spawned=0"]);
}

#[tokio::test]
async fn panicking_middleware_gets_no_after_but_earlier_ones_do() {
    struct Panics;
    impl SyncMiddleware<jaeb::AnyEvent> for Panics {
        fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
            panic!("process panicked")
        }

        fn after(&self, _event: &jaeb::AnyEvent, _outcome: &PublishOutcome<'_>) {
            unreachable!("a panicking middleware gets no after");
        }
    }

    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("first", &log)).expect("add first");
    bus.add_middleware(Panics).expect("add panicking");

    let err = bus.publish(Order { id: 1 }).await.expect_err("middleware panicked");

    assert!(matches!(err, EventBusError::MiddlewarePanicked { .. }), "got {err:?}");
    let entries = entries(&log);
    assert_eq!(entries.len(), 1, "got {entries:?}");
    assert!(entries[0].starts_with("first MiddlewarePanicked"), "got {entries:?}");
}

type Captured = Arc<Mutex<Vec<(Level, String, String)>>>;

struct Capture(Captured);

#[derive(Default)]
struct FieldVisitor {
    message: String,
    fields: String,
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push_str(&format!("{}={value:?} ", field.name()));
        }
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        self.0
            .lock()
            .expect("lock captured")
            .push((*event.metadata().level(), visitor.message, visitor.fields));
    }
}

// current_thread: the hooks run inline in the publishing task, under the thread-local subscriber.
#[tokio::test(flavor = "current_thread")]
async fn panicking_after_is_logged_and_does_not_stop_other_hooks() {
    let captured = Captured::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(Arc::clone(&captured))));
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("first", &log)).expect("add first");
    bus.add_middleware(GlobalSync {
        panic_after: true,
        ..GlobalSync::new("second", &log)
    })
    .expect("add second");
    bus.subscribe::<Order, _, _>(|_: &Order, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe");

    bus.publish(Order { id: 1 }).await.expect("an after panic never changes the result");

    assert_eq!(entries(&log), ["first ok spawned=0"]);
    let captured = captured.lock().expect("lock captured");
    assert!(
        captured.iter().any(|(level, message, fields)| *level == Level::ERROR
            && message == "middleware.after_panicked"
            && fields.contains("after of second panicked")
            && fields.contains("Order")),
        "expected middleware.after_panicked, got {captured:?}"
    );
}

#[tokio::test]
async fn closure_middleware_keeps_compiling_with_default_after() {
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(|_: &jaeb::AnyEvent| MiddlewareDecision::Continue)
        .expect("add closure middleware");
    bus.add_middleware::<Order, _, _>(|_: &Order| MiddlewareDecision::Continue)
        .expect("add typed closure middleware");
    bus.subscribe::<Order, _, _>(|_: &Order, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe");

    bus.publish(Order { id: 1 }).await.expect("publish");
}

struct DeadLetterAfter(Log);

impl SyncMiddleware<DeadLetter> for DeadLetterAfter {
    fn process(&self, _event: &DeadLetter) -> MiddlewareDecision {
        MiddlewareDecision::Continue
    }

    fn after(&self, event: &DeadLetter, outcome: &PublishOutcome<'_>) {
        self.0
            .lock()
            .expect("lock log")
            .push(format!("dead_letter attempts={} {}", event.attempts, describe(outcome)));
    }
}

// current_thread: the spawned listener cannot fail (and dead-letter) before the publish's own after hooks ran.
#[tokio::test(flavor = "current_thread")]
async fn dead_letter_typed_middleware_gets_after_and_global_does_not() {
    let log = Log::default();
    let bus = EventBus::builder().build().expect("valid config");
    bus.add_middleware(GlobalSync::new("global", &log)).expect("add global");
    bus.add_middleware::<DeadLetter, _, _>(DeadLetterAfter(Arc::clone(&log)))
        .expect("add dead-letter middleware");
    bus.subscribe::<Order, _, _>(|_: Order, _: EventBus| async move { HandlerResult::Err("boom".into()) })
        .expect("subscribe");
    bus.subscribe_dead_letters(|_: &DeadLetter, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe dead letters");

    // Waits for the async listener, including its dead-letter delivery.
    let err = bus.publish_and_wait(Order { id: 1 }).await.expect_err("async listener fails");

    assert!(matches!(err, EventBusError::AsyncHandlersFailed { .. }), "got {err:?}");
    // The publish's own after ran when its dispatch ended, before the async listener failed.
    assert_eq!(entries(&log), ["global ok spawned=1", "dead_letter attempts=1 ok spawned=0"]);
}

/// +1 in `process`, -1 in `after`: a gauge of publishes in flight; also counts cancelled outcomes.
struct Gauge {
    in_flight: Arc<std::sync::atomic::AtomicI64>,
    cancelled: Arc<std::sync::atomic::AtomicUsize>,
}

impl SyncMiddleware<jaeb::AnyEvent> for Gauge {
    fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        self.in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        MiddlewareDecision::Continue
    }

    fn after(&self, _event: &jaeb::AnyEvent, outcome: &PublishOutcome<'_>) {
        self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if outcome.cancelled {
            assert!(outcome.result.is_ok(), "a cancelled outcome carries Ok(())");
            self.cancelled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[tokio::test]
async fn cancelled_publish_still_calls_after_once() {
    use std::sync::atomic::Ordering::SeqCst;
    let in_flight = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let cancelled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bus = EventBus::builder().build().expect("build bus");
    bus.add_middleware(Gauge {
        in_flight: Arc::clone(&in_flight),
        cancelled: Arc::clone(&cancelled),
    })
    .expect("add middleware");
    let release = Arc::new(tokio::sync::Notify::new());
    let _sub = bus
        .subscribe_with_policy(
            {
                let release = Arc::clone(&release);
                move |_: Order, _: EventBus| {
                    let release = Arc::clone(&release);
                    async move {
                        release.notified().await;
                        Ok(())
                    }
                }
            },
            jaeb::SubscriptionPolicy::default().with_max_concurrent(1),
        )
        .expect("subscribe");

    bus.publish(Order { id: 1 }).await.expect("first publish takes the slot");
    assert_eq!(in_flight.load(SeqCst), 0, "a completed publish calls after once");
    // The second publish waits for the full slot (WhenFull::Wait); the caller gives up.
    let timed_out = tokio::time::timeout(std::time::Duration::from_millis(50), bus.publish(Order { id: 2 })).await;
    assert!(timed_out.is_err(), "publish should still wait for the slot");
    assert_eq!(in_flight.load(SeqCst), 0, "the cancelled publish got its after");
    assert_eq!(cancelled.load(SeqCst), 1, "exactly one cancelled outcome");

    release.notify_one();
    bus.shutdown().await.expect("shutdown");
    assert_eq!(in_flight.load(SeqCst), 0);
    assert_eq!(cancelled.load(SeqCst), 1);
}
