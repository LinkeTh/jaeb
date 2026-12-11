//! Tests for the middleware / interceptor pipeline.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult, Middleware, MiddlewareDecision, SyncEventHandler, SyncMiddleware};

#[derive(Clone)]
struct Ping;

#[derive(Clone)]
struct Pong;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct AllowAll;
impl SyncMiddleware<jaeb::AnyEvent> for AllowAll {
    fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        MiddlewareDecision::Continue
    }
}

struct RejectAll(String);
impl SyncMiddleware<jaeb::AnyEvent> for RejectAll {
    fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        MiddlewareDecision::Reject(self.0.clone())
    }
}

struct NamedReject(&'static str, &'static str);
impl SyncMiddleware<jaeb::AnyEvent> for NamedReject {
    fn process(&self, event: &jaeb::AnyEvent) -> MiddlewareDecision {
        if event.name() == self.0 {
            MiddlewareDecision::Reject(self.1.to_string())
        } else {
            MiddlewareDecision::Continue
        }
    }
}

struct Counter(Arc<AtomicUsize>);

impl SyncEventHandler<Ping> for Counter {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct PongCounter(Arc<AtomicUsize>);

impl SyncEventHandler<Pong> for PongCounter {
    fn handle(&self, _event: &Pong, _bus: &EventBus) -> HandlerResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct OrderTracker {
    id: &'static str,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl SyncMiddleware<jaeb::AnyEvent> for OrderTracker {
    fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        self.log.lock().unwrap().push(self.id);
        MiddlewareDecision::Continue
    }
}

struct AsyncOrderTracker {
    id: &'static str,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Middleware<jaeb::AnyEvent> for AsyncOrderTracker {
    async fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
        self.log.lock().unwrap().push(self.id);
        MiddlewareDecision::Continue
    }
}

struct TypedPingCounter(Arc<AtomicUsize>);

impl SyncMiddleware<Ping> for TypedPingCounter {
    fn process(&self, _event: &Ping) -> MiddlewareDecision {
        self.0.fetch_add(1, Ordering::SeqCst);
        MiddlewareDecision::Continue
    }
}

struct TypedSyncReject(&'static str);

impl SyncMiddleware<Ping> for TypedSyncReject {
    fn process(&self, _event: &Ping) -> MiddlewareDecision {
        MiddlewareDecision::Reject(self.0.to_string())
    }
}

struct TypedAsyncReject(&'static str);

impl Middleware<Ping> for TypedAsyncReject {
    async fn process(&self, _event: &Ping) -> MiddlewareDecision {
        MiddlewareDecision::Reject(self.0.to_string())
    }
}

struct TypedSyncOrderTracker {
    id: &'static str,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl SyncMiddleware<Ping> for TypedSyncOrderTracker {
    fn process(&self, _event: &Ping) -> MiddlewareDecision {
        self.log.lock().unwrap().push(self.id);
        MiddlewareDecision::Continue
    }
}

struct TypedAsyncOrderTracker {
    id: &'static str,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

struct AlwaysFailPing;

impl SyncEventHandler<Ping> for AlwaysFailPing {
    fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Err("sync failure".into())
    }
}

struct AlwaysFailPingAsync;

impl EventHandler<Ping> for AlwaysFailPingAsync {
    async fn handle(&self, _event: &Ping, _bus: &EventBus) -> HandlerResult {
        Err("async failure".into())
    }
}

struct DeadLetterCounter {
    count: Arc<AtomicUsize>,
}

impl SyncEventHandler<jaeb::DeadLetter> for DeadLetterCounter {
    fn handle(&self, _event: &jaeb::DeadLetter, _bus: &EventBus) -> HandlerResult {
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Middleware<Ping> for TypedAsyncOrderTracker {
    async fn process(&self, _event: &Ping) -> MiddlewareDecision {
        self.log.lock().unwrap().push(self.id);
        MiddlewareDecision::Continue
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn middleware_continues_handlers_fire() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _mw = bus.add_middleware(AllowAll).expect("add middleware");
    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    bus.publish(Ping).await.expect("publish should succeed");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(count.load(Ordering::SeqCst), 1, "handler should have fired");
}

#[tokio::test]
async fn middleware_rejects_handlers_do_not_fire() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _mw = bus.add_middleware(RejectAll("blocked".into())).expect("add middleware");
    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    let err = bus.publish(Ping).await.unwrap_err();
    assert!(
        matches!(err, EventBusError::MiddlewareRejected { ref reason, .. } if reason == "blocked"),
        "expected MiddlewareRejected, got: {err:?}"
    );

    bus.shutdown().await.expect("shutdown");
    assert_eq!(count.load(Ordering::SeqCst), 0, "handler should NOT have fired");
}

#[tokio::test]
async fn middleware_ordering_fifo() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
    let count = Arc::new(AtomicUsize::new(0));

    let _mw1 = bus
        .add_middleware(OrderTracker {
            id: "first",
            log: Arc::clone(&log),
        })
        .expect("add middleware 1");

    let _mw2 = bus
        .add_middleware(OrderTracker {
            id: "second",
            log: Arc::clone(&log),
        })
        .expect("add middleware 2");

    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, vec!["first", "second"], "middlewares should execute in FIFO order");
    assert_eq!(count.load(Ordering::SeqCst), 1, "handler should have fired");
}

#[tokio::test]
async fn middleware_removal() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let mw_sub = bus.add_middleware(RejectAll("blocked".into())).expect("add middleware");
    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    // Should be rejected.
    let err = bus.publish(Ping).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }));

    // Remove the middleware.
    let removed = mw_sub.unsubscribe().expect("unsubscribe middleware");
    assert!(removed, "middleware should have been found and removed");

    // Now publish should succeed.
    bus.publish(Ping).await.expect("publish after removal");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(count.load(Ordering::SeqCst), 1, "handler should fire after middleware removed");
}

#[tokio::test]
async fn middleware_with_downcast() {
    #[derive(Clone)]
    struct ImportantEvent(u32);

    #[derive(Clone)]
    struct IgnoredEvent;

    struct OnlyAllowImportant;
    impl SyncMiddleware<jaeb::AnyEvent> for OnlyAllowImportant {
        fn process(&self, event: &jaeb::AnyEvent) -> MiddlewareDecision {
            if let Some(e) = event.downcast_ref::<ImportantEvent>()
                && e.0 > 10
            {
                return MiddlewareDecision::Reject("value too high".into());
            }
            MiddlewareDecision::Continue
        }
    }

    let bus = EventBus::builder().build().expect("valid config");
    let _mw = bus.add_middleware(OnlyAllowImportant).expect("add middleware");

    // ImportantEvent(5) should pass.
    bus.publish(ImportantEvent(5)).await.expect("low value should pass");

    // ImportantEvent(20) should be rejected.
    let err = bus.publish(ImportantEvent(20)).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "value too high"));

    // IgnoredEvent should pass (not an ImportantEvent, middleware says Continue).
    bus.publish(IgnoredEvent).await.expect("ignored event should pass");

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn async_middleware_works() {
    struct AsyncAllow;
    impl Middleware<jaeb::AnyEvent> for AsyncAllow {
        async fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
            // Simulate async work
            tokio::task::yield_now().await;
            MiddlewareDecision::Continue
        }
    }

    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _mw = bus.add_middleware(AsyncAllow).expect("add async middleware");
    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(count.load(Ordering::SeqCst), 1, "handler should have fired through async middleware");
}

#[tokio::test]
async fn async_middleware_rejects() {
    struct AsyncReject;
    impl Middleware<jaeb::AnyEvent> for AsyncReject {
        async fn process(&self, _event: &jaeb::AnyEvent) -> MiddlewareDecision {
            MiddlewareDecision::Reject("async rejection".into())
        }
    }

    let bus = EventBus::builder().build().expect("valid config");
    let _mw = bus.add_middleware(AsyncReject).expect("add async middleware");

    let err = bus.publish(Ping).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "async rejection"));

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn typed_middleware_runs_for_matching_event_only() {
    let bus = EventBus::builder().build().expect("valid config");
    let typed_hits = Arc::new(AtomicUsize::new(0));
    let ping_count = Arc::new(AtomicUsize::new(0));
    let pong_count = Arc::new(AtomicUsize::new(0));

    let _typed = bus
        .add_middleware::<Ping, _, _>(TypedPingCounter(Arc::clone(&typed_hits)))
        .expect("add typed middleware");

    let _ping = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&ping_count))).expect("subscribe ping");
    let _pong = bus.subscribe::<Pong, _, _>(PongCounter(Arc::clone(&pong_count))).expect("subscribe pong");

    bus.publish(Ping).await.expect("publish ping");
    bus.publish(Pong).await.expect("publish pong");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(typed_hits.load(Ordering::SeqCst), 1, "typed middleware should only run for Ping");
    assert_eq!(ping_count.load(Ordering::SeqCst), 1, "Ping handler should fire");
    assert_eq!(pong_count.load(Ordering::SeqCst), 1, "Pong handler should fire");
}

#[tokio::test]
async fn typed_sync_middleware_rejects_before_handlers() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _typed = bus
        .add_middleware::<Ping, _, _>(TypedSyncReject("typed sync reject"))
        .expect("add typed middleware");

    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    let err = bus.publish(Ping).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "typed sync reject"));

    bus.shutdown().await.expect("shutdown");
    assert_eq!(count.load(Ordering::SeqCst), 0, "handler should not fire after typed sync rejection");
}

#[tokio::test]
async fn typed_async_middleware_rejects_before_handlers() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let _typed = bus
        .add_middleware::<Ping, _, _>(TypedAsyncReject("typed async reject"))
        .expect("add typed middleware");

    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    let err = bus.publish(Ping).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "typed async reject"));

    bus.shutdown().await.expect("shutdown");
    assert_eq!(count.load(Ordering::SeqCst), 0, "handler should not fire after typed async rejection");
}

#[tokio::test]
async fn typed_middleware_runs_after_global_middleware_in_order() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));

    let _global_sync = bus
        .add_middleware(OrderTracker {
            id: "global-sync",
            log: Arc::clone(&log),
        })
        .expect("add global sync middleware");

    let _global_async = bus
        .add_middleware(AsyncOrderTracker {
            id: "global-async",
            log: Arc::clone(&log),
        })
        .expect("add global async middleware");

    let _typed_sync = bus
        .add_middleware::<Ping, _, _>(TypedSyncOrderTracker {
            id: "typed-sync",
            log: Arc::clone(&log),
        })
        .expect("add typed sync middleware");

    let _typed_async = bus
        .add_middleware::<Ping, _, _>(TypedAsyncOrderTracker {
            id: "typed-async",
            log: Arc::clone(&log),
        })
        .expect("add typed async middleware");

    let handler_log = Arc::clone(&log);
    let _sub = bus
        .subscribe::<Ping, _, _>(move |_event: &Ping, _bus: &EventBus| {
            handler_log.lock().unwrap().push("handler");
            Ok(())
        })
        .expect("subscribe handler");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, vec!["global-sync", "global-async", "typed-sync", "typed-async", "handler"]);
}

#[tokio::test]
async fn typed_middleware_ordering_fifo() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));

    let _typed_a = bus
        .add_middleware::<Ping, _, _>(TypedSyncOrderTracker {
            id: "typed-a",
            log: Arc::clone(&log),
        })
        .expect("add typed middleware a");

    let _typed_b = bus
        .add_middleware::<Ping, _, _>(TypedSyncOrderTracker {
            id: "typed-b",
            log: Arc::clone(&log),
        })
        .expect("add typed middleware b");

    let handler_log = Arc::clone(&log);
    let _sub = bus
        .subscribe::<Ping, _, _>(move |_event: &Ping, _bus: &EventBus| {
            handler_log.lock().unwrap().push("handler");
            Ok(())
        })
        .expect("subscribe handler");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, vec!["typed-a", "typed-b", "handler"], "typed middlewares should run FIFO");
}

#[tokio::test]
async fn typed_middleware_removal() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));

    let typed_sub = bus
        .add_middleware::<Ping, _, _>(TypedSyncReject("typed blocked"))
        .expect("add typed middleware");

    let _sub = bus.subscribe::<Ping, _, _>(Counter(Arc::clone(&count))).expect("subscribe");

    let err = bus.publish(Ping).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "typed blocked"));

    let removed = typed_sub.unsubscribe().expect("unsubscribe typed middleware");
    assert!(removed, "typed middleware should be removed");

    bus.publish(Ping).await.expect("publish after typed middleware removal");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(count.load(Ordering::SeqCst), 1, "handler should fire once middleware is removed");
}

#[tokio::test]
async fn sync_only_fast_path_preserves_pipeline_and_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
    let dead_letters = Arc::new(AtomicUsize::new(0));

    let _dl = bus
        .subscribe_dead_letters(DeadLetterCounter {
            count: Arc::clone(&dead_letters),
        })
        .expect("subscribe dead letters");

    let _global_sync = bus
        .add_middleware(OrderTracker {
            id: "global-sync",
            log: Arc::clone(&log),
        })
        .expect("add global sync middleware");

    let _typed_sync = bus
        .add_middleware::<Ping, _, _>(TypedSyncOrderTracker {
            id: "typed-sync",
            log: Arc::clone(&log),
        })
        .expect("add typed sync middleware");

    let handler_log = Arc::clone(&log);
    let _sub = bus
        .subscribe::<Ping, _, _>(move |_event: &Ping, _bus: &EventBus| {
            handler_log.lock().unwrap().push("handler");
            Ok(())
        })
        .expect("subscribe sync handler");

    let _failing = bus.subscribe::<Ping, _, _>(AlwaysFailPing).expect("subscribe failing handler");

    let err = bus.publish(Ping).await.expect_err("sync failure propagates");
    assert!(matches!(err, EventBusError::HandlerFailed(_)), "got {err:?}");
    bus.shutdown().await.expect("shutdown");

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, ["global-sync", "typed-sync", "handler"]);
    assert_eq!(dead_letters.load(Ordering::SeqCst), 0, "sync failures do not produce dead letters");
}

#[tokio::test]
async fn dead_letter_delivery_skips_global_middleware() {
    let bus = EventBus::builder().build().expect("valid config");
    let log = Arc::new(std::sync::Mutex::new(Vec::<&str>::new()));
    let dead_letters = Arc::new(AtomicUsize::new(0));

    let _dl = bus
        .subscribe_dead_letters(DeadLetterCounter {
            count: Arc::clone(&dead_letters),
        })
        .expect("subscribe dead letters");

    let _mw = bus
        .add_middleware(OrderTracker {
            id: "global-sync",
            log: Arc::clone(&log),
        })
        .expect("add global middleware");

    let _failing = bus.subscribe::<Ping, _, _>(AlwaysFailPingAsync).expect("subscribe failing handler");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    let entries = log.lock().unwrap().clone();
    assert_eq!(entries, vec!["global-sync"], "only the Ping publish passes global middleware");
    assert_eq!(dead_letters.load(Ordering::SeqCst), 1);
}

struct RejectDeadLetter;

impl SyncMiddleware<jaeb::DeadLetter> for RejectDeadLetter {
    fn process(&self, _event: &jaeb::DeadLetter) -> MiddlewareDecision {
        MiddlewareDecision::Reject("no dead letters".into())
    }
}

#[tokio::test]
async fn global_middleware_cannot_reject_dead_letter_delivery() {
    let bus = EventBus::builder().build().expect("valid config");
    let dead_letters = Arc::new(AtomicUsize::new(0));

    let _dl = bus
        .subscribe_dead_letters(DeadLetterCounter {
            count: Arc::clone(&dead_letters),
        })
        .expect("subscribe dead letters");

    let _mw = bus
        .add_middleware(NamedReject(std::any::type_name::<jaeb::DeadLetter>(), "no dead letters"))
        .expect("add global middleware");

    let _failing = bus.subscribe::<Ping, _, _>(AlwaysFailPingAsync).expect("subscribe failing handler");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(dead_letters.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn typed_middleware_can_reject_dead_letter_delivery() {
    let bus = EventBus::builder().build().expect("valid config");
    let dead_letters = Arc::new(AtomicUsize::new(0));

    let _dl = bus
        .subscribe_dead_letters(DeadLetterCounter {
            count: Arc::clone(&dead_letters),
        })
        .expect("subscribe dead letters");

    let _mw = bus
        .add_middleware::<jaeb::DeadLetter, _, _>(RejectDeadLetter)
        .expect("add typed middleware");

    let _failing = bus.subscribe::<Ping, _, _>(AlwaysFailPingAsync).expect("subscribe failing handler");

    bus.publish(Ping).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(dead_letters.load(Ordering::SeqCst), 0);
}

// ---------------------------------------------------------------------------
// Closure middleware
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sync_closure_middleware_accepts_and_rejects() {
    let bus = EventBus::builder().build().expect("valid config");
    let count = Arc::new(AtomicUsize::new(0));
    let _ = bus.subscribe(Counter(Arc::clone(&count))).expect("subscribe");
    let _ = bus
        .add_middleware(|event: &jaeb::AnyEvent| {
            if event.name().ends_with("Pong") {
                MiddlewareDecision::Reject("no pongs".into())
            } else {
                MiddlewareDecision::Continue
            }
        })
        .expect("add closure middleware");

    bus.publish(Ping).await.expect("ping passes");
    let err = bus.publish(Pong).await.expect_err("pong rejected");
    assert!(
        matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "no pongs"),
        "got {err:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}

#[derive(Clone)]
struct Amount(u64);

#[tokio::test]
async fn typed_sync_closure_middleware_accepts_and_rejects() {
    let bus = EventBus::builder().build().expect("valid config");
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let _ = bus
        .subscribe(move |_: &Amount, _: &EventBus| -> HandlerResult {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .expect("subscribe");
    let _ = bus
        .add_middleware::<Amount, _, _>(|amount: &Amount| {
            if amount.0 > 0 {
                MiddlewareDecision::Continue
            } else {
                MiddlewareDecision::Reject("zero amount".into())
            }
        })
        .expect("add typed closure middleware");

    bus.publish(Amount(5)).await.expect("non-zero passes");
    let err = bus.publish(Amount(0)).await.expect_err("zero rejected");
    assert!(
        matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "zero amount"),
        "got {err:?}"
    );
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Builder-registered middleware
// ---------------------------------------------------------------------------

/// Registers `Counter` for `Ping`; records how many middlewares were installed at registration time.
struct CountingDescriptor {
    count: Arc<AtomicUsize>,
    middlewares_at_register: Arc<std::sync::Mutex<Option<(usize, usize)>>>,
}

impl jaeb::HandlerDescriptor for CountingDescriptor {
    fn register(&self, bus: &EventBus, _deps: &jaeb::Deps) -> Result<jaeb::Subscription, EventBusError> {
        let stats = bus.stats();
        let typed = stats.typed_middlewares.values().sum();
        *self.middlewares_at_register.lock().unwrap() = Some((stats.global_middlewares, typed));
        bus.subscribe(Counter(Arc::clone(&self.count)))
    }
}

#[tokio::test]
async fn builder_middleware_is_installed_before_handlers() {
    let count = Arc::new(AtomicUsize::new(0));
    let at_register = Arc::new(std::sync::Mutex::new(None));
    let bus = EventBus::builder()
        .handler(CountingDescriptor {
            count: Arc::clone(&count),
            middlewares_at_register: Arc::clone(&at_register),
        })
        .middleware(NamedReject(std::any::type_name::<Pong>(), "no pongs"))
        .middleware::<Ping, _, _>(|_: &Ping| MiddlewareDecision::Continue)
        .build()
        .expect("build");

    assert_eq!(
        *at_register.lock().unwrap(),
        Some((1, 1)),
        "builder middleware must be installed before handlers register, even when added after them"
    );
    bus.publish(Ping).await.expect("ping passes");
    let err = bus.publish(Pong).await.expect_err("builder middleware rejects pong");
    assert!(
        matches!(err, EventBusError::MiddlewareRejected { reason: ref r, .. } if r == "no pongs"),
        "got {err:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}

struct TypedAsyncOrder {
    id: &'static str,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Middleware<Ping> for TypedAsyncOrder {
    async fn process(&self, _event: &Ping) -> MiddlewareDecision {
        self.log.lock().unwrap().push(self.id);
        MiddlewareDecision::Continue
    }
}

#[tokio::test]
async fn builder_middleware_runs_in_registration_order_before_later_bus_middleware() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let bus = EventBus::builder()
        .middleware(AsyncOrderTracker {
            id: "async",
            log: Arc::clone(&log),
        })
        .middleware(OrderTracker {
            id: "sync",
            log: Arc::clone(&log),
        })
        .middleware::<Ping, _, _>(TypedAsyncOrder {
            id: "typed-async",
            log: Arc::clone(&log),
        })
        .build()
        .expect("build");
    let _ = bus
        .add_middleware(OrderTracker {
            id: "later",
            log: Arc::clone(&log),
        })
        .expect("add later middleware");

    bus.publish(Ping).await.expect("publish");
    // Global middleware runs before typed middleware; within each group, registration order.
    assert_eq!(*log.lock().unwrap(), ["async", "sync", "later", "typed-async"]);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn rejection_names_the_event() {
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus
        .add_middleware(|_: &jaeb::AnyEvent| MiddlewareDecision::Reject("closed".into()))
        .expect("add middleware");

    let err = bus.publish(Ping).await.expect_err("rejected");
    let EventBusError::MiddlewareRejected { event_name, ref reason, .. } = err else {
        panic!("expected MiddlewareRejected, got {err:?}");
    };
    assert_eq!(event_name, std::any::type_name::<Ping>());
    assert_eq!(reason, "closed");
    assert_eq!(err.to_string(), format!("middleware rejected {event_name}: closed"));
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn async_global_middleware_sees_the_event_as_any_event() {
    struct RejectPings;
    impl Middleware<jaeb::AnyEvent> for RejectPings {
        async fn process(&self, event: &jaeb::AnyEvent) -> MiddlewareDecision {
            tokio::task::yield_now().await;
            match event.downcast_ref::<Ping>() {
                Some(_) => MiddlewareDecision::Reject(format!("{} rejected", event.name())),
                _ => MiddlewareDecision::Continue,
            }
        }
    }

    let bus = EventBus::builder().middleware(RejectPings).build().expect("valid config");
    bus.publish(Pong).await.expect("other types pass");
    let err = bus.publish(Ping).await.expect_err("ping rejected");
    assert!(
        matches!(err, EventBusError::MiddlewareRejected { ref reason, .. } if *reason == format!("{} rejected", std::any::type_name::<Ping>())),
        "got {err:?}"
    );
    bus.shutdown().await.expect("shutdown");
}
