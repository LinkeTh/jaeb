use std::sync::Arc;
use std::sync::Mutex;

use jaeb::{DeadLetter, EventBus, EventBusError, EventHandler, HandlerResult, SyncEventHandler};
use tokio::sync::Notify;

// ── Event types ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Task(#[allow(dead_code)] String);

// ── Handlers ─────────────────────────────────────────────────────────

struct NamedSyncHandler;

impl SyncEventHandler<Task> for NamedSyncHandler {
    fn handle(&self, _event: &Task, _bus: &EventBus) -> HandlerResult {
        Err("named sync handler fails".into())
    }

    fn name(&self) -> Option<&'static str> {
        Some("audit-logger")
    }
}

struct NamedAsyncHandler;

impl EventHandler<Task> for NamedAsyncHandler {
    async fn handle(&self, _event: &Task, _bus: &EventBus) -> HandlerResult {
        Err("named async handler fails".into())
    }

    fn name(&self) -> Option<&'static str> {
        Some("async-worker")
    }
}

struct UnnamedSyncHandler;

impl SyncEventHandler<Task> for UnnamedSyncHandler {
    fn handle(&self, _event: &Task, _bus: &EventBus) -> HandlerResult {
        Err("unnamed handler fails".into())
    }
}

struct SuccessfulNamedHandler;

impl SyncEventHandler<Task> for SuccessfulNamedHandler {
    fn handle(&self, _event: &Task, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }

    fn name(&self) -> Option<&'static str> {
        Some("success-handler")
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

// ── Tests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn named_sync_handler_appears_in_handler_failed() {
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus.subscribe(NamedSyncHandler).expect("subscribe");

    let err = bus.publish(Task("test".into())).await.expect_err("sync failure propagates");
    assert!(
        matches!(
            err,
            EventBusError::HandlerFailed {
                handler_name: Some("audit-logger"),
                ..
            }
        ),
        "got {err:?}"
    );
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn named_async_handler_appears_in_dead_letter() {
    let bus = EventBus::builder().build().expect("valid config");
    let letters: Arc<Mutex<Vec<DeadLetter>>> = Arc::default();

    let _ = bus
        .subscribe_dead_letters(DeadLetterCollector {
            letters: Arc::clone(&letters),
            notify: Arc::new(Notify::new()),
        })
        .expect("subscribe dead letters");

    let _ = bus.subscribe(NamedAsyncHandler).expect("subscribe");

    bus.publish(Task("test".into())).await.expect("publish");

    // Shutdown drains in-flight async tasks and delivers dead letters directly.
    bus.shutdown().await.expect("shutdown");

    let guard = letters.lock().unwrap();
    assert_eq!(guard.len(), 1);
    assert_eq!(guard[0].handler_name, Some("async-worker"));
}

#[tokio::test]
async fn unnamed_handler_defaults_to_type_name() {
    let bus = EventBus::builder().build().expect("valid config");
    let _ = bus.subscribe(UnnamedSyncHandler).expect("subscribe");

    let err = bus.publish(Task("test".into())).await.expect_err("sync failure propagates");
    assert!(
        matches!(
            err,
            EventBusError::HandlerFailed {
                handler_name: Some("UnnamedSyncHandler"),
                ..
            }
        ),
        "got {err:?}"
    );
    bus.shutdown().await.expect("shutdown");
}

// ── Subscription / SubscriptionGuard name query tests ───────────────

#[tokio::test]
async fn subscription_name_returns_handler_name() {
    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus.subscribe(SuccessfulNamedHandler).expect("subscribe");
    assert_eq!(sub.name(), Some("success-handler"), "Subscription should expose the handler name");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn subscription_name_defaults_to_type_name() {
    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus.subscribe(UnnamedSyncHandler).expect("subscribe");
    assert_eq!(sub.name(), Some("UnnamedSyncHandler"), "a handler without name() is named after its type");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn subscription_guard_preserves_name() {
    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus.subscribe(SuccessfulNamedHandler).expect("subscribe");
    let mut guard = sub.into_guard();
    assert_eq!(guard.name(), Some("success-handler"), "guard should expose the handler name");
    guard.disarm();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn middleware_subscription_name_is_none() {
    use jaeb::{Middleware, MiddlewareDecision};
    use std::any::Any;

    struct PassThrough;
    impl Middleware for PassThrough {
        async fn process(&self, _event_name: &str, _event: &(dyn Any + Send + Sync)) -> MiddlewareDecision {
            MiddlewareDecision::Continue
        }
    }

    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus.add_middleware(PassThrough).expect("add_middleware");
    assert_eq!(sub.name(), None, "middleware subscriptions should have no name");
    bus.shutdown().await.expect("shutdown");
}

#[derive(Clone)]
struct Unnamed;

#[tokio::test]
async fn policy_name_names_closure_listener() {
    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus
        .subscribe_with_policy(
            |_: &Unnamed, _: &EventBus| -> HandlerResult { Ok(()) },
            bus.default_policy().with_name("closure-listener"),
        )
        .expect("subscribe");
    assert_eq!(sub.name(), Some("closure-listener"));
    let stats = bus.stats();
    let infos = &stats.subscriptions_by_event[std::any::type_name::<Unnamed>()];
    assert_eq!(infos[0].name, Some("closure-listener"));
}

#[tokio::test]
async fn default_policy_name_is_ignored() {
    let bus = EventBus::builder()
        .default_subscription_policy(jaeb::SubscriptionPolicy::default().with_name("everyone"))
        .build()
        .expect("valid config");
    assert_eq!(bus.default_policy().name, None);
    let sub = bus.subscribe(|_: &Unnamed, _: &EventBus| -> HandlerResult { Ok(()) }).expect("subscribe");
    assert_eq!(sub.name(), None);
}

#[tokio::test]
async fn empty_name_means_no_name() {
    let bus = EventBus::builder().build().expect("valid config");
    let sub = bus
        .subscribe_with_policy(
            |_: &Unnamed, _: &EventBus| -> HandlerResult { Ok(()) },
            bus.default_policy().with_name(""),
        )
        .expect("subscribe");
    assert_eq!(sub.name(), None);
    bus.shutdown().await.expect("shutdown");
}

fn plain_fn_handler(_: &Unnamed, _: &EventBus) -> HandlerResult {
    Ok(())
}

#[tokio::test]
async fn fn_item_is_named_and_closures_are_not() {
    let bus = EventBus::builder().build().expect("valid config");
    let by_fn = bus.subscribe(plain_fn_handler).expect("subscribe fn item");
    assert_eq!(by_fn.name(), Some("plain_fn_handler"));
    let by_closure = bus
        .subscribe(|_: &Unnamed, _: &EventBus| -> HandlerResult { Ok(()) })
        .expect("subscribe closure");
    assert_eq!(by_closure.name(), None);
    type BoxedHandler = Box<dyn Fn(&Unnamed, &EventBus) -> HandlerResult + Send + Sync>;
    let boxed: BoxedHandler = Box::new(|_, _| Ok(()));
    assert_eq!(bus.subscribe(boxed).expect("subscribe boxed closure").name(), None);
    bus.shutdown().await.expect("shutdown");
}
