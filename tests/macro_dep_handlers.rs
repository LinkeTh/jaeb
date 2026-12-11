//! Integration tests for `#[handler]` and `#[dead_letter_handler]` with
//! `Dep<T>` parameters.
//!
//! Each test verifies that the macro-generated code correctly resolves
//! dependencies at build time and passes them to the handler function.
#![allow(deprecated)] // the standalone macros are deprecated; still tested until removed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use std::time::Duration;

use jaeb::{DeadLetter, Dep, Deps, EventBus, EventBusError, HandlerError, HandlerResult, SubscriptionPolicy, dead_letter_handler, handler};

// ── Event types ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct OrderEvent {
    #[allow(dead_code)]
    id: u32,
}

// ── Shared counter dep ────────────────────────────────────────────────────────

#[derive(Clone)]
struct Counter(Arc<AtomicUsize>);

impl Counter {
    fn inc(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

// ── Async handler with a single Dep<T> (destructured form) ───────────────────

/// async handler receives an `Arc<Counter>` via `Dep(counter): Dep<Counter>`
#[handler]
async fn async_with_dep(event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    let _ = event;
    counter.inc();
    Ok(())
}

#[tokio::test]
async fn async_handler_with_dep_receives_and_uses_dep() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(AsyncWithDepHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 1 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.get(), 1, "async handler with dep should have incremented the counter");
}

// ── Sync handler with a single Dep<T> (plain identifier form) ────────────────

/// sync handler receives a `Counter` via `counter: Dep<Counter>`
#[handler]
fn sync_with_dep(event: &OrderEvent, counter: Dep<Counter>) -> HandlerResult {
    let _ = event;
    counter.0.inc();
    Ok(())
}

#[tokio::test]
async fn sync_handler_with_dep_receives_and_uses_dep() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(SyncWithDepHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 2 }).await.expect("publish");
    // Sync handlers complete before publish returns, so no sleep needed.

    assert_eq!(counter.get(), 1, "sync handler with dep should have incremented the counter");
}

// ── Multiple Dep<T> params ────────────────────────────────────────────────────

#[derive(Clone)]
struct EventLog(Arc<AtomicUsize>);

#[handler]
async fn multi_dep_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>, Dep(log): Dep<EventLog>) -> HandlerResult {
    counter.inc();
    log.0.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

#[tokio::test]
async fn handler_with_multiple_deps_resolves_all() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let log = EventLog(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(MultiDepHandlerHandler)
        .deps(Deps::new().insert(counter.clone()).insert(log.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 3 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.get(), 1, "counter dep should be incremented");
    assert_eq!(log.0.load(Ordering::SeqCst), 1, "log dep should be incremented");
}

// ── Missing dep causes build() error ─────────────────────────────────────────

#[derive(Clone)]
struct MissingDep;

#[handler]
async fn handler_needing_missing_dep(_event: &OrderEvent, _dep: Dep<MissingDep>) -> HandlerResult {
    Ok(())
}

#[tokio::test]
async fn missing_dep_returns_error_at_build_time() {
    let result = EventBus::builder()
        .handler(HandlerNeedingMissingDepHandler)
        // intentionally NOT inserting MissingDep
        .build();

    match result {
        Err(EventBusError::InvalidConfig {
            error: jaeb::ConfigError::MissingDependency { type_name: name, .. },
            ..
        }) => {
            assert!(name.contains("MissingDep"), "expected MissingDep in error, got: {name}");
        }
        other => panic!("expected MissingDependency, got: {other:?}"),
    }
}

// ── Dep handler with subscription policy ─────────────────────────────────────

#[handler(retries = 1, dead_letter = true)]
async fn failing_dep_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Err(HandlerError::from("intentional failure"))
}

#[dead_letter_handler]
fn dl_catcher(event: &DeadLetter) -> HandlerResult {
    let _ = event;
    Ok(())
}

#[tokio::test]
async fn dep_handler_with_policy_retries_and_emits_dead_letter() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(FailingDepHandlerHandler)
        .dead_letter(DlCatcherHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 4 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown drains retries");

    // retries = 1 → 1 initial attempt + 1 retry = 2 total calls
    assert_eq!(counter.get(), 2, "handler with retries=1 should be called twice (initial + 1 retry)");
}

// ── Unified policy attrs: retries on sync, order on async ─────────────────

#[handler(retries = 1, retry_strategy = "fixed", retry_base_ms = 1)]
fn flaky_sync_dep_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    if counter.get() == 1 { Err("first attempt fails".into()) } else { Ok(()) }
}

#[handler(order = 5)]
async fn ordered_async_handler(_event: &OrderEvent) -> HandlerResult {
    Ok(())
}

#[tokio::test]
async fn sync_handler_macro_supports_retries_and_async_supports_order() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(FlakySyncDepHandlerHandler)
        .handler(OrderedAsyncHandlerHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 5 }).await.expect("publish");
    assert_eq!(counter.get(), 2, "sync handler with retries=1 retries once within publish");
    bus.shutdown().await.expect("shutdown");
}

// ── Policy attrs override only what they name; the rest is `SubscriptionPolicy::default()` ──

#[handler(order = 1)]
async fn ordered_failing_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Err(HandlerError::from("always fails"))
}

#[tokio::test]
async fn policy_attr_keeps_default_dead_letter() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(OrderedFailingHandlerHandler)
        .dead_letter(DlWithDepHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 7 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(
        counter.get(),
        2,
        "order-only handler must keep the default dead_letter = true (one attempt, one dead letter)"
    );
}

// ── `name = ""` opts out of naming at runtime ──────────────────────────────

#[derive(Clone, Debug)]
struct NamingEvent;

#[handler(name = "")]
fn explicitly_unnamed(_event: &NamingEvent) -> HandlerResult {
    Ok(())
}

#[handler]
fn named_after_fn(_event: &NamingEvent) -> HandlerResult {
    Ok(())
}

#[tokio::test]
async fn empty_name_attr_gives_no_name() {
    let bus = EventBus::builder()
        .handler(ExplicitlyUnnamedHandler)
        .handler(NamedAfterFnHandler)
        .build()
        .expect("build should succeed");

    let stats = bus.stats();
    let mut names: Vec<_> = stats.subscriptions_by_event[std::any::type_name::<NamingEvent>()]
        .iter()
        .map(|info| info.name)
        .collect();
    names.sort();
    assert_eq!(names, [None, Some("named_after_fn")], "name = \"\" must not fall back to the struct name");
    bus.shutdown().await.expect("shutdown");
}

// ── dead_letter_handler with Dep<T> ──────────────────────────────────────────

#[dead_letter_handler]
fn dl_with_dep(_event: &DeadLetter, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Ok(())
}

struct AlwaysFails;

impl jaeb::EventHandler<OrderEvent> for AlwaysFails {
    async fn handle(&self, _event: &OrderEvent, _bus: &EventBus) -> HandlerResult {
        Err(HandlerError::from("always fails"))
    }
}

impl jaeb::HandlerDescriptor for AlwaysFails {
    fn register(&self, bus: &EventBus, _deps: &Deps) -> Result<jaeb::Subscription, EventBusError> {
        bus.subscribe_with_policy::<OrderEvent, _, _>(AlwaysFails, SubscriptionPolicy::default().with_max_retries(0).with_dead_letter(true))
    }
}

#[tokio::test]
async fn dead_letter_handler_with_dep_is_invoked() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(AlwaysFails)
        .dead_letter(DlWithDepHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 5 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.get(), 1, "dead-letter handler with dep should have been invoked once");
}

// ── async dead_letter_handler ────────────────────────────────────────────────

#[dead_letter_handler]
async fn async_dl_with_dep(_event: &DeadLetter, Dep(counter): Dep<Counter>) -> HandlerResult {
    tokio::task::yield_now().await;
    counter.inc();
    Ok(())
}

static ASYNC_DL_CALLS: AtomicUsize = AtomicUsize::new(0);

#[dead_letter_handler(name = "async_dl")]
async fn async_dl_no_dep(_event: &DeadLetter) -> HandlerResult {
    tokio::task::yield_now().await;
    ASYNC_DL_CALLS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

#[tokio::test]
async fn async_dead_letter_handlers_are_invoked() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(AlwaysFails)
        .dead_letter(AsyncDlWithDepHandler)
        .dead_letter(AsyncDlNoDepHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 6 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.get(), 1, "async dead-letter handler with dep should have been invoked once");
    assert_eq!(
        ASYNC_DL_CALLS.load(Ordering::SeqCst),
        1,
        "async dead-letter handler should have been invoked once"
    );
}

// ── No-dep handler path is unchanged ─────────────────────────────────────────

static NO_DEP_CALLS: AtomicUsize = AtomicUsize::new(0);

#[handler]
async fn no_dep_handler(_event: &OrderEvent) -> HandlerResult {
    NO_DEP_CALLS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

#[tokio::test]
async fn no_dep_handler_still_works() {
    let bus = EventBus::builder().handler(NoDepHandlerHandler).build().expect("build should succeed");

    bus.publish(OrderEvent { id: 6 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(NO_DEP_CALLS.load(Ordering::SeqCst), 1, "no-dep handler should have fired once");
}

// ── Sync handler with multiple deps ──────────────────────────────────────────

#[handler]
fn sync_multi_dep(_event: &OrderEvent, Dep(counter): Dep<Counter>, Dep(log): Dep<EventLog>) -> HandlerResult {
    counter.inc();
    log.0.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

#[tokio::test]
async fn sync_handler_with_multiple_deps_resolves_all() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let log = EventLog(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(SyncMultiDepHandler)
        .deps(Deps::new().insert(counter.clone()).insert(log.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 7 }).await.expect("publish");

    assert_eq!(counter.get(), 1, "counter dep should be incremented");
    assert_eq!(log.0.load(Ordering::SeqCst), 1, "log dep should be incremented");
}

// ── Handler with name attr + deps ─────────────────────────────────────────────

#[handler(name = "named-dep-handler")]
async fn named_dep_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Ok(())
}

#[tokio::test]
async fn handler_with_name_attr_and_dep_works() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    let bus = EventBus::builder()
        .handler(NamedDepHandlerHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 8 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(counter.get(), 1, "named handler with dep should have fired");
}

// ── Deps are borrowed per event, not cloned ──────────────────────────────────

/// Dep whose `Clone` impl counts how often it is cloned.
struct CloneCounting(Arc<AtomicUsize>);

impl Clone for CloneCounting {
    fn clone(&self) -> Self {
        self.0.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(&self.0))
    }
}

#[handler]
async fn async_clone_counting(_event: &OrderEvent, Dep(dep): Dep<CloneCounting>) -> HandlerResult {
    let _: &CloneCounting = dep;
    Ok(())
}

#[handler]
fn sync_clone_counting(_event: &OrderEvent, dep: Dep<CloneCounting>) -> HandlerResult {
    let _: &CloneCounting = dep.0;
    Ok(())
}

#[tokio::test]
async fn deps_are_not_cloned_per_event() {
    let clones = Arc::new(AtomicUsize::new(0));

    let bus = EventBus::builder()
        .handler(AsyncCloneCountingHandler)
        .handler(SyncCloneCountingHandler)
        .deps(Deps::new().insert(CloneCounting(Arc::clone(&clones))))
        .build()
        .expect("build should succeed");

    let after_build = clones.load(Ordering::SeqCst);
    for id in 0..5 {
        bus.publish(OrderEvent { id }).await.expect("publish");
    }
    bus.shutdown().await.expect("shutdown");

    assert_eq!(clones.load(Ordering::SeqCst), after_build, "deps must not be cloned per event");
}

// ── `&EventBus` parameter, declared before a Dep<T> ──────────────────────────

#[derive(Clone, Debug)]
struct Shipped;

/// The bus parameter may sit anywhere after the event; argument order is kept.
#[handler]
async fn ship_with_bus(_event: &OrderEvent, bus: &EventBus, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    bus.publish(Shipped).await?;
    Ok(())
}

#[handler]
fn count_shipped(_event: &Shipped, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Ok(())
}

#[tokio::test]
async fn handler_with_bus_param_before_dep_publishes_follow_up() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let bus = EventBus::builder()
        .handler(ShipWithBusHandler)
        .handler(CountShippedHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 1 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown drains the async handler and its follow-up");
    assert_eq!(counter.get(), 2, "handler and follow-up listener both ran");
}

// ── The annotated function stays callable (unit-testable without a bus) ─────

#[tokio::test]
async fn handler_functions_remain_directly_callable() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));

    // `Dep<T>` parameters are rewritten to `Dep<&T>`.
    async_with_dep(&OrderEvent { id: 1 }, Dep(&counter)).await.expect("async call");
    sync_with_dep(&OrderEvent { id: 2 }, Dep(&counter)).expect("sync call");
    ordered_async_handler(&OrderEvent { id: 3 }).await.expect("no-dep call");

    assert_eq!(counter.get(), 2);
}

// ── retry_if attribute ───────────────────────────────────────────────────────

fn never_retry(_: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    false
}

#[handler(retries = 3, retry_if = never_retry)]
fn guarded_sync_handler(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Err(HandlerError::from("permanent"))
}

#[tokio::test]
async fn retry_if_attribute_stops_retries() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let bus = EventBus::builder()
        .handler(GuardedSyncHandlerHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    let _ = bus.publish(OrderEvent { id: 9 }).await.expect_err("handler fails");
    assert_eq!(counter.get(), 1, "retry_if returned false, so no retries");
}

// ── Return type is checked by the compiler, not by spelling ──────────────────

type Outcome = Result<(), HandlerError>;

#[handler]
fn alias_return(_event: &OrderEvent) -> Outcome {
    Ok(())
}

#[handler]
async fn spelled_out_return(_event: &OrderEvent) -> Result<(), HandlerError> {
    Ok(())
}

#[tokio::test]
async fn handler_accepts_handler_result_aliases() {
    let bus = EventBus::builder()
        .handler(AliasReturnHandler)
        .handler(SpelledOutReturnHandler)
        .build()
        .expect("build");
    bus.publish(OrderEvent { id: 1 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
}

// ── timeout_ms overrides the bus handler_timeout ─────────────────────────────

#[handler(timeout_ms = 10, dead_letter = true)]
async fn slow_with_timeout(_event: &OrderEvent) -> HandlerResult {
    tokio::time::sleep(Duration::from_secs(5)).await;
    Ok(())
}

#[derive(Clone, Default)]
struct TimeoutLog(Arc<std::sync::Mutex<Vec<String>>>);

#[dead_letter_handler]
fn timeout_catcher(event: &DeadLetter, Dep(log): Dep<TimeoutLog>) -> HandlerResult {
    log.0.lock().expect("lock log").push(event.error.to_string());
    Ok(())
}

#[tokio::test]
async fn handler_timeout_ms_attribute_times_out_listener() {
    let log = TimeoutLog::default();
    let bus = EventBus::builder()
        .handler(SlowWithTimeoutHandler)
        .dead_letter(TimeoutCatcherHandler)
        .deps(Deps::new().insert(log.clone()))
        .build()
        .expect("build");
    bus.publish(OrderEvent { id: 1 }).await.expect("publish");
    tokio::time::timeout(Duration::from_secs(2), bus.wait_idle())
        .await
        .expect("listener must time out quickly");

    let errors = log.0.lock().expect("lock log").clone();
    assert_eq!(errors.len(), 1, "expected one dead letter, got {errors:?}");
    assert!(errors[0].contains("timed out after 10ms"), "unexpected error: {}", errors[0]);
    bus.shutdown().await.expect("shutdown");
}

// ── max_concurrent / when_full reach the policy ──────────────────────────────

#[handler(max_concurrent = 2, when_full = "drop")]
async fn limited_drop(_event: &OrderEvent) -> HandlerResult {
    Ok(())
}

#[handler(max_concurrent = 2)]
async fn limited_wait(_event: &OrderEvent) -> HandlerResult {
    Ok(())
}

#[tokio::test]
async fn handler_when_full_attribute_sets_policy() {
    let bus = EventBus::builder()
        .handler(LimitedDropHandler)
        .handler(LimitedWaitHandler)
        .build()
        .expect("build");
    let stats = bus.stats();
    let policies: Vec<_> = stats
        .listeners_for::<OrderEvent>()
        .iter()
        .map(|h| (h.name, h.policy.max_concurrent, h.policy.when_full))
        .collect();
    assert_eq!(
        policies,
        vec![
            (Some("limited_drop"), Some(2), jaeb::WhenFull::Drop),
            (Some("limited_wait"), Some(2), jaeb::WhenFull::Wait)
        ]
    );
}

// ── Exponential retry strategies ─────────────────────────────────────────────

#[handler(retries = 2, retry_strategy = "exponential", retry_base_ms = 1, retry_max_ms = 2)]
fn exponential_sync(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Err(HandlerError::from("always fails"))
}

#[handler(retries = 2, retry_strategy = "exponential_jitter", retry_base_ms = 1, retry_max_ms = 2)]
async fn exponential_jitter_async(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
    counter.inc();
    Err(HandlerError::from("always fails"))
}

#[tokio::test]
async fn exponential_retry_strategies_retry_each_listener() {
    let sync_counter = Counter(Arc::new(AtomicUsize::new(0)));
    let bus = EventBus::builder()
        .handler(ExponentialSyncHandler)
        .deps(Deps::new().insert(sync_counter.clone()))
        .build()
        .expect("build should succeed");
    let _ = bus.publish(OrderEvent { id: 1 }).await.expect_err("sync handler fails after retries");
    assert_eq!(sync_counter.get(), 3, "exponential: 1 attempt + 2 retries");

    let async_counter = Counter(Arc::new(AtomicUsize::new(0)));
    let bus = EventBus::builder()
        .handler(ExponentialJitterAsyncHandler)
        .deps(Deps::new().insert(async_counter.clone()))
        .build()
        .expect("build should succeed");
    bus.publish(OrderEvent { id: 2 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown drains retries");
    assert_eq!(async_counter.get(), 3, "exponential_jitter: 1 attempt + 2 retries");
}

// ── Handler functions named like generated parameters (`event`, `bus`) ───────

mod generated_param_names {
    use super::{Counter, OrderEvent};
    use jaeb::{Dep, EventBus, HandlerResult, handler};

    #[handler]
    pub(crate) fn event(_event: &OrderEvent, Dep(counter): Dep<Counter>) -> HandlerResult {
        counter.inc();
        Ok(())
    }

    #[handler]
    pub(crate) async fn bus(_event: &OrderEvent, bus: &EventBus, Dep(counter): Dep<Counter>) -> HandlerResult {
        let _ = bus;
        counter.inc();
        Ok(())
    }
}

#[tokio::test]
async fn handlers_named_event_and_bus_compile_and_run() {
    let counter = Counter(Arc::new(AtomicUsize::new(0)));
    let bus = EventBus::builder()
        .handler(generated_param_names::EventHandler)
        .handler(generated_param_names::BusHandler)
        .deps(Deps::new().insert(counter.clone()))
        .build()
        .expect("build should succeed");

    bus.publish(OrderEvent { id: 1 }).await.expect("publish");
    bus.shutdown().await.expect("shutdown");
    assert_eq!(counter.get(), 2, "both handlers ran");
}
