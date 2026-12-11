# graceful-shutdown

Covers the shutdown outcomes: clean drain, timeout abort, a handler that stops early via
`bus.stopping()`, and `Stopped` errors on post-shutdown publishes.

## Run

```bash
cargo run -p graceful-shutdown
```

## What it demonstrates

| Concept                           | Where                                                                       |
|-----------------------------------|-----------------------------------------------------------------------------|
| `shutdown_timeout` builder option | Configures a deadline after which remaining async tasks are aborted         |
| Scenario A — clean drain          | `QuickHandler` (50 ms) finishes before the 2 s timeout → `Ok(())`           |
| Scenario B — timeout              | `VerySlowHandler` (5 s) exceeds the 200 ms timeout → `Err(ShutdownTimeout)` |
| Scenario C — cooperative stop     | `Importer` races each row against `bus.stopping()`, saves a checkpoint and returns → `Ok(())` |
| `bus.shutdown_deadline()`             | The instant the drain aborts remaining tasks (`None` while running or when unbounded) |
| `EventBusError::ShutdownTimeout`  | Returned when the drain deadline is exceeded                                |
| `EventBusError::Stopped`          | Returned by `publish` after `shutdown` completes                            |

## Expected output

```
quick job completed
scenario A: drained cleanly
scenario B: timed out (expected)
scenario C: stopping at row 3, checkpoint saved (Some(1.99…s) left before abort)
scenario C: drained cleanly
post-shutdown publish: Stopped (expected)
```
