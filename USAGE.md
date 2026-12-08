# Usage Guide

This guide explains the supported subscription and dependency patterns in `jaeb`
0.6+. Registry operations (`subscribe*`, `build`, `unsubscribe`) are synchronous; only
`publish` and `shutdown` are `async`.

## Subscription Paths

There are three valid ways to subscribe handlers.

### 1) Macro + Builder descriptors

Use `#[handler]` / `#[dead_letter_handler]`, then register the generated struct via
`EventBus::builder()`. The struct is the function name in PascalCase plus `Handler` (`on_order` → `OnOrderHandler`);
the function itself is left untouched and callable. The struct has the function's visibility, so make the function `pub(crate)` to register it from another module of the same crate, or `pub` (with public
event types) to register it from `main.rs` or `tests/` when the handlers live in a library: those are separate crates.
Plain `pub` warns when the event type is private.

```rust,ignore
use jaeb::{DeadLetter, EventBus, HandlerResult, dead_letter_handler, handler};

struct OrderPlaced;

#[handler]
async fn on_order(_event: &OrderPlaced) -> HandlerResult {
    Ok(())
}

#[dead_letter_handler]
fn on_dead_letter(_event: &DeadLetter) -> HandlerResult {
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let bus = EventBus::builder()
        .handler(OnOrderHandler)
        .dead_letter(OnDeadLetterHandler)
        .build()?;

    bus.shutdown().await
}
```

When to use it:

- You want concise handler declarations.
- You want builder-time dependency injection with `Deps`.
- You want policy attributes (`retries`, `dead_letter`, `order`, etc.) on handlers.

### 2) Direct runtime subscription (`bus.subscribe*`)

Build a bus, then subscribe handlers directly with `subscribe`,
`subscribe_with_policy`, and `subscribe_dead_letters`.

```rust,ignore
use std::time::Duration;
use jaeb::{EventBus, EventHandler, HandlerResult, RetryStrategy};

struct OrderPlaced;

struct EmailHandler;

impl EventHandler<OrderPlaced> for EmailHandler {
    async fn handle(&self, _event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let bus = EventBus::builder().build()?;

    // `subscribe_with_policy` replaces the bus default policy: start from it to keep bus-wide settings.
    let policy = bus
        .default_policy()
        .with_max_retries(2)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::from_millis(50)));

    let _sub = bus.subscribe_with_policy(EmailHandler, policy)?;

    // closures also work:
    let _sync_sub = bus.subscribe::<OrderPlaced, _, _>(|_event: &OrderPlaced, _bus: &EventBus| Ok(()))?;

    bus.shutdown().await
}
```

When to use it:

- You want dynamic/conditional registration after startup.
- You construct handler instances yourself.
- You do not need builder descriptors.

### 3) Manual descriptor + Builder

Implement `HandlerDescriptor` / `DeadLetterDescriptor` yourself and pass the
descriptor to the builder.

```rust,ignore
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
```

When to use it:

- You want full control over registration logic.
- You need custom descriptor behavior not expressed by macro attrs.

## Dependency Paths

There are two main ways to provide dependencies.

### A) Builder DI with `Deps` + `Dep<T>`

Dependencies are inserted into `Deps` and resolved at `build()` time.

```rust,ignore
use std::sync::Arc;
use jaeb::{Dep, Deps, EventBus, HandlerResult, handler};

struct Db;

struct OrderPlaced;

#[handler]
async fn with_destructure(_event: &OrderPlaced, Dep(db): Dep<Arc<Db>>) -> HandlerResult {
    let _ = db;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let db = Arc::new(Db);
    let bus = EventBus::builder()
        .handler(WithDestructureHandler)
        .deps(Deps::new().insert(db))
        .build()?;
    bus.shutdown().await
}
```

Notes:

- Supported parameter forms:
    - `Dep(name): Dep<T>` (recommended): `name` is `&T`
    - `name: Dep<T>`: the macro rewrites it to `Dep<&T>`, so `name.0` is `&T` (and `name.0.0` if `T` is a tuple struct)
    - `bus: &EventBus` (at most one, `#[handler]` only): the dispatching bus, for publishing follow-up events
- The function stays callable under its own name (with the rewritten `Dep<&T>` parameters), so it can be
  unit-tested without a bus: `with_destructure(&OrderPlaced, Dep(&db)).await`.
- Missing dependencies return `EventBusError::MissingDependency` at build time.
- `T` must be `Clone`: it is cloned once at `build()`. Each event gets a borrow, so `Dep(name)` binds `name: &T` (no per-event clone). For non-`Clone` resources, inject `Arc<T>`.

### B) Self-contained handlers (no `Deps`)

Construct handler structs manually with their own fields and subscribe directly.

```rust,ignore
use std::sync::Arc;
use jaeb::{EventBus, EventHandler, HandlerResult};

struct Db;

struct OrderPlaced;

struct DbHandler {
    db: Arc<Db>,
}

impl EventHandler<OrderPlaced> for DbHandler {
    async fn handle(&self, _event: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
        let _ = &self.db;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let bus = EventBus::builder().build()?;
    let db = Arc::new(Db);
    let _sub = bus.subscribe(DbHandler { db })?;
    bus.shutdown().await
}
```

## Dead-letter specifics

- Use `#[dead_letter_handler]` for dead-letter functions.
- Dead-letter handlers are sync-only and receive `&DeadLetter`.
- `#[dead_letter_handler]` rejects policy attributes; only `name = ".."` is accepted (shown in `stats()`).
- Register via `EventBusBuilder::dead_letter(...)` or `bus.subscribe_dead_letters(...)`.
- `subscribe_dead_letters` also accepts a sync closure: `bus.subscribe_dead_letters(|dl: &DeadLetter, _bus: &EventBus| { eprintln!("{}", dl.event_name); Ok(()) })`.
- Dead letters are emitted only for **async** listener failures (after retries, when
  `dead_letter` is enabled). A terminally failing **sync** listener makes `publish` return
  `EventBusError::HandlerFailed` and stops the remaining listeners instead.
- `DeadLetter.error` is an `Arc<dyn Error + Send + Sync>`; use `downcast_ref` to get the concrete error.
- Dead-letter recursion is prevented: failures in dead-letter handlers do not
  emit additional dead letters, and one failing dead-letter listener does not stop the others.

## Middleware (brief)

Middleware registration is independent of the handler descriptor patterns above.
Use:

- `add_middleware` / `add_sync_middleware` for global middleware
- `add_typed_middleware` / `add_typed_sync_middleware` for event-type-scoped middleware

Prefer registering middleware on the builder, so all wiring (and your tests, which reuse it) stays in one place;
`build()` installs it before any handler goes live:

```rust,ignore
let bus = EventBus::builder().sync_middleware(AllowList).handler(OnOrderHandler).build()?;
```

`add_*middleware` on a running bus returns a `Subscription`. Dropping it keeps the middleware registered; keep it only if
you want to remove the middleware later:

```rust,ignore
bus.add_sync_middleware(AllowList)?;
```

The four traits (all `Send + Sync + 'static`; reject with `MiddlewareDecision::Reject(reason)`):

```rust,ignore
// Global, sees every event as `&(dyn Any + Send + Sync)` (downcast to inspect it):
impl Middleware for M { async fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision { .. } }
impl SyncMiddleware for M { fn process(&self, event_name: &'static str, event: &(dyn Any + Send + Sync)) -> MiddlewareDecision { .. } }
// Typed, sees only `E`:
impl TypedMiddleware<E> for M { async fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision { .. } }
impl TypedSyncMiddleware<E> for M { fn process(&self, event_name: &'static str, event: &E) -> MiddlewareDecision { .. } }
```

> **Global middleware never sees the dead letters the bus delivers**, so an allow-list that rejects unknown types cannot drop
> failure records. To filter dead letters, register typed middleware for `DeadLetter`
> (`bus.add_typed_sync_middleware::<DeadLetter, _>(..)`); a rejection is logged as a `dead_letter.dropped` warning.

See `examples/middleware`.

## Testing

Build the bus from the same builder function the app uses (middleware included), and capture events with a sync
listener:

```rust,ignore
/// Subscribe a listener that records every `E` published on `bus`.
fn capture<E: Clone + Send + Sync + 'static>(bus: &EventBus) -> Arc<Mutex<Vec<E>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    // Run first, so a failing sync listener (which stops later listeners) cannot hide the event.
    let policy = bus.default_policy().with_order(i32::MIN);
    bus.subscribe_with_policy(
        move |e: &E, _: &EventBus| -> HandlerResult {
            sink.lock().expect("capture lock").push(e.clone());
            Ok(())
        },
        policy,
    )
    .expect("subscribe capture");
    seen
}

#[tokio::test]
async fn shipping_publishes_order_shipped() {
    let bus = wiring().build().expect("build"); // the app's own EventBusBuilder
    let shipped = capture::<OrderShipped>(&bus);

    bus.publish(OrderPlaced { id: 1 }).await.expect("publish");
    // async listeners and their follow-ups are done; the timeout turns a hang into a test failure
    tokio::time::timeout(Duration::from_secs(5), bus.wait_idle()).await.expect("bus did not become idle");

    assert_eq!(shipped.lock().unwrap().len(), 1);
}
```
