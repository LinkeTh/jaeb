# concurrency-limit

Shows the two concurrency limits: `max_concurrent_async` across the whole bus, and `max_concurrent` per
listener with its two overflow behaviours, `WhenFull::Wait` (default) and `WhenFull::Drop`.

## Run

```bash
cargo run -p concurrency-limit
```

## What it demonstrates

| Concept                                       | Where                                                                        |
|-----------------------------------------------|------------------------------------------------------------------------------|
| `EventBus::builder().max_concurrent_async(n)` | `bus_wide_limit`: at most 2 async handlers run at once (peak is measured)    |
| Backpressure                                  | `publish` waits for a permit before spawning; nothing is dropped. Publishes from inside an async handler don't wait (the spawned task waits instead) |
| `with_max_concurrent(1)` + `WhenFull::Wait`   | `per_listener_wait`: `publish` waits for the slot; FIFO, so events run in publish order |
| `with_when_full(WhenFull::Drop)`              | `per_listener_drop`: events arriving while the listener is busy are dropped; `publish` returns `Ok`, no dead letter, `handler.dropped` warning |

## Expected output

```
processed work 1
...
bus-wide: peak concurrency 2 (limit was 2)
wait: processed [1, 2, 3, 4, 5]
drop: processed [1] (the rest were dropped)
```
