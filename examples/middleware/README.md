# middleware

Shows global and typed pre-dispatch middleware for filtering, logging, or
rejecting events before they reach any handler.

## Run

```bash
cargo run -p middleware
```

## What it demonstrates

| Concept                              | Where                                                                              |
|--------------------------------------|------------------------------------------------------------------------------------|
| `SyncMiddleware<AnyEvent>` (global)  | `LogAllMiddleware` — sees every event type passing through the bus                 |
| `SyncMiddleware<E>` (typed)          | `VipOnlyMiddleware` — only runs for `Order` events; transparent to `Metric` events |
| `after` hook + `PublishOutcome`      | `LogAllMiddleware::after` logs each publish's result, elapsed time and spawned async tasks |
| `MiddlewareDecision::Continue`       | Passes the event to the next middleware or handlers                                |
| `MiddlewareDecision::Reject(reason)` | Short-circuits the pipeline; `publish` returns `Err(MiddlewareRejected)`           |
| `EventBusError::MiddlewareRejected`  | Returned to the caller when a middleware rejects an event                          |
| `bus.add_middleware`                 | Registers either: global for `AnyEvent`, else scoped to the middleware's event type |

## Expected output

```
[middleware] global: saw event middleware::Order
handler: processing order 1
[middleware] after middleware::Order: ok (async spawned: 0, took 12.27µs)
[middleware] global: saw event middleware::Order
[middleware] after middleware::Order: err: middleware rejected middleware::Order: order 2 is not VIP (async spawned: 0, took 1.36µs)
rejected middleware::Order: order 2 is not VIP
[middleware] global: saw event middleware::Metric
handler: recorded metric cpu_usage
[middleware] after middleware::Metric: ok (async spawned: 0, took 1.667µs)
```
