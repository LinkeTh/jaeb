# summer-jaeb

[![crates.io](https://img.shields.io/crates/v/summer-jaeb.svg)](https://crates.io/crates/summer-jaeb)
[![docs.rs](https://docs.rs/summer-jaeb/badge.svg)](https://docs.rs/summer-jaeb)
[![license](https://img.shields.io/crates/l/summer-jaeb.svg)](https://github.com/LinkeTh/jaeb/blob/main/LICENSE)

`summer-jaeb` integrates [`jaeb`](https://crates.io/crates/jaeb) with
[summer-rs](https://crates.io/crates/summer) via a plugin and an
attribute macro.

It provides:

- `SummerJaeb` plugin that registers a shared `jaeb::EventBus` component
- auto-registration of listeners discovered via `inventory`
- `#[event_listener]` for concise listener declaration (re-exported from
  `summer-jaeb-macros`)
- optional `metrics` feature passthrough to `jaeb/metrics`
- optional `sqlx` feature: publish buffered events only after a `sqlx` transaction committed
- optional `testing` feature: `bus.record::<E>()` for test assertions (forwards `jaeb/testing`)

## Installation

`#[event_listener]` expands to code that names `jaeb` and `summer` directly, so add both next to
`summer-jaeb`:

```toml
[dependencies]
jaeb = "0.8"
summer = "0.7"
summer-jaeb = "0.8"
```

Optional metrics support:

```toml
[dependencies]
summer-jaeb = { version = "0.8", features = ["metrics"] }
```

## Usage

Register the plugin in your Summer app:

```rust,ignore
use summer::app::App;
use summer_jaeb::SummerJaeb;

#[tokio::main]
async fn main() {
    App::new().add_plugin(SummerJaeb::new()).run().await;
}
```

Declare listeners with `#[event_listener]`:

```rust,ignore
use jaeb::HandlerResult;
use summer_jaeb::event_listener;

struct OrderPlaced {
    order_id: u64,
}

#[event_listener]
async fn on_order_placed(event: &OrderPlaced) -> HandlerResult {
    tracing::info!(order_id = event.order_id, "order placed");
    Ok(())
}
```

Listeners are registered in `inventory` (link) order, so listeners with equal `order` have no defined relative
order (as in Spring); give distinct `order` values when order matters.

Configuration (`app.toml`):

```toml
[jaeb]
handler_timeout_ms = 5000
max_concurrent_async = 100
shutdown_timeout_ms = 10000
publish_permit_timeout_ms = 500
```

All durations are in milliseconds. If the `[jaeb]` section is missing, defaults are used. An invalid section (wrong
types or unknown keys) panics at startup.

> **Migrating from 0.7:** `handler_timeout_secs` and `shutdown_timeout_secs` were renamed to
> `handler_timeout_ms` and `shutdown_timeout_ms` (values in milliseconds: `5` -> `5000`). The old keys are unknown keys
> now, so a config that still uses them panics at startup.

The plugin registers a summer shutdown hook that calls `EventBus::shutdown()`, draining
in-flight async listeners (bounded by `shutdown_timeout_ms`; a timeout is logged).

## Transactional events (`sqlx` feature)

Publish events only after the database transaction committed (Spring's
`@TransactionalEventListener(phase = AFTER_COMMIT)`):

```toml
[dependencies]
summer-jaeb = { version = "0.8", features = ["sqlx"] }
summer-sqlx = "0.7" # sqlx 0.9
```

```rust,ignore
use jaeb::EventBus;
use summer_jaeb::CommitError;
use summer_sqlx::{ConnectPool, sqlx};

async fn place_order(pool: &ConnectPool, bus: &EventBus, id: i64) -> Result<(), CommitError<sqlx::Error>> {
    let mut tx = pool.begin().await.map_err(CommitError::Database)?;
    let mut events = bus.transactional();
    sqlx::query("INSERT INTO orders (id) VALUES ($1)").bind(id).execute(&mut *tx).await.map_err(CommitError::Database)?;
    events.publish(OrderPlaced { id }).map_err(CommitError::Events)?; // buffered only
    events.commit_with(tx).await // DB commit first, then the events
}
```

- DB commit fails: the events are discarded, `CommitError::Database(sqlx::Error)` is returned.
- DB commit succeeds: every buffered event is published in order; the first publish error is returned as
  `CommitError::Events(EventBusError)` (the data is committed; the remaining events were still published, unless the
  bus stopped mid-commit).
- Bus already stopped (e.g. during shutdown) with events buffered: the transaction is rolled back and
  `CommitError::Stopped` is returned, so the data is never committed without its events.
- Returning early (`?`) drops both `tx` and `events`: the transaction rolls back and no event is published.

The feature forwards jaeb's `sqlx` feature: `commit_with` is jaeb's own `TransactionalEvents::commit_with` (the
adapters live in `jaeb-persistence`), so the same code works without summer, e.g. in plain axum.

## Testing (`testing` feature)

`bus.record::<E>()` (a `Recorder` of published events for test assertions) only exists with the `testing` feature;
without it the compiler reports ``no method named `record` found for struct `EventBus` ``. Enable it for tests only:

```toml
[dev-dependencies]
summer-jaeb = { version = "0.8", features = ["testing"] }
```

It forwards jaeb's `testing` feature (enabling it on your direct `jaeb` dependency works the same). See
[Testing](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#testing) in jaeb's guide.

## Notes

- `DeadLetter` listeners may be sync or `async` (async ones are awaited in the failing listener's task). They accept
  `name`, `order` and `condition`; failure policy attributes are rejected.
- `#[event_listener]` requires an explicit return type (`-> HandlerResult`, or any alias of it).
- `timeout_ms = N` sets a per-listener timeout (async listeners only).
- `max_concurrent = N` limits an async listener to `N` invocations queued or running; while it is full `publish`
  waits for a slot (FIFO), or drops the event for that listener with `when_full = "drop"`.
- Additional parameters use Summer extraction syntax:
  `Component(name): Component<Type>`. Each component is fetched (cloned) once at
  registration and lent to the listener on every event: the macro rewrites the
  parameter to `Component<&Type>`, so `name` binds to `&Type` and a direct call
  passes a borrow (`on_order(&event, Component(&db))`).

See the demo at
[`examples/summer-jaeb-demo`](../examples/summer-jaeb-demo).

## License

MIT
