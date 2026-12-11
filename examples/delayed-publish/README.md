# delayed-publish

Schedule events with `publish_after`, cancel one, and let `shutdown` cancel the rest.

## Run

```bash
cargo run -p delayed-publish
```

## What it demonstrates

| Concept                           | Where                                                                       |
|-----------------------------------|-----------------------------------------------------------------------------|
| `bus.publish_after(delay, event)` | Order 1's reminder fires after 100 ms                                       |
| `publish_after(at.saturating_duration_since(now), e)` | Order 2's reminder fires at an absolute `tokio::time::Instant` |
| `ScheduledPublish::cancel()`      | Order 3's reminder is withdrawn; `true` because it was still pending        |
| `stats().scheduled_pending`       | Counts publishes that have not fired yet                                    |
| Shutdown cancels pending events   | Order 4's reminder (1 h away) is cancelled, logged as `publish_after.cancelled` |
| Stopped bus                       | `publish_after` after `shutdown` returns `EventBusError::Stopped`           |

Scheduled events are in memory only: they are lost on shutdown or crash. Use a persistent scheduler for
anything that must survive a restart.

## Expected output

```
pending scheduled publishes: 4
order 3 paid: reminder cancelled
[ 100 ms] reminder for order 1
[ 200 ms] reminder for order 2
pending after 300 ms: 1
shutdown done: order 4's reminder is never delivered
publish_after after shutdown: event bus is stopped
```
