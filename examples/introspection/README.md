# introspection

Shows the `stats()` and `is_running()` APIs for observing bus state at runtime.

## Run

```bash
cargo run -p introspection
```

## What it demonstrates

| Concept                        | Where                                                                                             |
|--------------------------------|---------------------------------------------------------------------------------------------------|
| `bus.stats()`                  | Returns a `BusStats` snapshot: subscription counts, event types, queue capacity, in-flight counts |
| `stats.subscriptions_by_event` | Per event type, its listeners in dispatch order: id, name, `policy`, `is_async`                   |
| `handler.name()`               | Optional `&'static str` returned by the handler for identification                                |
| `bus.is_running()`             | `true` while the bus is running                                                                   |
| Post-shutdown behaviour        | `is_running()` → `false`; `stats()` still returns the final snapshot                              |
