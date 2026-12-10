# ⚡ JAEB — Just Another Event Bus

[![crates.io](https://img.shields.io/crates/v/jaeb.svg)](https://crates.io/crates/jaeb)
[![docs.rs](https://docs.rs/jaeb/badge.svg)](https://docs.rs/jaeb)
[![CI](https://github.com/LinkeTh/jaeb/actions/workflows/ci.yml/badge.svg)](https://github.com/LinkeTh/jaeb/actions/workflows/ci.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.96-blue.svg)](https://github.com/LinkeTh/jaeb)
[![license](https://img.shields.io/crates/l/jaeb.svg)](https://github.com/LinkeTh/jaeb/blob/main/LICENSE)
[![downloads](https://img.shields.io/crates/d/jaeb.svg)](https://crates.io/crates/jaeb)

> A lightweight, in-process event bus for Tokio — snapshot-driven dispatch with retry, dead-letter, and middleware support.

### ✨ Highlights

- 🔀 **Sync + Async** handlers behind one `subscribe` API
- 🔁 **Retry & Dead Letters** with per-listener policies
- 🧩 **Typed & Global Middleware** pipeline
- 📊 **Optional Metrics** (Prometheus-compatible via `metrics` crate)
- 🔍 **Built-in Tracing**: failures always logged via `tracing`; span propagation with the `trace` feature
- 🛑 **Graceful Shutdown** with async drain + timeout
- 🏗️ **summer-rs Integration** for plugin-based auto-registration

## When to use JAEB

Use JAEB when you need:

- domain events inside one process (e.g. `OrderCreated` -> projections, notifications, audit)
- decoupled modules with type-safe fan-out
- retry/dead-letter behavior per listener
- deterministic listener ordering via `order` (lower runs first, like Spring `@Order`)

Semantics follow Spring application events: listeners run in one `order` per publish (lower first). Sync listeners run
inline in `publish`; async listeners are spawned when their turn comes and run in the background. For an async listener,
`order` only decides when it is *started*: it can still finish (or even begin executing) after a sync listener with a
higher `order`. Use sync listeners when one step must complete before the next. A failing sync
listener stops every later listener (sync and async) and is returned to the publisher as
`EventBusError::HandlerFailed`. Async terminal failures become `DeadLetter` events.

> **Coming from Spring**
>
> - `order` matches `@Order`: the **lower** value runs first (default 0), so `@Order` numbers carry over as-is.
> - Sync listeners cannot `.await` `publish`. Publish follow-up events with `bus.publish_detached(event)`: it runs the
>   publish as a tracked task (shutdown waits for it). It returns `Err(EventBusError::Stopped)` right away if the bus no
>   longer accepts events (propagate it with `bus.publish_detached(event)?;` or handle it); failures of the detached
>   publish itself (a failing listener, a middleware rejection) are logged as `publish_detached.failed`, not returned.
>   Use an async listener when the follow-up's result must be handled. Never write `let _ = bus.publish(e);` in a sync listener: the future is
>   dropped and nothing is published (rustc is silent; clippy's default `let_underscore_future` lint catches it).
> - During `shutdown`, listeners and middleware that are still handling an accepted event (including a chain of
>   `publish_detached` follow-ups) can keep publishing; shutdown delivers those events and waits for them. Any other
>   publish gets `EventBusError::Stopped`.

JAEB is **not** a message broker — it does not provide persistence, replay, or cross-process delivery.
If you need durable messaging, consider pairing JAEB with an external queue for outbox-style patterns.

## Installation

```toml
[dependencies]
jaeb = "0.6.0"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

With metrics instrumentation:

```toml
[dependencies]
jaeb = { version = "0.6.0", features = ["metrics"] }
```

![png](https://raw.githubusercontent.com/LinkeTh/jaeb/main/grafana.png 'grafana dashboard')

With tracing:

```toml
[dependencies]
jaeb = { version = "0.6.0", features = ["trace"] }
```

With standalone handler macros:

```toml
[dependencies]
jaeb = { version = "0.6.0", features = ["macros"] }
```

## ⚡ Quick Start

Sync and async handlers, a retry policy, dead letters for async failures, and handling a sync failure:

```rust,no_run
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventBusError, EventHandler, HandlerResult, RetryStrategy, SyncEventHandler};

struct OrderCheckoutEvent {
    order_id: i64,
}

struct AsyncCheckoutHandler;

impl EventHandler<OrderCheckoutEvent> for AsyncCheckoutHandler {
    async fn handle(&self, event: &OrderCheckoutEvent, _bus: &EventBus) -> HandlerResult {
        println!("async checkout {}", event.order_id);
        Ok(())
    }
}

struct SyncAuditHandler;

impl SyncEventHandler<OrderCheckoutEvent> for SyncAuditHandler {
    fn handle(&self, event: &OrderCheckoutEvent, _bus: &EventBus) -> HandlerResult {
        if event.order_id < 0 {
            return Err("invalid order id".into());
        }
        println!("sync audit {}", event.order_id);
        Ok(())
    }
}

/// Receives terminal failures of async listeners.
struct DeadLetterLogger;

impl SyncEventHandler<DeadLetter> for DeadLetterLogger {
    fn handle(&self, dl: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        eprintln!(
            "dead-letter: event={} listener={} attempts={} error={}",
            dl.event_name, dl.subscription_id, dl.attempts, dl.error
        );
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;

    // Retries are per listener; start from the bus default to keep its order/dead_letter/timeout settings.
    let retry_policy = bus
        .default_policy()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)));

    let checkout_sub = bus.subscribe_with_policy(AsyncCheckoutHandler, retry_policy)?;
    let _audit_sub = bus.subscribe(SyncAuditHandler)?;
    let _dl_sub = bus.subscribe_dead_letters(DeadLetterLogger)?;

    bus.publish(OrderCheckoutEvent { order_id: 42 }).await?;

    // A failing sync listener is reported to the publisher (no dead letter).
    match bus.publish(OrderCheckoutEvent { order_id: -1 }).await {
        Err(EventBusError::HandlerFailed { error, attempts, .. }) => eprintln!("audit failed after {attempts} attempt(s): {error}"),
        other => other?,
    }

    checkout_sub.unsubscribe()?;
    bus.shutdown().await?;
    Ok(())
}
```

Detailed usage patterns (builder descriptors, direct `subscribe*`, manual descriptors,
`Deps`/`Dep<T>`, and trade-offs) are documented in [`USAGE.md`](USAGE.md).

## Architecture

JAEB uses an immutable snapshot registry (`ArcSwap`) for hot-path reads:

```mermaid
graph LR
    P[publish] --> S[Load Snapshot]
    S --> GM[Global Middleware]
    GM --> TM[Typed Middleware]
    TM --> L[Listeners by order]
    L --> SL[sync: run inline]
    L --> AL[async: spawn task]
```

- sync and async listeners of one event type share a single order
- `order` decides that order (lower first, like Spring `@Order`); equal `order` preserves registration order
- for async listeners `order` is the spawn order, not a completion guarantee
- a terminal sync failure stops all later listeners and is returned from `publish`

## API Highlights

- `EventBus::builder()` for timeouts (`handler_timeout(d)`, `shutdown_timeout(d)`), the concurrency limit
  (`max_concurrent_async(n)`), middleware and the default subscription policy; `build()` is synchronous. An invalid
  setting fails `build()` with `EventBusError::InvalidConfig { error: ConfigError::.. }` (`ZeroConcurrency`,
  `ZeroHandlerTimeout`, `RetryInDefaultPolicy`, `DuplicateDependency { type_name }`; see [Errors](#errors)); subscribing an async listener to `DeadLetter` through the generic
  `subscribe` fails at runtime with `AsyncDeadLetterListener` (use `subscribe_dead_letters`, which only accepts sync
  listeners and is checked at compile time)
- registry operations are synchronous: `subscribe*`, `add_*middleware`, `unsubscribe`, `stats`; only `publish` and `shutdown` are `async`
- `default_subscription_policy(SubscriptionPolicy)` sets the fallback `order`, `dead_letter` and `timeout` for `subscribe`;
  retries are per listener only (a default policy that sets `max_retries`, `retry_strategy` or `retry_if` fails `build()`
  with `ConfigError::RetryInDefaultPolicy`)
- `subscribe_with_policy(handler, SubscriptionPolicy)` works for both sync and async handlers
- async **closures** take the event and bus by value (`|e: E, bus: EventBus| async move { .. }`) and need `E: Clone`, unlike
  sync closures, the handler traits and `#[handler]` (`&E`): the spawned future must be `Send + 'static`, and stable Rust
  cannot express that for a closure whose future borrows its argument. Each async closure listener gets its own clone;
  implement `EventHandler<E>` (or use `#[handler]`) to receive `&E` without cloning
- `publish` runs sync listeners inline and spawns async listeners; it returns `EventBusError::HandlerFailed` if a sync listener fails terminally
- `max_concurrent_async(n)` caps async handler execution **across the whole bus**; `publish` waits for a permit (backpressure),
  except when called directly from inside an async handler **of the same bus**, so its follow-up publishes do not deadlock
  (a handler publishing into *another* limited bus waits; two buses that publish into each other can deadlock at their limits). That exemption
  does **not** reach tasks the handler spawns: a handler that awaits a `tokio::spawn`ed (or `spawn_blocking` +
  `block_on`) task which publishes can wedge the bus once every permit is held. Publish from the handler itself. A
  wait of more than 5 s for a permit logs a `publish.permit_wait` warning (one per waiting publish; with long-running
  handlers this can also be ordinary backpressure), and `handler_timeout(d)` frees a stuck handler's permit
- retries without a `RetryStrategy` wait `SubscriptionPolicy::DEFAULT_RETRY_DELAY` (100 ms)
- return `Err(jaeb::non_retryable(e))` for permanent errors (declined payment, failed validation): the listener is not
  retried, whatever its `max_retries`. `SubscriptionPolicy::with_retry_if(fn)` decides per error instead. It also sees
  timeouts (as `HandlerTimedOut`), so a predicate written for business errors turns off timeout retries unless it
  matches `HandlerTimedOut` too. A dead letter's `permanent` flag says whether retries were cut short (`non_retryable`,
  `retry_if`, a panic) or ran out
- retries work for **sync** listeners too, but each sync retry delays `publish`; a panicking handler is never retried
- `wait_idle().await` waits until async listeners and their follow-up publishes are done (wrap it in `tokio::time::timeout`);
  `is_running()` is `false` once `shutdown` was called
- publishing an event type nobody listens to returns `Ok`; it is logged as a debug-level `publish.no_listener` event
- `subscribe*` and `add_*middleware` return a `Subscription`; dropping it keeps the listener registered
  (`bus.add_sync_middleware(m)?;`), keep it only to unsubscribe later. `into_guard()` gives a `SubscriptionGuard`
  that unsubscribes on drop. `Subscription::id()` is the `SubscriptionId` reported in `stats()`,
  `DeadLetter::subscription_id` and `HandlerFailed`
- `subscribe_with_policy(h, policy)` uses `policy` **instead of** the bus-wide `default_subscription_policy`: start from
  `bus.default_policy().with_*(..)` to keep the bus settings (`#[handler]` does this for you)
- global middleware (`add_middleware`, `add_sync_middleware`) never sees the dead letters the bus delivers, so an allow-list cannot
  drop failure records. To filter dead letters, add typed middleware for `DeadLetter`; a rejection is logged as a
  `dead_letter.dropped` warning
- a struct handler is named after its type (`OrderAuditor`) unless it overrides `name()`; a closure handler has no
  name, so name it with `bus.default_policy().with_name("..")` (shown in `stats()`, logs, metrics and `DeadLetter::handler_name`)
- `shutdown` can be called repeatedly: every call waits for the same drain (or returns at once after a timed-out drain) and returns `Ok(())` or `ShutdownTimeout`, never `Stopped`
- `shutdown_timeout` defaults to **30 s** (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`), so a listener that keeps
  re-publishing or a wedged bus cannot hang process exit. `shutdown_timeout_unbounded()` waits for every accepted event
  and its follow-ups instead, however long that takes. Timeouts, retry delays and this deadline need a Tokio runtime with
  timers (`#[tokio::main]` has them; a hand-built runtime needs `enable_time()` or `enable_all()`)
- dropping every `EventBus` handle without `shutdown` lets already-queued async listeners run to completion, but nothing
  waits for them or reports their outcome; call `shutdown` to drain deterministically
- `shutdown_timeout(d)` bounds the drain: when it passes, async listener tasks still running are **aborted** mid-run
  (their side effects may be half done) and `shutdown` returns `ShutdownTimeout`; later `shutdown` calls report
  `ShutdownTimeout` again, so every caller learns that work was lost
- `timeout`, `max_concurrent` and `dead_letter` in a `SubscriptionPolicy` apply to **async** listeners only; a sync listener ignores them
  (`#[handler]` rejects them at compile time), and `stats()` shows its effective policy (`timeout = None`, `max_concurrent = None`,
  `dead_letter = false`, `policy.name` = the listener's name)
- `handler_timeout(d)` applies to **async** listeners only (a timeout counts as a failed attempt); sync listeners are not timed out.
  `SubscriptionPolicy::with_timeout(d)` (`#[handler(timeout_ms = N)]`) overrides it per listener
- `SubscriptionPolicy::with_max_concurrent(n)` (`#[handler(max_concurrent = N)]`) caps one **async** listener at `n`
  queued or running invocations and **drops** events that arrive while it is full (logged as `handler.dropped`, counted in
  `eventbus.handler.dropped`, one warning per drop; `publish` still returns `Ok` and no dead letter is created). A slot is
  held across retries and while the invocation's dead letter is delivered. Use it for a listener where
  losing an event beats piling up work (cache refresh, notifications); the bus-wide `max_concurrent_async` waits instead
- a panic fails with `HandlerPanicked` and an async timeout with `HandlerTimedOut` (public error types): match a
  failure with `dead_letter.error.downcast_ref::<HandlerTimedOut>()`; `dead_letter.event_as::<E>()` recovers the event
- `stats()` still works after `shutdown`, to inspect the final state; `stats.listeners_for::<E>()` lists one event
  type's listeners in dispatch order, each with its `policy` (order, retries, timeout, dead_letter) and `is_async`, so a
  test can assert the wiring. Event names (stats keys, logs, metric labels) are `std::any::type_name::<E>()`, so they change when a type moves
  to another module
- `HandlerFailed` displays as `listener #N ('name') failed for <event> after <n> attempt(s)` (the name part only
  when the listener has one); the handler's error is its `source()` and its `error` field, so error reporters
  (`anyhow`'s `{:#}`, `tracing`) print the chain without repeating it
- handler panics are caught and reported as failures, but Rust's default panic hook still prints the panic message;
  install your own hook (`std::panic::set_hook`) if that output is unwanted

Middleware runs before listeners, in registration order; return `MiddlewareDecision::Reject(reason)` to stop the
publish with `EventBusError::MiddlewareRejected` (a middleware that panics gives `EventBusError::MiddlewarePanicked`
instead, so a rejection always means a deliberate decision). Register it on the builder (`.middleware(m)`, `.sync_middleware(m)`,
`.typed_middleware::<E, _>(m)`, `.typed_sync_middleware::<E, _>(m)`): `build()` installs it before any handler goes live,
so production and test wiring share it (on the builder an annotated closure needs no helper:
`.typed_sync_middleware::<Order, _>(|_name: &'static str, order: &Order| ..)`). Sync middleware can also be a closure with annotated parameters,
`|name: &'static str, event: &(dyn Any + Send + Sync)| MiddlewareDecision::Continue` (typed: `event: &E`); async
middleware must be a type. An unannotated closure fails with rustc's "implementation of `FnOnce` is not general enough":
wrap it in a helper that infers the types instead (also available for handlers):

```rust,ignore
use jaeb::{async_handler_fn, sync_handler_fn, sync_middleware_fn, typed_sync_middleware_fn};

bus.add_sync_middleware(sync_middleware_fn(|_name, _event| MiddlewareDecision::Continue))?;
bus.add_typed_sync_middleware(typed_sync_middleware_fn::<Order, _>(|_name, order| {
    if order.total > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
}))?;
bus.subscribe(sync_handler_fn::<Order, _>(|order, _bus| { println!("{}", order.id); Ok(()) }))?;
bus.subscribe(async_handler_fn::<Order, _, _>(|order, bus| async move { bus.publish(Shipped(order.id)).await?; Ok(()) }))?;
```

Implement one of:

```rust,ignore
// Global (every event type), registered with add_middleware / add_sync_middleware:
impl Middleware for M {
    async fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision { .. }
}
impl SyncMiddleware for M {
    fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision { .. }
}
// Typed (one event type E), registered with add_typed_middleware::<E, _> / add_typed_sync_middleware::<E, _>:
impl TypedMiddleware<E> for M {
    async fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision { .. }
}
impl TypedSyncMiddleware<E> for M {
    fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision { .. }
}
```

### Errors

Every `EventBusError` variant except the unit ones is a `#[non_exhaustive]` struct variant: match it with
`matches!(err, EventBusError::MiddlewareRejected { .. })` or bind fields with `{ reason, .. }`.

| Variant | Shape | When |
|---|---|---|
| `Stopped` | unit | the bus no longer accepts the operation (after `shutdown`) |
| `ShutdownTimeout` | unit | the drain exceeded `shutdown_timeout`; remaining async work was aborted |
| `InvalidConfig` | `{ error: ConfigError }` | a bad builder setting, an async `DeadLetter` listener, a reference event type |
| `MiddlewareRejected` | `{ event_name, reason }` | a middleware returned `MiddlewareDecision::Reject` |
| `MiddlewarePanicked` | `{ event_name, message }` | a middleware panicked |
| `MissingDependency` | `{ type_name }` | `Deps` lacks a type a handler needs |
| `HandlerFailed` | `{ event_name, subscription_id, handler_name, attempts, error }` | a sync listener failed terminally |

`ConfigError`: `ZeroConcurrency`, `ZeroHandlerTimeout`, `AsyncDeadLetterListener`, `RetryInDefaultPolicy` (unit),
`DuplicateDependency { type_name }`, `ReferenceEventType { type_name }`.

Event types are matched exactly: `Arc<X>`, `Box<X>` and `X` are three different event types, so publishing `Arc<X>`
reaches no `X` listener (an unheard wrapper publish logs `publish.no_listener` at WARN). A reference event type is
rejected with `ReferenceEventType`; it usually comes from an async closure written `|e: &X, bus: EventBus|`, which must
take the event by value: `|e: X, bus: EventBus| async move { .. }`.

Core policy type:

- `SubscriptionPolicy { order, max_retries, retry_strategy, retry_if, dead_letter, timeout, name }` (`#[non_exhaustive]`;
  build via `bus.default_policy()` or `default()` + `with_*`). `dead_letter` and `timeout` only apply to async listeners.
  Defaults: `order = 0`, `max_retries = 0`, no `retry_strategy`, no `retry_if` (retry every error), `dead_letter = true`,
  no `timeout` (bus `handler_timeout`), no `name` (the handler's own).

## Examples

- `examples/basic-pubsub` - minimal publish/subscribe with async and sync listeners and `order`
- `examples/closure-handlers` - closure-based handlers
- `examples/retry-strategies` - fixed/exponential/jitter retry configuration
- `examples/dead-letters` - dead-letter subscription and inspection
- `examples/middleware` - global and typed middleware
- `examples/concurrency-limit` - max concurrent async handlers
- `examples/graceful-shutdown` - controlled shutdown and draining
- `examples/introspection` - `EventBus::stats()` output
- `examples/panic-safety` - panic handling behavior in handlers
- `examples/subscription-lifecycle` - subscribe/unsubscribe lifecycle
- `examples/axum-integration` - axum REST app publishing domain events
- `examples/axum-integration-macros` - axum REST app using `#[handler]` + `Dep<T>` DI
- `examples/macro-handlers` - standalone `#[handler]` + `#[dead_letter_handler]` with builder
- `examples/jaeb-demo` - full demo with tracing + metrics exporter
- `examples/summer-jaeb-demo` - summer-rs plugin + `#[event_listener]`
- `examples/observability-stack` - Grafana + Prometheus + Loki + Tempo demo
- `examples/jaeb-visualizer` - TUI visualizer for event bus activity

![png](https://raw.githubusercontent.com/LinkeTh/jaeb/main/visualizer.png 'ratatui simulator')

Run an example:

```sh
cargo run -p axum-integration
```

## Feature Flags

| Flag         | Default | Description                                                 |
|--------------|---------|-------------------------------------------------------------|
| `macros`     | off     | Re-exports `#[handler]` and `#[dead_letter_handler]`        |
| `metrics`    | off     | Enables Prometheus-compatible instrumentation via `metrics` |
| `trace`      | off     | Adds span propagation and trace-level dispatch events (`dispatch.start`, `dispatch.listener`, `handler.completed`, `middleware.rejected`) |

Failures are always logged through `tracing` (no feature needed): `handler.failed` (warn for a sync listener, whose
error `publish` returns to the caller, and for a deliberate `non_retryable` error; error for other async and dead-letter
listener failures and for panics), `handler.retry` (warn),
`handler.dropped` (warn, the listener was at its `max_concurrent` limit),
`dead_letter.dropped` (warn, typed `DeadLetter` middleware rejected it), `dead_letter.no_listener` (debug).

When `metrics` is enabled, JAEB records through the [`metrics`](https://docs.rs/metrics) **0.25** facade, so install a
recorder built on `metrics` 0.25 (e.g. `metrics-exporter-prometheus` 0.19, or `metrics-util` 0.21's `DebuggingRecorder`
in tests); a recorder built on another `metrics` version silently receives nothing or fails with "multiple versions of
crate `metrics`".

- `eventbus.publish` (counter, labels: `event`): every accepted publish, including ones middleware then rejects and the
  bus's own `jaeb::DeadLetter` publishes
- `eventbus.handler.duration_seconds` (histogram, labels: `event`, `handler`): one sample per attempt, in seconds
- `eventbus.handler.error` (counter, labels: `event`, `handler`): terminal failures only
- `eventbus.handler.retry` (counter, labels: `event`, `handler`): one per retry, so failures that later succeed show up
- `eventbus.handler.dropped` (counter, labels: `event`, `handler`): events dropped by a listener's `max_concurrent` limit
- `eventbus.dead_letter` (counter, labels: `event`, `handler`) — fires when a dead letter is created

Every metric is described (help text and unit) when an `EventBus` is built, so install the recorder **before**
building the bus to get Prometheus `# HELP` lines. With `PrometheusBuilder::with_recommended_naming(true)` counters gain
a `_total` suffix; `duration_seconds` already ends in its unit and is not renamed.

`handler` is always present: the listener's name, or `listener #N` for an unnamed listener, so every series of a metric
has the same label set. Name listeners you subscribe at runtime (e.g. a closure per request behind a `SubscriptionGuard`):
each unnamed one gets a new `listener #N` series that is never removed, and `N` is not stable across restarts.

## summer-rs Integration

Use [`summer-jaeb`](summer-jaeb) and [`summer-jaeb-macros`](summer-jaeb-macros) for plugin-based auto-registration via `#[event_listener]`.

Macro support includes:

- `retries` (without a `retry_strategy`, retries wait 100 ms)
- `retry_strategy`: `"fixed"` (needs `retry_base_ms`), `"exponential"` or `"exponential_jitter"` (need both
  `retry_base_ms` and `retry_max_ms`); requires `retries`
- `retry_base_ms`
- `retry_max_ms`
- `retry_if = path::to_fn` (a `fn(&(dyn Error + Send + Sync)) -> bool` retry predicate; requires `retries`)
- `dead_letter` (async only; a compile error on sync functions)
- `timeout_ms` (async only; overrides the bus `handler_timeout` for this listener)
- `max_concurrent` (async only; drops events for this listener while that many invocations are queued or running)
- `order` (lower runs first). With `#[event_listener]`, equal `order` values have no defined relative order (as in Spring),
  because registration follows `inventory` link order; give distinct values when order matters.
- `name`

```rust,ignore
use jaeb::{DeadLetter, EventBus, HandlerResult};
use summer::{App, AppBuilder, async_trait};
use summer::extractor::Component;
use summer::plugin::{MutableComponentRegistry, Plugin};
use summer_jaeb::{SummerJaeb, event_listener};

#[derive(Debug)]
struct OrderPlacedEvent {
    order_id: u32,
}

/// A dummy database pool registered as a summer Component via a plugin.
#[derive(Clone, Debug)]
struct DbPool;

impl DbPool {
    fn log_order(&self, order_id: u32) {
        println!("DbPool: persisted order {order_id}");
    }
}

struct DbPoolPlugin;

#[async_trait]
impl Plugin for DbPoolPlugin {
    async fn build(&self, app: &mut AppBuilder) {
        app.add_component(DbPool);
    }
    fn name(&self) -> &str { "DbPoolPlugin" }
}

/// Async listener — `DbPool` is injected automatically from summer's DI container.
#[event_listener(retries = 2, retry_strategy = "fixed", retry_base_ms = 500, dead_letter = true)]
async fn on_order_placed(event: &OrderPlacedEvent, Component(db): Component<DbPool>) -> HandlerResult {
    db.log_order(event.order_id);
    Ok(())
}

/// Sync dead-letter listener — auto-detected from the `DeadLetter` event type.
#[event_listener(name = "dead_letter")]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    eprintln!("dead letter: event={}, attempts={}", event.event_name, event.attempts);
    Ok(())
}

#[tokio::main]
async fn main() {
    App::new()
        .add_plugin(DbPoolPlugin)
        .add_plugin(SummerJaeb::new().with_dependency("DbPoolPlugin"))
        .run()
        .await;
}
```

All `#[event_listener]` functions are auto-discovered via `inventory` and subscribed
during plugin startup — no manual registration needed. The plugin calls `EventBus::shutdown()` from a summer
shutdown hook (honouring `shutdown_timeout_secs`). An invalid `[jaeb]` section (wrong types, unknown keys) panics at startup.

## Standalone Macros

Enable the `macros` feature to use `#[handler]` and `#[dead_letter_handler]`
without summer-rs.

`#[handler]` generates a struct named after the function in PascalCase plus `Handler`
(`fn on_order` → `OnOrderHandler`) that implements `HandlerDescriptor`. Register the struct via
`EventBusBuilder::handler(OnOrderHandler)`. The function itself stays callable under its own name, so you can
unit-test it without a bus. The struct gets the function's visibility: make the function `pub(crate)` to register it from another module of the same crate, or `pub` (with public
event types) to register it from `main.rs` or `tests/` when the handlers live in a library: those are separate crates. Plain `pub` warns when the event
type is private. Policy attributes are supported:

- `retries` (without a `retry_strategy`, retries wait 100 ms)
- `retry_strategy`: `"fixed"` (needs `retry_base_ms`), `"exponential"` or `"exponential_jitter"` (need both
  `retry_base_ms` and `retry_max_ms`); requires `retries`
- `retry_base_ms`
- `retry_max_ms`
- `retry_if = path::to_fn` (a `fn(&(dyn Error + Send + Sync)) -> bool` retry predicate; requires `retries`)
- `dead_letter` (async only; a compile error on sync functions)
- `timeout_ms` (async only; overrides the bus `handler_timeout` for this listener)
- `max_concurrent` (async only; drops events for this listener while that many invocations are queued or running)
- `order` (lower runs first)
- `name`

`#[dead_letter_handler]` generates a struct named the same way (`fn on_dead_letter` → `OnDeadLetterHandler`) that
implements `DeadLetterDescriptor`. The function must be synchronous and accept `&DeadLetter`.
Register it via `EventBusBuilder::dead_letter(OnDeadLetterHandler)`. Policy attributes are rejected; only `name` is
accepted (it shows up in `stats()`).

The return type must be written out; any spelling of `HandlerResult` works (`Result<(), HandlerError>`, your own alias).

A `#[handler]` function may also declare one `bus: &EventBus` parameter (anywhere after the event) to publish
follow-up events: `bus.publish(..).await` in async handlers, `bus.publish_detached(..)` in sync ones.

`Dep<T>` parameters are supported for both macros and are resolved from
`EventBusBuilder::deps(...)` at build time (cloned once there, so `T: Clone`; wrap in `Arc<T>` otherwise).
Prefer the destructured form `Dep(name): Dep<T>`, which binds `name: &T`. The plain form `name: Dep<T>` also works,
but the macro rewrites the parameter to `Dep<&T>`, so `name.0` is `&T`, not `T`. The rewrite also applies when you call
the function directly: `process_with_dep(&event, Dep(&log)).await`.

```rust,ignore
use std::time::Duration;
use jaeb::{DeadLetter, EventBus, HandlerResult, dead_letter_handler, handler};

#[derive(Debug)]
struct Payment {
    id: u32,
}

#[handler(retries = 2, retry_strategy = "fixed", retry_base_ms = 50, dead_letter = true, name = "payment-processor")]
async fn process_payment(event: &Payment) -> HandlerResult {
    println!("processing payment {}", event.id);
    Ok(())
}

#[dead_letter_handler]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
    println!(
        "dead-letter: event={}, handler={:?}, attempts={}, error={}",
        event.event_name, event.handler_name, event.attempts, event.error
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let bus = EventBus::builder().handler(ProcessPaymentHandler).dead_letter(OnDeadLetterHandler).build()?;
    bus.publish(Payment { id: 7 }).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    bus.shutdown().await
}
```

`Dep<T>` example:

```rust,ignore
use std::sync::Arc;
use jaeb::{Dep, Deps, EventBus, HandlerResult, handler};

struct AuditLog;

struct Payment;

#[handler]
async fn process_with_dep(_event: &Payment, Dep(log): Dep<Arc<AuditLog>>) -> HandlerResult {
    let _ = log;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let log = Arc::new(AuditLog);
    let bus = EventBus::builder()
        .handler(ProcessWithDepHandler)
        .deps(Deps::new().insert(log))
        .build()?;
    bus.shutdown().await
}
```

## Notes

- JAEB requires a running Tokio runtime.
- Events published through JAEB must be `Send + Sync + 'static`.
- The crate enforces `#![forbid(unsafe_code)]`.

## License

jaeb is distributed under the [MIT License](https://github.com/LinkeTh/jaeb/blob/main/LICENSE).

Copyright (c) 2025-2026 Linke Thomas

This project uses third-party libraries. See [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES)
for dependency and license details.
