# jaeb-macros

Proc macros for [`jaeb`](https://crates.io/crates/jaeb):

- `#[handler]` - generates a handler struct for a free function, named in PascalCase plus `Handler`
  (`fn on_order` → `OnOrderHandler`). Register the struct; the function stays callable.
- `#[dead_letter_handler]` - the same for a sync free function on `&DeadLetter`
  (`fn on_dead_letter` → `OnDeadLetterHandler`).

This crate is also re-exported from `jaeb` behind the `macros` feature.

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
