# jaeb-macros

> **Deprecated since 0.8.0.** `#[handler]` and `#[dead_letter_handler]` will be removed before 1.0 (each use emits a
> deprecation warning). Implement `EventHandler` / `SyncEventHandler` (or use a closure) and subscribe it with
> `EventBus::subscribe_with_policy` and a `SubscriptionPolicy`, or register a `HandlerDescriptor` via
> `EventBusBuilder::handler`; see
> [Migrating from the standalone macros](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#migrating-from-the-standalone-macros).
> `jaeb::Dep` is deprecated with them (importing it warns once; its uses inside the macros do not).
> summer-rs users keep `#[event_listener]` from [`summer-jaeb`](https://crates.io/crates/summer-jaeb), which is not deprecated.

Proc macros for [`jaeb`](https://crates.io/crates/jaeb):

- `#[handler]` - generates a handler struct for a free function, named in PascalCase plus `Handler`
  (`fn on_order` → `OnOrderHandler`). Register the struct; the function stays callable.
- `#[dead_letter_handler]` - the same for a sync or async free function on `&DeadLetter`
  (`fn on_dead_letter` → `OnDeadLetterHandler`).

This crate is also re-exported from `jaeb` behind the (deprecated) `macros` feature.

## Example

```rust,ignore
use jaeb::{Dep, Deps, EventBus, HandlerResult, handler};
use std::sync::Arc;

struct OrderPlaced {
    id: u64,
}

struct AuditLog;

#[handler]
async fn on_order(event: &OrderPlaced, Dep(_audit): Dep<Arc<AuditLog>>) -> HandlerResult {
    println!("order {}", event.id);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), jaeb::EventBusError> {
    let bus = EventBus::builder()
        .handler(OnOrderHandler)
        .deps(Deps::new().insert(Arc::new(AuditLog)))
        .build()?;
    bus.publish(OrderPlaced { id: 42 }).await?;
    bus.shutdown().await
}
```
