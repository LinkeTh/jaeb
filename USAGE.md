# Usage Guide

The detailed guide to `jaeb`: how dispatch works, every feature with a short snippet, and the runnable example
that shows it (`cargo run -p <example>`). The [README](README.md) has the overview and a quick start; the API
reference is on [docs.rs](https://docs.rs/jaeb).

Registry operations (`subscribe*`, `add_middleware`, `unsubscribe`, `stats`, `build`) are synchronous; only
`publish*`, `wait_idle` and `shutdown` are `async`.

- [Dispatch model](#dispatch-model)
- [Delivery guarantees](#delivery-guarantees)
- [Handlers and subscriptions](#handlers-and-subscriptions)
- [Standalone macros (deprecated)](#standalone-macros-deprecated)
- [Dependency injection](#dependency-injection)
- [Ordering, retries and timeouts](#ordering-retries-and-timeouts)
- [Conditional listeners](#conditional-listeners)
- [Concurrency limits](#concurrency-limits)
- [Dead letters](#dead-letters)
- [Middleware](#middleware)
- [Wildcard listeners](#wildcard-listeners)
- [Event streams and `next`](#event-streams-and-next)
- [Delayed publishing](#delayed-publishing)
- [Transactional events](#transactional-events)
- [Graceful shutdown](#graceful-shutdown)
- [Introspection](#introspection)
- [Errors](#errors)
- [Testing](#testing)
- [summer-rs integration](#summer-rs-integration)
- [Examples](#examples)

## Dispatch model

Semantics follow Spring application events: listeners run in one `order` per publish (lower first). Sync listeners run
inline in `publish`; async listeners are spawned when their turn comes and run in the background. For an async listener,
`order` only decides when it is *started*: it can still finish (or even begin executing) after a sync listener with a
higher `order`. Use sync listeners when one step must complete before the next. A failing sync
listener stops every later listener (sync and async) and is returned to the publisher as
`EventBusError::HandlerFailed`. Async terminal failures become `DeadLetter` events.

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

- sync and async listeners of one event type share a single order; equal `order` preserves registration order
- for async listeners `order` is the spawn order, not a completion guarantee
- a terminal sync failure stops all later listeners and is returned from `publish`
- a listener whose condition is `false` for the event is skipped in its slot (see [Conditional listeners](#conditional-listeners))
- `publish` runs sync listeners inline and spawns async listeners; publishing an event type nobody listens to returns
  `Ok` (logged as a debug-level `publish.no_listener` event)
- `publish_and_wait` dispatches the same way, then waits for exactly the async listener tasks that publish spawned
  (retries and dead-letter delivery included; not other publishes, not follow-up events they publish). It returns
  `EventBusError::AsyncHandlersFailed { failures, .. }` if any of them failed terminally (condition-skipped and
  `WhenFull::Drop`-dropped listeners are not failures). A `publish` error (e.g. `HandlerFailed`) is returned after
  the already-spawned listeners finished; `ShutdownTimeout` if a timed-out shutdown aborted one of them. Called from
  inside an async listener of the same bus with `max_concurrent_async` set, or for a listener whose `max_concurrent` slot
  the calling task (or a `publish_and_wait` caller waiting for it) holds, it fails with
  `EventBusError::WouldDeadlock` instead of risking a deadlock. Dropping its future only stops the waiting
- `wait_idle().await` waits until async listeners and their follow-up publishes are done (wrap it in `tokio::time::timeout`);
  `is_running()` is `false` once `shutdown` was called
- events must be `Send + Sync + 'static`; they are `Arc`-shared, so only async *closures* need `E: Clone`
- a Tokio runtime is required. Timeouts, retry delays and the shutdown deadline need its timers (`#[tokio::main]`
  has them; a hand-built runtime needs `enable_time()` or `enable_all()`)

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

JAEB is **not** a message broker: it does not provide persistence, replay, or cross-process delivery.
If you need durable messaging, pair JAEB with an external queue for outbox-style patterns.

Example: `examples/basic-pubsub` (sync and async listeners, `order`, closures).

## Delivery guarantees

JAEB delivers **in memory, inside one process**: nothing is written to disk and nothing is replayed. An event that
was accepted but not yet handled is lost if the process crashes or is killed, or if `shutdown` times out
(at most once per process). Within the process a listener can run **more than once** for one event: retries re-run
it, and an async attempt that times out is cancelled mid-flight and retried, so its side effects may happen twice.
Keep retried handlers idempotent.

What the publisher knows when `publish(event).await` returns:

| Returned | Sync listeners | Async listeners |
|---|---|---|
| `Ok(())` | all ran and succeeded (or were skipped by `condition`) | all were spawned, except those skipped by `condition` or dropped by `WhenFull::Drop`; none has necessarily started running or finished |
| `Err(HandlerFailed)` | the earlier ones ran and succeeded; the failing one ran and failed (after its retries, or by panicking); later ones did not run | the ones ordered before the failing listener were spawned; later ones were not |
| `Err(PermitTimeout)` | the ones ordered before the waiting async listener ran; later ones did not | the ones before it were spawned; it and all later ones were skipped |
| `Err(MiddlewareRejected / MiddlewarePanicked)` | none ran | none was spawned |
| `Err(UnsupportedEventType)` | none ran | none was spawned |
| `Err(Stopped)` | none ran (the bus was stopped at entry) | none was spawned |

After a `shutdown` that timed out, a `publish` that is still dispatching can also get `Stopped` partway through, like
`PermitTimeout`. `publish_and_wait` returns the same errors, then waits until the async listeners it spawned have
finished (retries and dead-letter delivery included), and adds `AsyncHandlersFailed`, `ShutdownTimeout` and
`WouldDeadlock` (see [Dispatch model](#dispatch-model)). `publish_detached` reports a listener failure only in the
log (`publish_detached.failed`).

Ordering and concurrency:

- **Order is start order.** Within one `publish`, listeners start in `order`. A sync listener finishes before the next
  listener starts; async listeners run concurrently with everything after them, so they can finish in any order.
- **Async listeners overlap.** Different async listeners of one event run at the same time, and so does one async
  listener across several publishes, unless `max_concurrent` limits it.
- **Publishers don't block each other.** Concurrent `publish` calls of the same type are not serialized, and there is
  no ordering between them. Two publishes awaited one after the other by the same task run their sync listeners in
  that order. With `max_concurrent_async` set, `publish` itself waits for a free permit.
- **One publish sees one registry snapshot.** A listener that is unsubscribed while a publish is running still gets
  that event; one subscribed meanwhile does not.
- **Nested publishes run inline.** An async listener that awaits `publish` dispatches the follow-up right there,
  inside its own task. A sync listener uses `publish_detached`, which runs the follow-up as a separate tracked task.
- **Dropping the `publish` future** stops dispatch at its next `.await`. Listeners that have not started yet don't run;
  async listeners that were already spawned keep running.

How the features interact:

| Situation | What happens |
|---|---|
| Listener fails and has retries | Only that listener retries, after the middleware ran once. A sync listener's retries (and their delays) happen inside `publish`. `non_retryable(e)` or a `retry_if` that returns `false` ends the retries early. |
| Async listener times out | The attempt is cancelled at its next `.await` and fails with `HandlerTimedOut`, which is retried like any error. Sync listeners have no timeout. |
| Retry while `max_concurrent` is full | The listener's slot (and the bus permit) is held for the whole task, retries and dead-letter delivery included, so a retry never waits for a slot again. |
| Async listener fails terminally | A `DeadLetter` is delivered if the listener's `dead_letter` is on; the failure is always logged (`handler.failed`). A sync failure never becomes a dead letter: `publish` returns it. |
| Dead-letter listener fails | Logged; it never produces another dead letter, and the other dead-letter listeners still run. |
| Global middleware and dead letters | The `DeadLetter`s the bus delivers skip global middleware and wildcard listeners, so an allow-list cannot drop failure records. |
| `WhenFull::Drop` listener is full | That listener skips the event (`handler.dropped` WARN); `publish` returns `Ok`, no dead letter. |
| Handler or condition panics | The listener fails with `HandlerPanicked`; never retried. |
| Middleware panics | `publish` fails with `MiddlewarePanicked` and no listener runs (during dead-letter delivery the dead letter is dropped and logged). A panic in an `after` hook is only logged. |
| `stream()` reader is too slow | The stream's buffer drops its oldest events and the next item is `Err(Lagged { missed })`. Streams are lossy by design; use a listener when every event matters. |
| `shutdown` while listeners run | Accepted events, retries, dead letters and follow-up publishes are drained until `shutdown_timeout`. Then the remaining async tasks are cancelled at their next `.await` (side effects may be half done, no dead letter) and `shutdown` returns `ShutdownTimeout`. |
| `shutdown` while `publish_after` is pending | The pending event is cancelled, even if already due. |
| Process crash after `commit_with` committed | The database transaction is committed but the events are **lost**. See [Transactional events](#transactional-events). |

## Handlers and subscriptions

Implement `EventHandler<E>` (async, spawned) or `SyncEventHandler<E>` (sync, runs inline), or pass a closure. Sync and
async handlers, a retry policy, dead letters for async failures, and handling a sync failure:

```rust
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventBusError, EventHandler, HandlerResult, RetryStrategy, SubscriptionPolicy, SyncEventHandler};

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
            dl.event.name(), dl.subscription_id, dl.attempts, dl.error
        );
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;

    // Retries are per listener.
    let retry_policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)));

    let checkout_sub = bus.subscribe_with_policy(AsyncCheckoutHandler, retry_policy)?;
    let _audit_sub = bus.subscribe(SyncAuditHandler)?;
    let _dl_sub = bus.subscribe_dead_letters(DeadLetterLogger)?;

    bus.publish(OrderCheckoutEvent { order_id: 42 }).await?;

    // A failing sync listener is reported to the publisher (no dead letter).
    match bus.publish(OrderCheckoutEvent { order_id: -1 }).await {
        Err(EventBusError::HandlerFailed(failure)) => eprintln!("audit failed after {} attempt(s): {}", failure.attempts, failure.error),
        other => other?,
    }

    checkout_sub.unsubscribe()?;
    bus.shutdown().await?;
    Ok(())
}
```

There are two ways to subscribe handlers (the `#[handler]` macros are [deprecated](#standalone-macros-deprecated)):

1. **Direct runtime subscription**: `bus.subscribe`, `subscribe_with_policy`, `subscribe_dead_letters` (as above). For
   dynamic registration after startup and handler instances you construct yourself.
2. **Descriptor + builder**: implement `HandlerDescriptor` / `DeadLetterDescriptor` yourself, for full control
   over registration logic:

```rust
use std::sync::Arc;
use jaeb::{Deps, EventBus, EventBusError, EventHandler, HandlerDescriptor, HandlerResult, Subscription};

struct OrderPlaced;

struct Db;

struct DbHandler {
    db: Arc<Db>,
}

impl EventHandler<OrderPlaced> for DbHandler {
    async fn handle(&self, _event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
        let _ = &self.db;
        Ok(())
    }
}

struct OrderDescriptor;

impl HandlerDescriptor for OrderDescriptor {
    fn register(&self, bus: &EventBus, deps: &Deps) -> Result<Subscription, EventBusError> {
        let db = deps.get_required::<Arc<Db>>()?.clone();
        bus.subscribe(DbHandler { db })
    }
}

fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().handler(OrderDescriptor).deps(Deps::new().insert(Arc::new(Db))).build()?;
    assert_eq!(bus.stats().total_subscriptions(), 1);
    Ok(())
}
```

Closures and subscriptions:

- async **closures** take the event and bus by value (`|e: E, bus: EventBus| async move { .. }`) and need `E: Clone`, unlike
  sync closures and the handler traits (`&E`): the spawned future must be `Send + 'static`, and stable Rust
  cannot express that for a closure whose future borrows its argument. Each async closure listener gets its own clone;
  implement `EventHandler<E>` to receive `&E` without cloning
- an unannotated closure fails with rustc's "implementation of `FnOnce` is not general enough": annotate the parameter
  types, or wrap it in a helper that infers them (`sync_handler_fn`, `async_handler_fn`, and for middleware
  `middleware_fn`):

  ```rust,ignore
  use jaeb::{async_handler_fn, sync_handler_fn};

  bus.subscribe(sync_handler_fn::<Order, _>(|order, _bus| { println!("{}", order.id); Ok(()) }))?;
  bus.subscribe(async_handler_fn::<Order, _, _>(|order, bus| async move { bus.publish(Shipped(order.id)).await?; Ok(()) }))?;
  ```
- `subscribe*` and `add_middleware` return a `Subscription`; dropping it keeps the listener registered
  (`bus.add_middleware(m)?;`), keep it only to unsubscribe later. `into_guard()` gives a `SubscriptionGuard`
  that unsubscribes (synchronously) on drop. `Subscription::id()` is the `SubscriptionId` reported in `stats()`,
  `DeadLetter::subscription_id` and `HandlerFailed`
- a struct handler is named after its type (`OrderAuditor`) unless it overrides `name()`; a closure handler has no
  name, so name it with `SubscriptionPolicy::default().with_name("..")` (shown in `stats()`, logs, metrics and `DeadLetter::handler_name`)
- handler panics are caught and reported as failures, but Rust's default panic hook still prints the panic message;
  install your own hook (`std::panic::set_hook`) if that output is unwanted

Examples: `examples/basic-pubsub`, `examples/subscription-lifecycle` (unsubscribe and guards),
`examples/panic-safety`, `examples/axum-integration` (an axum app with struct handlers).

## Standalone macros (deprecated)

`#[handler]` and `#[dead_letter_handler]` (feature `macros`, crate `jaeb-macros`) are **deprecated since 0.8.0** and
will be removed before 1.0; every use emits a deprecation warning. They only generated the plain code shown below.
summer-rs users keep [`#[event_listener]`](#summer-rs-integration), which is not deprecated.

### Migrating from the standalone macros

| Macro feature | Plain code |
|---|---|
| `#[handler] async fn f(e: &E)` | a struct implementing `EventHandler<E>`, or an async closure (`async_handler_fn`) |
| `#[handler] fn f(e: &E)` | a struct implementing `SyncEventHandler<E>`, or a sync closure (`sync_handler_fn`) |
| `bus: &EventBus` parameter | the `bus` argument of `handle` |
| `retries`, `retry_strategy`/`retry_base_ms`/`retry_max_ms`, `retry_if` | `.with_max_retries(n)`, `.with_retry_strategy(RetryStrategy::..)`, `.with_retry_if(f)` |
| `dead_letter`, `timeout_ms`, `max_concurrent`, `when_full`, `order`, `name` | `.with_dead_letter(b)`, `.with_timeout(d)`, `.with_max_concurrent(n)`, `.with_when_full(WhenFull::..)`, `.with_order(n)`, `.with_name("..")` |
| `condition = path` | override `EventHandler::condition` / `SyncEventHandler::condition`, or wrap a closure in `Conditional` |
| `Dep<T>` parameters (`Dep` is deprecated too; importing it warns) | a handler struct holding the dependency; resolve it from `Deps` in a `HandlerDescriptor` registered with `EventBusBuilder::handler`, or construct it yourself and `subscribe` it |
| `#[dead_letter_handler]` | a `SyncEventHandler<DeadLetter>` (or `EventHandler<DeadLetter>`) passed to `subscribe_dead_letters` |
| generated `OnOrderHandler` struct | your handler struct (or descriptor) passed to `subscribe*` / `EventBusBuilder::handler` |

Start the policy from `SubscriptionPolicy::default()` (the macros did). A handler, its policy and a condition, before
and after:

```rust,ignore
#[handler(retries = 2, retry_strategy = "fixed", retry_base_ms = 50, order = -1, name = "payment", condition = is_large)]
async fn process_payment(event: &Payment, bus: &EventBus) -> HandlerResult { .. }

#[handler]
fn audit(event: &Payment) -> HandlerResult { .. }

#[dead_letter_handler]
fn on_dead_letter(event: &DeadLetter) -> HandlerResult { .. }
```

```rust
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, EventBusError, EventHandler, HandlerResult, RetryStrategy, SubscriptionPolicy, SyncEventHandler, sync_handler_fn};

#[derive(Debug)]
struct Payment {
    amount: u64,
}

struct PaymentProcessed;

struct ProcessPayment;

impl EventHandler<Payment> for ProcessPayment {
    async fn handle(&self, event: &Payment, bus: &EventBus) -> HandlerResult {
        println!("processing {}", event.amount);
        bus.publish(PaymentProcessed).await?;
        Ok(())
    }

    // `condition = is_large`
    fn condition(&self, event: &Payment) -> bool {
        event.amount >= 100
    }
}

struct OnDeadLetter;

impl SyncEventHandler<DeadLetter> for OnDeadLetter {
    fn handle(&self, dl: &DeadLetter, _bus: &EventBus) -> HandlerResult {
        eprintln!("dead letter: {} after {} attempt(s): {}", dl.event.name(), dl.attempts, dl.error);
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;

    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)))
        .with_order(-1)
        .with_name("payment");
    bus.subscribe_with_policy(ProcessPayment, policy)?;

    // A sync function handler becomes a closure (or a `SyncEventHandler` struct).
    bus.subscribe(sync_handler_fn::<Payment, _>(|event, _bus| {
        println!("audit {}", event.amount);
        Ok(())
    }))?;

    bus.subscribe_dead_letters(OnDeadLetter)?;

    bus.publish(Payment { amount: 250 }).await?;
    bus.shutdown().await
}
```

`Dep<T>` injection becomes a struct field. Resolve it from `Deps` in a `HandlerDescriptor` to keep registering on the
builder (or construct the handler with its dependency and `subscribe` it directly):

```rust,ignore
#[handler(retries = 1)]
async fn notify(event: &OrderPlaced, Dep(mailer): Dep<Arc<Mailer>>) -> HandlerResult { .. }

EventBus::builder().handler(NotifyHandler).deps(Deps::new().insert(mailer)).build()?;
```

```rust
use std::sync::Arc;

use jaeb::{Deps, EventBus, EventBusError, EventHandler, HandlerDescriptor, HandlerResult, Subscription, SubscriptionPolicy};

struct OrderPlaced {
    id: u64,
}

struct Mailer;

struct Notify {
    mailer: Arc<Mailer>,
}

impl EventHandler<OrderPlaced> for Notify {
    async fn handle(&self, event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
        let _mailer = &self.mailer;
        println!("notify order {}", event.id);
        Ok(())
    }
}

/// Replaces the generated `NotifyHandler` descriptor.
struct NotifyDescriptor;

impl HandlerDescriptor for NotifyDescriptor {
    fn register(&self, bus: &EventBus, deps: &Deps) -> Result<Subscription, EventBusError> {
        let mailer = deps.get_required::<Arc<Mailer>>()?.clone();
        bus.subscribe_with_policy(Notify { mailer }, SubscriptionPolicy::default().with_max_retries(1))
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().handler(NotifyDescriptor).deps(Deps::new().insert(Arc::new(Mailer))).build()?;
    bus.publish(OrderPlaced { id: 7 }).await?;
    bus.shutdown().await
}
```

A dead-letter descriptor (`DeadLetterDescriptor`, registered with `EventBusBuilder::dead_letter`) works the same way
with `bus.subscribe_dead_letters(..)`.

## Dependency injection

Handlers hold their dependencies as struct fields (`DbHandler { db: Arc<Db> }`), constructed once at startup; dispatch
only borrows them.

- construct the handler yourself and `bus.subscribe` it, as in [Handlers and subscriptions](#handlers-and-subscriptions)
- or insert the dependencies into `Deps` (`EventBusBuilder::deps`) and resolve them in a `HandlerDescriptor` /
  `DeadLetterDescriptor` registered with `EventBusBuilder::handler` / `dead_letter` (shown above): `build()` fails with
  `ConfigError::MissingDependency` for a missing one, and with `ConfigError::DuplicateDependency` when one type is
  inserted twice. `Deps` is dropped after `build()`
- for non-`Clone` resources, inject `Arc<T>`

Example: `examples/axum-integration` (struct fields).

## Ordering, retries and timeouts

Each listener has one `SubscriptionPolicy { order, max_retries, retry_strategy, retry_if, dead_letter, timeout,
max_concurrent, when_full, name }` (`#[non_exhaustive]`; build via `SubscriptionPolicy::default()` + `with_*`).
Defaults: `order = 0`, `max_retries = 0`, `retry_strategy = RetryStrategy::Fixed(100 ms)`, no `retry_if` (retry every error), `dead_letter = true`,
no `timeout` (bus `handler_timeout`), no `max_concurrent`, `when_full = Wait`, no `name` (the handler's own).

- `subscribe(h)` uses `SubscriptionPolicy::default()`; `subscribe_with_policy(h, policy)` uses `policy`. There is no
  bus-wide default policy: every setting is per listener, except the bus-wide `handler_timeout` (used by async listeners
  without their own `timeout`)
- `timeout`, `max_concurrent`, `when_full` and `dead_letter` apply to **async** listeners only; a sync listener ignores them
  (`#[event_listener]` rejects them at compile time), and `stats()` shows its effective policy (`timeout = None`, `max_concurrent = None`,
  `dead_letter = false`, `policy.name` = the listener's name)
- the default `RetryStrategy` is `Fixed(SubscriptionPolicy::DEFAULT_RETRY_DELAY)` (100 ms). `RetryStrategy::Fixed(d)`,
  `Exponential { base, max }` and `ExponentialWithJitter { base, max }` (needs `0 < base <= max`, else
  `ConfigError::InvalidRetryStrategy`)
- return `Err(jaeb::non_retryable(e))` for permanent errors (declined payment, failed validation): the listener is not
  retried, whatever its `max_retries`. `SubscriptionPolicy::with_retry_if(fn)` decides per error instead. It also sees
  timeouts (as `HandlerTimedOut`), so a predicate written for business errors turns off timeout retries unless it
  matches `HandlerTimedOut` too. A dead letter's `permanent` flag says whether retries were cut short (`non_retryable`,
  `retry_if`, a panic) or ran out
- retries work for **sync** listeners too, but each sync retry delays `publish`; a panicking handler is never retried
- `handler_timeout(d)` (builder) applies to **async** listeners only (a timeout counts as a failed attempt); sync
  listeners are not timed out. `SubscriptionPolicy::with_timeout(d)` overrides it per listener
- a panic fails with `HandlerPanicked` and an async timeout with `HandlerTimedOut` (public error types): match a
  failure with `dead_letter.error.downcast_ref::<HandlerTimedOut>()`

Examples: `examples/retry-strategies`, `examples/panic-safety`.

## Conditional listeners

A listener can skip events, like Spring's `@EventListener(condition = ..)`:

```rust
use jaeb::{Conditional, EventBus, EventBusError, EventHandler, HandlerResult};

struct Order { amount: u64 }

struct BigOrderAlert;

impl EventHandler<Order> for BigOrderAlert {
    async fn handle(&self, _order: &Order, _bus: &EventBus) -> HandlerResult { Ok(()) }

    fn condition(&self, order: &Order) -> bool { order.amount >= 1_000 }
}

fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    bus.subscribe(BigOrderAlert)?;
    // Closures: wrap them (a wrapped struct handler keeps its own name and condition).
    bus.subscribe(Conditional::new(|_: &Order, _: &EventBus| -> HandlerResult { Ok(()) }, |o: &Order| o.amount == 0))?;
    Ok(())
}
```

With `#[event_listener]`: `condition = path::to_fn`.

- the condition runs at dispatch time in the listener's `order` slot, on the publisher's task, before an async
  listener is spawned or takes a `max_concurrent_async` permit or a `max_concurrent` slot: a skipped event costs no
  task and is never counted as dropped
- a skip is not an invocation: no retries, no dead letter, no handler metrics (a `handler.skipped` trace event with the
  `trace` feature)
- a panicking condition counts as that listener's handler panicking: a sync listener fails `publish` with
  `HandlerFailed` (`HandlerPanicked`) and later listeners do not run; an async listener fails terminally (never
  retried) and emits a dead letter if enabled
- dead-letter listeners honor `condition()` too (e.g. to filter on `dl.event.name()`); `DeadLetter` `#[event_listener]`s
  accept the `condition` and `order` attributes (the deprecated `#[dead_letter_handler]` does not)
- keep conditions cheap and non-blocking: they run inline in `publish`

## Concurrency limits

`max_concurrent_async(n)` (builder) caps async handler execution **across the whole bus**; `publish` waits for a permit
(backpressure), except when called directly from inside an async handler **of the same bus**, so its follow-up
publishes do not deadlock (a handler publishing into *another* limited bus waits; two buses that publish into each
other can deadlock at their limits). That exemption does **not** reach tasks the handler spawns: a handler that awaits
a `tokio::spawn`ed (or `spawn_blocking` + `block_on`) task which publishes can wedge the bus once every permit is held.
Publish from the handler itself. A wait of more than 5 s for a permit logs a `publish.permit_wait` warning (one per
waiting publish; with long-running handlers this can also be ordinary backpressure), and `handler_timeout(d)` frees a
stuck handler's permit. `publish_permit_timeout(d)` (opt-in) makes such a wait fail with `EventBusError::PermitTimeout`
after `d` instead of hanging: the waiting listener and every later one for that event are skipped, so a stuck handler
sees the error, fails and frees its permit.

`SubscriptionPolicy::with_max_concurrent(n)` caps one **async** listener at `n`
queued or running invocations:

- `WhenFull::Wait` (default): `publish` **waits** for a free slot, in the listener's order slot and before the bus-wide
  `max_concurrent_async` permit. Slots are FIFO, so with `n = 1` one publisher's events run one at a time in publish
  order. The wait logs `publish.permit_wait` after 5 s and honors `publish_permit_timeout`; a publish from inside an
  async handler of the same bus defers the wait into the spawned task (no self-deadlock); a `publish_and_wait` that
  would need a slot the caller holds fails with `EventBusError::WouldDeadlock`.
- `.with_when_full(WhenFull::Drop)` **drops** events that arrive
  while it is full instead (logged as `handler.dropped`, counted in `eventbus.handler.dropped`, one warning per drop;
  `publish` still returns `Ok` and no dead letter is created): use it where losing an event beats piling up work
  (cache refresh, notifications).
- a slot is held across retries and while the invocation's dead letter is delivered

```rust
use jaeb::{EventBus, EventBusError, HandlerResult, SubscriptionPolicy, WhenFull};

#[derive(Clone)]
struct RefreshCache;

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().max_concurrent_async(16).build()?;
    let policy = SubscriptionPolicy::default().with_max_concurrent(1).with_when_full(WhenFull::Drop);
    bus.subscribe_with_policy(|_: RefreshCache, _: EventBus| async move { HandlerResult::Ok(()) }, policy)?;
    bus.publish(RefreshCache).await?; // never waits: dropped if a refresh is already running
    bus.shutdown().await
}
```

Example: `examples/concurrency-limit` (bus-wide limit, `Wait` ordering, `Drop`).

## Dead letters

When an **async** listener fails terminally (after its retries) and its `dead_letter` setting is on (the default), the
bus publishes a `DeadLetter` to the dead-letter listeners. A terminally failing **sync** listener makes `publish`
return `EventBusError::HandlerFailed` and stops the remaining listeners instead.

- register with `bus.subscribe_dead_letters(h)` or `EventBusBuilder::dead_letter(..)` (a `DeadLetterDescriptor`). It
  takes sync and async handlers (`SyncEventHandler<DeadLetter>`, `EventHandler<DeadLetter>`, or closures: sync
  `|dl: &DeadLetter, _bus: &EventBus| ..`, async `|dl: DeadLetter, _bus: EventBus| async move { .. }`) and forces
  `dead_letter = false` for that listener
- dead-letter listeners run in their `order`, one after another, awaited inside the failing async listener's task:
  async ones are not spawned and take no permit of their own (the failing task keeps its `max_concurrent_async` permit
  and `max_concurrent` slot until they finish), but honor `condition` and the bus `handler_timeout`.
  `publish_and_wait` and `shutdown` wait for them
- a failing dead-letter listener is only logged (`handler.failed`), never becomes another dead letter, and does not
  stop the others
- `DeadLetter` carries `subscription_id`, `handler_name`, `attempts`, `error` (an
  `Arc<dyn Error + Send + Sync>`; `downcast_ref` for the concrete error), `failed_at`, `permanent` and the event as an
  `AnyEvent`: `dead_letter.event.name()` is its type name, `dead_letter.event.downcast_ref::<E>()` recovers it
- global middleware never sees the dead letters the bus delivers, so an allow-list cannot drop failure records. To
  filter dead letters, add middleware for `DeadLetter`; a rejection is logged as a `dead_letter.dropped` warning

```rust
use jaeb::{DeadLetter, EventBus, EventBusError, HandlerResult};

#[derive(Clone, Debug)]
struct Payment { id: u32 }

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    bus.subscribe(|p: Payment, _: EventBus| async move { HandlerResult::Err(format!("gateway down for {}", p.id).into()) })?;
    // Async dead-letter listener: awaited in the failing listener's task.
    bus.subscribe_dead_letters(|dl: DeadLetter, _: EventBus| async move {
        let payment = dl.event.downcast_ref::<Payment>().expect("a Payment failed");
        println!("payment {} failed after {} attempt(s): {}", payment.id, dl.attempts, dl.error);
        Ok(())
    })?;
    bus.publish(Payment { id: 7 }).await?;
    bus.shutdown().await // waits for the failure and its dead-letter delivery
}
```

Example: `examples/dead-letters` (sync, async and closure dead-letter listeners).

## Middleware

Middleware runs before listeners, in registration order; return `MiddlewareDecision::Reject(reason)` to stop the
publish with `EventBusError::MiddlewareRejected` (a middleware that panics gives `EventBusError::MiddlewarePanicked`
instead, so a rejection always means a deliberate decision).

A middleware is for one event type `E`; a middleware for `AnyEvent` is **global** and sees every event type, telling
them apart with `event.name()` / `event.downcast_ref::<X>()` / `event.is::<X>()`. Global middleware runs first, then the
middleware for the published type, each in registration order. Both kinds, async and sync, are registered the same
way: on the builder (`.middleware(m)`), where `build()` installs it before any handler goes live so production and test
wiring share it, or with `bus.add_middleware(m)?` on a running bus, which returns a `Subscription` (dropping it keeps
the middleware registered). `E` is inferred from the middleware; name it with `add_middleware::<E, _, _>(m)` when a
type implements several. Sync middleware can also be a closure with an annotated parameter,
`|event: &AnyEvent| MiddlewareDecision::Continue` (or `|order: &Order| ..`); async middleware must be a type.
Unannotated closures need `middleware_fn::<E, _>(|event| ..)`.

The two traits (both `Send + Sync + 'static`, with `E = AnyEvent` for global middleware):

```rust,ignore
impl Middleware<E> for M {
    async fn process(&self, event: &E) -> MiddlewareDecision { .. }
}
impl SyncMiddleware<E> for M {
    fn process(&self, event: &E) -> MiddlewareDecision { .. }
}
```

```rust
use jaeb::{AnyEvent, EventBus, EventBusError, MiddlewareDecision};

struct Order {
    amount: u64,
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder()
        .middleware(|event: &AnyEvent| {
            println!("publishing {}", event.name());
            MiddlewareDecision::Continue
        })
        .middleware(|order: &Order| {
            if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
        })
        .build()?;
    let err = bus.publish(Order { amount: 0 }).await.unwrap_err();
    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }));
    bus.shutdown().await
}
```

> **Global middleware never sees the dead letters the bus delivers**, so an allow-list that rejects unknown types cannot drop
> failure records. To filter dead letters, register middleware for `DeadLetter`
> (`bus.add_middleware(|dl: &DeadLetter| ..)`); a rejection is logged as a `dead_letter.dropped` warning.

### The `after` hook

Both middleware traits also have an optional sync `after(&self, event: &E, outcome: &PublishOutcome)` hook
(default: no-op). Once the dispatch of a publish ends (all listeners reached, or stopped early by a sync failure,
`PermitTimeout`, `Stopped`, or a middleware rejection/panic), it runs on every middleware whose `process` returned
`Continue`, in **reverse** order (onion). `outcome.result` is what the dispatch returns (`Err(MiddlewareRejected)` when a
later middleware rejected), `outcome.elapsed` the time since the middleware chain started, and `outcome.async_spawned` the
number of async listener tasks spawned, whose results are **not** included (use `publish_and_wait`, metrics or the
`handler.failed` log for those; `publish_and_wait` also calls `after` before waiting). A middleware that rejected or
panicked gets no `after`; a panicking `after` is logged as `middleware.after_panicked` and never changes the result.
A publish future dropped mid-dispatch (e.g. `tokio::time::timeout` around a `publish` waiting for a full listener) still
calls each of those `after` hooks once, with `outcome.cancelled = true` (`result` is then a meaningless `Ok(())`).
`DeadLetter` middleware gets its `after` for dead-letter deliveries too (`async_spawned` is 0).

```rust
use jaeb::{AnyEvent, EventBus, EventBusError, MiddlewareDecision, PublishOutcome, SyncMiddleware};

struct Timing;

impl SyncMiddleware<AnyEvent> for Timing {
    fn process(&self, _event: &AnyEvent) -> MiddlewareDecision {
        MiddlewareDecision::Continue
    }

    fn after(&self, event: &AnyEvent, outcome: &PublishOutcome<'_>) {
        println!("{}: ok={} in {:?}", event.name(), outcome.result.is_ok(), outcome.elapsed);
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().middleware(Timing).build()?;
    bus.publish(42_u32).await?;
    bus.shutdown().await
}
```

Example: `examples/middleware` (global and typed middleware, rejection, `after`).

## Wildcard listeners

`bus.subscribe_all(h)` registers a listener for **every** event type; it is short for `subscribe::<AnyEvent, _, _>(h)`,
and `subscribe_with_policy::<AnyEvent, _, _>(h, policy)` (or a `HandlerDescriptor` subscribing `AnyEvent`) sets a policy. It
receives an `AnyEvent` (`name()`, `is::<E>()`, `downcast_ref::<E>()`, `event_type_id()`, `as_any()`; cloning is cheap):

```rust
use jaeb::{AnyEvent, EventBus, EventBusError, HandlerResult};

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    let _audit = bus.subscribe_all(|event: &AnyEvent, _: &EventBus| -> HandlerResult {
        println!("published: {}", event.name());
        Ok(())
    })?;
    // async: bus.subscribe_all(|event: AnyEvent, bus: EventBus| async move { .. })
    bus.publish(42_u32).await?;
    bus.shutdown().await
}
```

A wildcard listener behaves like a listener of each type: after middleware, in the same `order` walk as typed
listeners (ties by subscription order), with the usual sync/async semantics, retries, timeout, `condition`
(`Conditional::new(h, |e: &AnyEvent| e.is::<Order>())`), `max_concurrent` and `publish_and_wait`. A failing sync wildcard
fails the publish with `HandlerFailed`; an async one's dead letter carries the original event and type name. It never
receives `DeadLetter`s (use `subscribe_dead_letters`). `stats()` lists wildcards once, in `wildcard_subscriptions`
(not per type in `subscriptions_by_event`). Middleware for `AnyEvent` is global middleware (see [Middleware](#middleware)).
Publishing an `AnyEvent` (or `next`/`stream`/`record` of it) is rejected with `UnsupportedEventType`.

### Publishing an `Arc`

Event types are matched exactly, so `Arc<X>` and `Box<X>` would be event types of their own that no `X` listener
sees: every entry point (`publish*`, `subscribe*`, `add_middleware`, `next`, `stream`, `record`, transactional
`publish`, `publish_after`) rejects them with `EventBusError::UnsupportedEventType`. Listeners subscribe `X`;
publish an already shared `Arc<X>` without copying via `bus.publish_arc(arc)`, and a
`Box<X>` as `bus.publish(*boxed)`. Detection is by type name, so a user type itself named `Arc` or `Box` with generic
parameters is rejected too. A reference event type is rejected the same way (the message tells them apart); it usually comes from an
async closure written `|e: &X, bus: EventBus|`, which must take the event by value: `|e: X, bus: EventBus| async move { .. }`.

Example: `examples/wildcard-listeners` (`subscribe_all`, `AnyEvent`, `publish_arc`).

## Event streams and `next`

`bus.next::<E>()` waits for the next `E`, handy in tests and request/response flows:

```rust,ignore
let shipped = bus.next::<OrderShipped>(); // registered here, before the publish
bus.publish(OrderPlaced { id: 1 }).await?;
let shipped: Arc<OrderShipped> = tokio::time::timeout(Duration::from_secs(5), shipped).await??;
```

It behaves like a one-shot listener that runs before every regular listener of `E` (whatever their `order`): it sees
only events that pass middleware, a failing sync listener cannot hide the event from it, and it takes exactly one event
without consuming it for anybody else. It is not counted in `stats()` and needs no `E: Clone`. Dropping the future
unregisters it; `shutdown` (or dropping every bus handle) resolves a pending one to `Err(Stopped)`. `next::<DeadLetter>()`
works too.

`bus.stream::<E>()` gives every later `E` as a `futures_util::Stream` of `Result<Arc<E>, Lagged>`, with the same
semantics (registered when called, after middleware, before listeners, not in `stats()`). Publishers never wait for it:
it buffers `EventBus::DEFAULT_STREAM_CAPACITY` (1024) unread events (`stream_with_capacity(n)` to change it), and when
full drops the oldest, reported as `Err(Lagged { missed })`. It ends after `shutdown` (once the drain is done, so
follow-ups of in-flight work are still seen) or when every bus handle is dropped.

```rust
use futures_util::StreamExt;
use jaeb::{EventBus, EventBusError};

struct OrderPlaced { id: u64 }

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    let mut orders = bus.stream::<OrderPlaced>();
    bus.publish(OrderPlaced { id: 1 }).await?;
    bus.shutdown().await?;

    while let Some(order) = orders.next().await {
        match order {
            Ok(order) => println!("order {}", order.id),
            Err(lagged) => eprintln!("{lagged}"),
        }
    }
    Ok(())
}
```

Example: `examples/event-streams` (a consumer task, lag with a small buffer, `next`).

## Delayed publishing

`bus.publish_after(delay, event)` publishes later, from a background task (a sync call, usable from sync listeners); for
an absolute `tokio::time::Instant` pass `at.saturating_duration_since(Instant::now())`. When the time comes the event is dispatched like `publish_detached`; failures are logged as
`publish_after.failed`.

```rust,ignore
let reminder = bus.publish_after(Duration::from_secs(60), PaymentReminder { order_id: 1 })?;
// ... payment arrived in time:
reminder.cancel(); // true if it was still pending
```

- not durable: scheduled events live in memory only, and `shutdown` (or dropping every bus handle) cancels the pending
  ones, logging one WARN `publish_after.cancelled` with their `count`
- not in flight: `wait_idle()` and the shutdown drain never wait for a delay; `stats().scheduled_pending` counts them
- once shutdown has started a pending event is never delivered, even if its time already passed; one that fired before
  is a normal in-flight publish that shutdown drains
- dropping the returned `ScheduledPublish` does not cancel it; `publish_after` on a stopped bus returns `Stopped`
- needs a Tokio runtime with the time driver enabled (`#[tokio::main]` has it)

Example: `examples/delayed-publish` (`publish_after`, an absolute instant, `cancel`, shutdown cancels).

## Transactional events

Buffer events while a unit of work (e.g. a database transaction) is open and publish them only once it succeeded,
like Spring's `@TransactionalEventListener(phase = AFTER_COMMIT)`:

```rust
use jaeb::{EventBus, EventBusError, HandlerResult, sync_handler_fn};

struct OrderPlaced { id: u64 }
struct InvoiceIssued { order_id: u64 }

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    bus.subscribe(sync_handler_fn::<OrderPlaced, _>(|e, _| -> HandlerResult { println!("order {}", e.id); Ok(()) }))?;

    let mut events = bus.transactional();
    events.publish(OrderPlaced { id: 1 })?; // buffered only
    events.publish(InvoiceIssued { order_id: 1 })?;
    // ... commit the database transaction; on failure call `events.rollback()` (or just drop `events`) ...
    events.commit().await?; // publishes both, in order, through the normal `publish`
    Ok(())
}
```

- `publish` is sync and only buffers; it rejects reference event types eagerly. Nothing is dispatched before `commit`.
- `commit` publishes every event in buffer order (middleware, listener order and failure semantics apply then). A failing
  publish does not stop the rest; the first error is returned and later ones are logged as `transactional.publish_failed`.
  On `Stopped` the remaining events are discarded.
- `rollback()` or dropping the scope discards the buffer (`transactional.discarded` debug event).
- `TransactionalEvents` is `Send + Sync` and holds a strong `EventBus`: keep it short-lived.
- The `sqlx` feature adds `events.commit_with(tx)`: the database transaction commits first and the events are published
  only if that succeeded (works in axum, summer-rs or anywhere else):

```rust,ignore
// jaeb = { version = "0.8", features = ["sqlx"] }
use jaeb::CommitError;

async fn place_order(pool: &sqlx::PgPool, bus: &EventBus, id: i64) -> Result<(), CommitError<sqlx::Error>> {
    let mut tx = pool.begin().await.map_err(CommitError::Database)?;
    let mut events = bus.transactional();
    sqlx::query("INSERT INTO orders (id) VALUES ($1)").bind(id).execute(&mut *tx).await.map_err(CommitError::Database)?;
    events.publish(OrderPlaced { id }).map_err(CommitError::Events)?; // buffered only
    events.commit_with(tx).await // DB commit first, then the events
}
```

A failed DB commit discards the events (`CommitError::Database`); after a successful one, the first publish error is
`CommitError::Events` (the remaining events were still published, unless the bus stopped mid-commit). If the bus is
already stopped and events are buffered, the transaction is rolled back instead (`CommitError::Stopped`), so data is
never committed without its events. `CommitError::is_committed()` is `true` only for `Events`: the data is saved, so an
HTTP handler should log it and still answer success (an error response makes the client retry a write that already
happened); after `Events(Stopped)` the remaining events are lost. Returning early drops both: the transaction rolls back
and nothing is published. Other transaction types: implement `jaeb::DbTransaction` (`persistence` feature) on a
newtype. The adapters live in the `jaeb-persistence` crate, which the features pull in.

This is not an outbox: the events live only in memory. If the process crashes after the commit and before every
listener ran, the data is committed and the events are lost. When every event must be delivered, write the
events into the same transaction (an outbox table) and publish them from there.

## Graceful shutdown

- `shutdown` marks the bus stopped, drains accepted publishes, then waits for queued and running async work (retries
  and dead letters included). It can be called repeatedly: every call waits for the same drain (or returns at once
  after a timed-out drain) and returns `Ok(())` or `ShutdownTimeout`, never `Stopped`
- `shutdown_timeout` defaults to **30 s** (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`), so a listener that keeps
  re-publishing or a wedged bus cannot hang process exit. `shutdown_timeout_unbounded()` waits for every accepted event
  and its follow-ups instead, however long that takes
- `shutdown_timeout(d)` bounds the drain: when it passes, async listener tasks still running are **aborted** mid-run
  (their side effects may be half done) and `shutdown` returns `ShutdownTimeout`; later `shutdown` calls report
  `ShutdownTimeout` again, so every caller learns that work was lost
- after shutdown every operation returns `EventBusError::Stopped`, except `stats()`, which keeps working
- dropping every `EventBus` handle without `shutdown` lets already-queued async listeners run to completion, but nothing
  waits for them or reports their outcome; call `shutdown` to drain deterministically

To stop long work gracefully instead of being aborted, race it against `bus.stopping()` (resolves once `shutdown`
starts, or the bus is dropped; cancel-safe, does not keep the bus alive); `bus.shutdown_deadline()` is the instant the drain
aborts remaining tasks (`None` while running or with `shutdown_timeout_unbounded()`):

```rust
use std::time::Duration;

use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};

struct Import;

struct Importer;

impl EventHandler<Import> for Importer {
    async fn handle(&self, _event: &Import, bus: &EventBus) -> HandlerResult {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(3600)) => Ok(()),
            () = bus.stopping() => {
                println!("saving checkpoint, {:?} left", bus.shutdown_deadline());
                Ok(())
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().shutdown_timeout(Duration::from_secs(5)).build()?;
    bus.subscribe(Importer)?;
    bus.publish(Import).await?;
    bus.shutdown().await // returns as soon as the importer saved its checkpoint
}
```

Example: `examples/graceful-shutdown` (clean drain, timeout abort, `stopping()` / `shutdown_deadline()`).

## Introspection

`bus.stats()` returns a `BusStats` snapshot; it still works after `shutdown`, to inspect the final state.
`stats.listeners_for::<E>()` lists one event type's listeners in dispatch order, each with its `policy` (order,
retries, timeout, dead_letter) and `is_async`, so a test can assert the wiring. `wildcard_subscriptions` lists
wildcard listeners, `scheduled_pending` the pending delayed publishes. Event names (stats keys, logs, metric labels)
are `std::any::type_name::<E>()`, so they change when a type moves to another module.

Example: `examples/introspection`; `examples/jaeb-visualizer` (a TUI that visualizes bus activity) and
`examples/observability-stack` (Grafana, Prometheus, Loki and Tempo with the `metrics` and `trace` features).

## Errors

Every `EventBusError` variant except the unit ones and `HandlerFailed` is a `#[non_exhaustive]` struct variant: match
it with `matches!(err, EventBusError::MiddlewareRejected { .. })` or bind fields with `{ reason, .. }`. `HandlerFailed`
boxes a `HandlerFailure`: `EventBusError::HandlerFailed(failure) => failure.attempts`.

| Variant | Shape | When |
|---|---|---|
| `Stopped` | unit | the bus no longer accepts the operation (after `shutdown`) |
| `ShutdownTimeout` | unit | the drain exceeded `shutdown_timeout`; remaining async work was aborted (also from `publish_and_wait` whose listener was aborted) |
| `InvalidConfig` | `{ error: ConfigError }` | a bad builder setting or subscription policy, a missing or duplicate dependency |
| `UnsupportedEventType` | `{ type_name }` | a reference (`&X`) or wrapper (`Arc<X>`, `Box<X>`, `AnyEvent`) event type |
| `WouldDeadlock` | unit | `publish_and_wait` inside a limited bus's async listener, or for a listener slot the caller holds |
| `MiddlewareRejected` | `{ event_name, reason }` | a middleware returned `MiddlewareDecision::Reject` |
| `MiddlewarePanicked` | `{ event_name, message }` | a middleware panicked |
| `PermitTimeout` | `{ event_name, timeout }` | `publish` waited longer than `publish_permit_timeout` for a `max_concurrent_async` permit |
| `HandlerFailed` | `(Box<HandlerFailure>)` | a sync listener failed terminally |
| `AsyncHandlersFailed` | `{ event_name, failures: Vec<HandlerFailure> }` | `publish_and_wait`: async listeners failed terminally (`failures` in dispatch order; `source()` is the first one's error) |

`HandlerFailure` (`#[non_exhaustive]`): `{ event_name, subscription_id, handler_name, attempts, error, permanent }`;
`permanent` means the same as `DeadLetter::permanent` (retries cut short by `NonRetryable`, `retry_if` or a panic).

`ConfigError`: `ZeroConcurrency`, `ZeroHandlerTimeout` (unit), `InvalidRetryStrategy { base, max }`,
`DuplicateDependency { type_name }`, `MissingDependency { type_name }`.

`HandlerFailed` displays as `listener #N ('name') failed for <event> after <n> attempt(s)` (the name part only
when the listener has one); the handler's error is its `source()` and its `error` field, so error reporters
(`anyhow`'s `{:#}`, `tracing`) print the chain without repeating it.

## Testing

Build the bus from the same builder function the app uses (middleware included). With the `testing` feature (enable it
in `[dev-dependencies]`), `bus.record::<E>()` records every later `E` (after middleware) in an unbounded buffer, so a
test can assert on what was published:

```rust
use std::time::Duration;

use jaeb::{EventBus, HandlerResult};

#[derive(Clone)]
struct OrderPlaced { id: u64 }
struct OrderShipped { id: u64 }

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bus = EventBus::builder().build()?; // in a real test: the app's own builder
    bus.subscribe(|o: OrderPlaced, bus: EventBus| async move {
        bus.publish(OrderShipped { id: o.id }).await?;
        HandlerResult::Ok(())
    })?;

    let shipped = bus.record::<OrderShipped>(); // registered before the publish
    bus.publish(OrderPlaced { id: 42 }).await?;
    // Bounded, so a missing event fails the test instead of hanging it.
    shipped.wait_for(1, Duration::from_secs(1)).await?;
    assert_eq!(shipped.events()[0].id, 42);
    bus.shutdown().await?;
    Ok(())
}
```

`events()`, `last()`, `len()`, `is_empty()` and `clear()` read the recording, which stays readable after `shutdown`;
`wait_for` fails with `WaitTimeout { expected, got }`. Dropping the recorder unregisters it.

To check a single event, `bus.next::<E>()` is shorter (no feature needed): it registers when called (before the
publish), sees only events that pass middleware, and runs before every listener, so a failing sync listener cannot
hide the event:

```rust,ignore
let shipped = bus.next::<OrderShipped>();
bus.publish(OrderPlaced { id: 1 }).await.expect("publish");
let shipped: Arc<OrderShipped> = tokio::time::timeout(Duration::from_secs(5), shipped).await.expect("no OrderShipped").expect("bus stopped");
```

`bus.wait_idle()` waits until async listeners and their follow-ups are done (wrap it in `tokio::time::timeout`), and
`stats().listeners_for::<E>()` lets a test assert the wiring.

Example: `examples/testing-recorder` (`cargo test -p testing-recorder`).

## summer-rs integration

[`summer-jaeb`](summer-jaeb) registers the bus as a summer-rs plugin and auto-registers every `#[event_listener]`
function via `inventory`. `#[event_listener]` accepts policy attributes mirroring `SubscriptionPolicy` (`retries`,
`retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `condition`, `dead_letter`, `timeout_ms`, `max_concurrent`,
`when_full`, `order`, `name`); injected
components use `Component(name): Component<Type>` parameters. With `#[event_listener]`, equal `order` values have no
defined relative order (as in Spring), because registration follows `inventory` link order; give distinct values when
order matters. The plugin reads its `[jaeb]` config section and calls `EventBus::shutdown()` from a summer shutdown
hook (honouring `shutdown_timeout_ms`). An invalid `[jaeb]` section (wrong types, unknown keys) panics at startup.

See the [summer-jaeb README](summer-jaeb/README.md) and `examples/summer-jaeb-demo`.

## Examples

Run one with `cargo run -p <name>` (each exits on its own), except the testing example (`cargo test -p testing-recorder`)
and the long-running apps (axum, summer, observability, visualizer).

| Example | Shows |
|---|---|
| `basic-pubsub` | async and sync listeners, `order`, sync and async closures |
| `subscription-lifecycle` | `unsubscribe`, `SubscriptionGuard` |
| `retry-strategies` | fixed, exponential and jittered retries |
| `dead-letters` | sync, async and closure dead-letter listeners, `event.downcast_ref` |
| `panic-safety` | a panicking handler reported as `HandlerFailed` |
| `middleware` | global and typed middleware, rejection, the `after` hook |
| `concurrency-limit` | `max_concurrent_async`, per-listener `max_concurrent` with `WhenFull::Wait` and `WhenFull::Drop` |
| `graceful-shutdown` | clean drain, timeout abort, `stopping()` / `shutdown_deadline()` |
| `introspection` | `stats()`, `is_running()` |
| `event-streams` | `stream()`, lag handling, `next()` |
| `delayed-publish` | `publish_after`, `cancel`, shutdown cancels pending events |
| `wildcard-listeners` | `subscribe_all`, `AnyEvent`, `publish_arc` |
| `testing-recorder` | `record()` in `#[tokio::test]`s (feature `testing`) |
| `axum-integration` | an axum REST app publishing domain events |
| `summer-jaeb-demo` | summer-rs plugin + `#[event_listener]` |
| `observability-stack` | Grafana + Prometheus + Loki + Tempo |
| `jaeb-visualizer` | TUI visualizer for bus activity |
