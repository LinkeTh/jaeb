# Migrating from jaeb 0.7 to 0.8

This guide covers every breaking change between `jaeb` / `summer-jaeb` 0.7 and 0.8, plus the behavior changes that
still compile but act differently. The full list is in the [CHANGELOG](CHANGELOG.md#080---2026-12-11). Snippets marked
"0.7" show the old code; the "0.8" snippets compile against this release.

## At a glance

Ordered by how likely you are to hit it:

- [ ] A listener with `max_concurrent` now makes `publish` **wait** when full instead of dropping the event: add
      `.with_when_full(WhenFull::Drop)` to keep dropping ([details](#max_concurrent-waits-instead-of-dropping)).
- [ ] Middleware: one `Middleware<E>` / `SyncMiddleware<E>` pair, no `event_name` argument, one `add_middleware`
      ([details](#middleware)).
- [ ] `DeadLetter::event_name` / `event_as` are gone: use `dl.event.name()` / `dl.event.downcast_ref::<E>()`
      ([details](#deadletter-fields)).
- [ ] `EventBusError::HandlerFailed { .. }` is `HandlerFailed(Box<HandlerFailure>)`; `MissingDependency` and reference
      event types moved ([details](#error-variants)).
- [ ] The bus-wide default subscription policy is removed ([details](#default-subscription-policy-removed)).
- [ ] summer-jaeb: `handler_timeout_secs` / `shutdown_timeout_secs` are now `*_ms`; an old key fails startup
      ([details](#summer-jaeb)).
- [ ] summer-jaeb: `#[event_listener]` passes `Component<T>` by reference ([details](#summer-jaeb)).
- [ ] `#[handler]`, `#[dead_letter_handler]` and `Dep<T>` are deprecated ([details](#deprecated-standalone-macros)).
- [ ] Publishing `Arc<X>` / `Box<X>` is rejected with `UnsupportedEventType`: use `publish_arc` / `*boxed`
      ([details](#arc-and-box-event-types-are-rejected)).
- [ ] Smaller API changes: `SubscriptionPolicy::retry_strategy` is not an `Option`, `BusStats::total_subscriptions()` is
      a method, `registered_event_types` is gone, `jaeb::deps` is private, `ConfigError::AsyncDeadLetterListener` is gone
      ([details](#smaller-api-changes)).

## `max_concurrent` waits instead of dropping

Compiles unchanged, behaves differently. In 0.7 a listener at its `max_concurrent` limit dropped the event
(`handler.dropped` WARN). In 0.8 `publish` waits for a free slot (FIFO, so `max_concurrent = 1` runs one publisher's
events in order), logs `publish.permit_wait` after 5 s and honours `publish_permit_timeout`. Restore the old behavior
per listener:

```rust
use jaeb::{EventBus, EventBusError, HandlerResult, SubscriptionPolicy, WhenFull};

#[derive(Clone)]
struct RefreshCache;

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    let policy = SubscriptionPolicy::default().with_max_concurrent(1).with_when_full(WhenFull::Drop);
    bus.subscribe_with_policy(|_: RefreshCache, _: EventBus| async move { HandlerResult::Ok(()) }, policy)?;
    bus.publish(RefreshCache).await?;
    bus.shutdown().await
}
```

With the macros: `#[event_listener(max_concurrent = 1, when_full = "drop")]`. A `publish_and_wait` that would need a
slot the calling task already holds fails with `EventBusError::WouldDeadlock` instead of hanging.

## Middleware

`Middleware`, `SyncMiddleware`, `TypedMiddleware<E>` and `TypedSyncMiddleware<E>` became `Middleware<E>` (async) and
`SyncMiddleware<E>` (sync). Global middleware is middleware for `AnyEvent`. `process` lost the `event_name` argument.
`add_middleware` / `EventBusBuilder::middleware` register every kind; `add_sync_middleware`, `add_typed_middleware`,
`add_typed_sync_middleware`, the builder's `sync_middleware` / `typed_middleware` / `typed_sync_middleware`,
`sync_middleware_fn` and `typed_sync_middleware_fn` are gone (`middleware_fn::<E, _>` replaces the last two).

0.7:

```rust,ignore
struct Audit;
impl SyncMiddleware for Audit {
    fn process(&self, event_name: &'static str, _event: &(dyn Any + Send + Sync)) -> MiddlewareDecision {
        println!("publishing {event_name}");
        MiddlewareDecision::Continue
    }
}
struct NoEmptyOrders;
impl TypedSyncMiddleware<Order> for NoEmptyOrders {
    fn process(&self, _event_name: &'static str, order: &Order) -> MiddlewareDecision { .. }
}
let bus = EventBus::builder().sync_middleware(Audit).build()?;
bus.add_typed_sync_middleware::<Order, _>(NoEmptyOrders)?;
bus.add_sync_middleware(sync_middleware_fn(|name, _event| MiddlewareDecision::Continue))?;
```

0.8:

```rust
use jaeb::{AnyEvent, EventBus, EventBusError, MiddlewareDecision, SyncMiddleware};

struct Order {
    amount: u64,
}

struct Audit;
impl SyncMiddleware<AnyEvent> for Audit {
    fn process(&self, event: &AnyEvent) -> MiddlewareDecision {
        println!("publishing {}", event.name()); // also event.is::<X>(), event.downcast_ref::<X>()
        MiddlewareDecision::Continue
    }
}

struct NoEmptyOrders;
impl SyncMiddleware<Order> for NoEmptyOrders {
    fn process(&self, order: &Order) -> MiddlewareDecision {
        if order.amount > 0 { MiddlewareDecision::Continue } else { MiddlewareDecision::Reject("empty order".into()) }
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().middleware(Audit).build()?;
    bus.add_middleware(NoEmptyOrders)?;
    bus.add_middleware(|_event: &AnyEvent| MiddlewareDecision::Continue)?; // closure: annotate the parameter
    bus.publish(Order { amount: 1 }).await?;
    bus.shutdown().await
}
```

Async middleware is the same with `impl Middleware<E> for M { async fn process(&self, event: &E) -> MiddlewareDecision }`.
If a type implements the trait for several event types, name it: `add_middleware::<Order, _, _>(m)`. Both traits gained
an optional `after` hook (see USAGE.md).

## `DeadLetter` fields

`DeadLetter::event` is an `AnyEvent` (was `Arc<dyn Any + Send + Sync>`); `event_name` and `event_as` are removed.

0.7:

```rust,ignore
fn on_dead_letter(dl: &DeadLetter) {
    if let Some(order) = dl.event_as::<Order>() { .. }
    eprintln!("{} failed", dl.event_name);
}
```

0.8:

```rust
use jaeb::DeadLetter;

struct Order {
    id: u64,
}

fn on_dead_letter(dl: &DeadLetter) {
    if let Some(order) = dl.event.downcast_ref::<Order>() {
        eprintln!("order {} failed: {}", order.id, dl.error);
    }
    eprintln!("{} failed", dl.event.name());
}
# fn main() { let _ = on_dead_letter; }
```

Dead-letter listeners may now be async (`subscribe_dead_letters` takes any handler or closure, and
`#[event_listener]` / `#[dead_letter_handler]` accept `async fn` on `&DeadLetter`), so
`ConfigError::AsyncDeadLetterListener` is gone. `subscribe_dead_letters` gained a second type parameter (`<H, M>`); calls
that spell out its generics need `::<_, _>`.

## Error variants

- `EventBusError::HandlerFailed` wraps a `Box<HandlerFailure>` (`#[non_exhaustive]`, fields `event_name`,
  `subscription_id`, `handler_name`, `attempts`, `error`, plus the new `permanent`).
- `EventBusError::MissingDependency { type_name: String }` is now
  `InvalidConfig { error: ConfigError::MissingDependency { type_name: &'static str } }`.
- `ConfigError::ReferenceEventType` is now the top-level `EventBusError::UnsupportedEventType { type_name }` (also for
  `Arc<_>` / `Box<_>` / `AnyEvent`).
- `ConfigError::RetryInDefaultPolicy` and `ConfigError::AsyncDeadLetterListener` are removed.

0.7:

```rust,ignore
match err {
    EventBusError::HandlerFailed { attempts, error, .. } => eprintln!("{attempts}: {error}"),
    EventBusError::MissingDependency { type_name, .. } => eprintln!("missing {type_name}"),
    EventBusError::InvalidConfig { error: ConfigError::ReferenceEventType { .. }, .. } => {}
    _ => {}
}
```

0.8:

```rust
use jaeb::{ConfigError, EventBusError};

fn report(err: &EventBusError) {
    match err {
        EventBusError::HandlerFailed(failure) => eprintln!("{}: {}", failure.attempts, failure.error),
        EventBusError::InvalidConfig { error: ConfigError::MissingDependency { type_name, .. }, .. } => {
            eprintln!("missing {type_name}")
        }
        EventBusError::UnsupportedEventType { type_name, .. } => eprintln!("bad event type {type_name}"),
        _ => {}
    }
}
# fn main() { let _ = report; }
```

## Default subscription policy removed

`EventBusBuilder::default_subscription_policy`, `EventBus::default_policy` and `ConfigError::RetryInDefaultPolicy` are
gone. Every listener starts from `SubscriptionPolicy::default()` (the macros' attributes too). The bus-wide
`handler_timeout` stays.

0.7:

```rust,ignore
let bus = EventBus::builder()
    .default_subscription_policy(SubscriptionPolicy::default().with_dead_letter(false))
    .build()?;
bus.subscribe(MyHandler)?;
let policy = bus.default_policy().with_order(1);
```

0.8: build the policy once and pass it per listener.

```rust
use jaeb::{EventBus, EventBusError, HandlerResult, SubscriptionPolicy};

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    let base = SubscriptionPolicy::default().with_dead_letter(false);
    bus.subscribe_with_policy(|_: &u32, _: &EventBus| -> HandlerResult { Ok(()) }, base)?;
    bus.subscribe_with_policy(|_: &u32, _: &EventBus| -> HandlerResult { Ok(()) }, base.with_order(1))?;
    bus.shutdown().await
}
```

## `Arc` and `Box` event types are rejected

In 0.7, `bus.publish(Arc::new(x))` returned `Ok` but reached no `X` listener (it was a separate event type). In 0.8
every entry point (`publish*`, `subscribe*`, `add_middleware`, `next`, transactional `publish`, `publish_after`) rejects
`Arc<_>`, `Box<_>` and `AnyEvent` with `EventBusError::UnsupportedEventType` (`stream` / `record` end at once). Detection
is by type name, so your own generic type named `Arc` or `Box` is rejected too.

```rust
use std::sync::Arc;

use jaeb::{EventBus, EventBusError};

struct Big {
    bytes: Vec<u8>,
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    let shared = Arc::new(Big { bytes: vec![0; 1024] });
    bus.publish_arc(shared).await?; // listeners of `Big` receive it, no copy, no `Clone` needed
    let boxed = Box::new(Big { bytes: Vec::new() });
    bus.publish(*boxed).await?;
    bus.shutdown().await
}
```

## Deprecated standalone macros

`#[handler]`, `#[dead_letter_handler]` (feature `macros`) and `jaeb::Dep<T>` are deprecated and will be removed before
1.0; they still work but warn at every use site. Replace them with handler structs or closures and
`subscribe_with_policy`; see [Migrating from the standalone macros](USAGE.md#migrating-from-the-standalone-macros) for
an attribute-by-attribute table and a full before/after. summer-jaeb's `#[event_listener]` is not deprecated.

Also new in 0.8 for macro users: `retry_strategy` / `retry_base_ms` / `retry_max_ms` / `retry_if` with `retries = 0` is
a compile error (they never took effect).

## summer-jaeb

**Config keys** (`[jaeb]` in `app.toml`) are in milliseconds. The section is `deny_unknown_fields`, so an old key makes
the app panic at startup:

```toml
# 0.7
[jaeb]
handler_timeout_secs = 5
shutdown_timeout_secs = 10

# 0.8
[jaeb]
handler_timeout_ms = 5000
shutdown_timeout_ms = 10000
publish_permit_timeout_ms = 500 # new, optional
```

**`Component<T>` is lent by reference.** In the function kept by `#[event_listener]`, `Component(db): Component<DbPool>`
binds `db: &DbPool` (the parameter type becomes `Component<&DbPool>`). Clone where you need an owned value:

```rust,ignore
#[event_listener]
async fn on_order(event: &OrderPlaced, Component(db): Component<DbPool>) -> HandlerResult {
    let db = db.clone(); // only if moved into tokio::spawn or passed by value
    tokio::spawn(async move { db.ping().await });
    Ok(())
}
// direct calls (tests): on_order(&event, Component(&pool)).await
```

**Other:** `TypedListenerRegistrar` moved to the hidden `summer_jaeb::_private` (only macro expansions implement it), and
`JaebConfig` is `#[non_exhaustive]` (read it from config or use `Default`, no struct literal). The
`max_concurrent` and default-policy changes above apply to `#[event_listener]` as well.

## Smaller API changes

| 0.7 | 0.8 |
|---|---|
| `policy.retry_strategy: Option<RetryStrategy>` | `RetryStrategy`, default `RetryStrategy::Fixed(SubscriptionPolicy::DEFAULT_RETRY_DELAY)`; `with_retry_strategy` unchanged |
| `RetryStrategy::delay_for_attempt` | no longer public |
| `SubscriptionPolicy { .. }` destructured exhaustively | new field `when_full` |
| `stats.total_subscriptions` (field) | `stats.total_subscriptions()` (counts wildcard listeners too) |
| `stats.registered_event_types` | `stats.subscriptions_by_event.keys()` |
| `jaeb::deps::Deps` | `jaeb::Deps` (the `deps` module is private) |
| implementing `IntoHandler` | sealed; implement `EventHandler` / `SyncEventHandler` |
| metric label `handler="listener #N"` for unnamed listeners | `handler="unnamed"` |

```rust
use jaeb::{Deps, EventBus, EventBusError, RetryStrategy, SubscriptionPolicy};

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let policy = SubscriptionPolicy::default();
    assert_eq!(policy.retry_strategy, RetryStrategy::Fixed(SubscriptionPolicy::DEFAULT_RETRY_DELAY));
    let bus = EventBus::builder().deps(Deps::new().insert(42_u32)).build()?;
    let stats = bus.stats();
    let _types: Vec<&str> = stats.subscriptions_by_event.keys().copied().collect();
    assert_eq!(stats.total_subscriptions(), 0);
    bus.shutdown().await
}
```
