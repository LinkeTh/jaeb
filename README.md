# ⚡ JAEB — Just Another Event Bus

[![crates.io](https://img.shields.io/crates/v/jaeb.svg)](https://crates.io/crates/jaeb)
[![docs.rs](https://docs.rs/jaeb/badge.svg)](https://docs.rs/jaeb)
[![CI](https://github.com/LinkeTh/jaeb/actions/workflows/ci.yml/badge.svg)](https://github.com/LinkeTh/jaeb/actions/workflows/ci.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.96-blue.svg)](https://github.com/LinkeTh/jaeb)
[![license](https://img.shields.io/crates/l/jaeb.svg)](https://github.com/LinkeTh/jaeb/blob/main/LICENSE)
[![downloads](https://img.shields.io/crates/d/jaeb.svg)](https://crates.io/crates/jaeb)

> A typed, in-process event bus for Tokio applications — snapshot-driven dispatch with per-listener retry, dead letters,
> middleware and graceful shutdown.

### ✨ Highlights

- 🔀 **Sync + Async** handlers behind one `subscribe` API, ordered like Spring `@Order`
- 🔁 **Retry & Dead Letters** with per-listener policies
- 🧩 **Typed & Global Middleware** pipeline with an `after` hook
- 🌊 **Streams, wildcards, delayed and transactional publishing**
- 📊 **Optional Metrics** (Prometheus-compatible via `metrics` crate)
- 🔍 **Built-in Tracing**: failures always logged via `tracing`; span propagation with the `trace` feature
- 🛑 **Graceful Shutdown** with async drain + timeout
- 🏗️ **summer-rs Integration** for plugin-based auto-registration

## When to use JAEB

Use JAEB when you need:

- domain events inside one process (e.g. `OrderCreated` -> projections, notifications, audit)
- decoupled modules with type-safe fan-out
- retry/dead-letter behavior per listener
- deterministic listener ordering via `order` (lower runs first, like Spring `@Order`)

Sync listeners run inline in `publish`; async listeners are spawned when their turn comes. A failing sync listener
stops the later ones and is returned to the publisher; a failing async listener becomes a `DeadLetter`.
JAEB is **not** a message broker: no persistence, replay, or cross-process delivery; an event not yet handled is
lost on a crash (see [Delivery guarantees](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#delivery-guarantees)).

Use something else when:

- two Tokio tasks just need to pass values: `tokio::sync::broadcast` / `mpsc` are simpler
- events must survive a crash or reach another process: use a broker (NATS, Kafka, ...) or an outbox table

## Installation

```toml
[dependencies]
jaeb = "0.8.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Optional features (`metrics`, `trace`, `testing`, `persistence`, `sqlx`, deprecated `macros`) are listed under
[Feature Flags](#feature-flags), e.g. `jaeb = { version = "0.8.1", features = ["metrics"] }`.

Upgrading from 0.7? See the [migration guide](https://github.com/LinkeTh/jaeb/blob/main/MIGRATION.md).

## ⚡ Quick Start

```rust
use jaeb::{EventBus, EventBusError, EventHandler, HandlerResult};

struct OrderPlaced {
    id: u64,
}

/// An async listener: spawned as a task when its turn comes.
struct SendConfirmation;

impl EventHandler<OrderPlaced> for SendConfirmation {
    async fn handle(&self, order: &OrderPlaced, _bus: &EventBus) -> HandlerResult {
        println!("confirmation for order {}", order.id);
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), EventBusError> {
    let bus = EventBus::builder().build()?;
    bus.subscribe(SendConfirmation)?;
    // A sync listener (here a closure): runs inline in `publish`.
    bus.subscribe(|order: &OrderPlaced, _bus: &EventBus| -> HandlerResult {
        println!("audit order {}", order.id);
        Ok(())
    })?;

    bus.publish(OrderPlaced { id: 42 }).await?;
    bus.shutdown().await // waits for the async listener
}
```

## Features

Every feature is described in the **[Usage Guide](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md)**, each with a
runnable example under [`examples/`](https://github.com/LinkeTh/jaeb/tree/main/examples):

- [Dispatch model](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#dispatch-model): one `order` for sync and async listeners, `publish_and_wait`, `publish_detached`, Spring semantics
- [Handlers and subscriptions](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#handlers-and-subscriptions): handler traits, closures, unsubscribe and guards
- [Standalone macros (deprecated)](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#standalone-macros-deprecated): `#[handler]` / `#[dead_letter_handler]` are deprecated; [migration](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#migrating-from-the-standalone-macros)
- [Dependency injection](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#dependency-injection): handler structs holding their dependencies, `Deps` resolved at `build()`
- [Ordering, retries and timeouts](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#ordering-retries-and-timeouts): `SubscriptionPolicy`, retry strategies, `non_retryable`, `retry_if`
- [Conditional listeners](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#conditional-listeners): skip events per listener, like `@EventListener(condition = ..)`
- [Concurrency limits](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#concurrency-limits): bus-wide `max_concurrent_async`, per-listener `max_concurrent` with `WhenFull::Wait` / `Drop`
- [Dead letters](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#dead-letters): sync and async dead-letter listeners for terminal async failures
- [Middleware](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#middleware): global and typed, sync and async, with an `after` hook
- [Wildcard listeners](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#wildcard-listeners): `subscribe_all` + `AnyEvent`, and `publish_arc`
- [Event streams and `next`](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#event-streams-and-next): `bus.stream::<E>()` with lag reporting, `bus.next::<E>()`
- [Delayed publishing](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#delayed-publishing): `publish_after`, cancellable
- [Transactional events](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#transactional-events): publish only after commit, `commit_with(tx)` for sqlx
- [Graceful shutdown](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#graceful-shutdown): drain with timeout, `stopping()` / `shutdown_deadline()`
- [Introspection](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#introspection): `stats()` snapshots
- [Errors](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#errors): `EventBusError` and `ConfigError` variants
- [Testing](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#testing): `record()` (feature `testing`), `next()`, `wait_idle()`

## Examples

See the [example index](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#examples). Run one with:

```sh
cargo run -p basic-pubsub
```

![png](https://raw.githubusercontent.com/LinkeTh/jaeb/main/visualizer.png 'ratatui simulator')

## Benchmarks

[Criterion](https://docs.rs/criterion) benchmarks live in `benches/bus.rs`: publish to N sync listeners, publish to N
async listeners (until handled), 8 concurrent publishers on one event type, and subscribe/unsubscribe churn.

```sh
cargo bench                          # full run
cargo bench -- publish_sync          # one group
cargo bench -- --warm-up-time 1 --measurement-time 2   # quick run
```

## Feature Flags

| Flag         | Default | Description                                                 |
|--------------|---------|-------------------------------------------------------------|
| `macros`     | off     | **Deprecated** (removed before 1.0): re-exports `#[handler]` and `#[dead_letter_handler]`; see [migration](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#migrating-from-the-standalone-macros) |
| `metrics`    | off     | Enables Prometheus-compatible instrumentation via `metrics` |
| `persistence` | off    | `TransactionalEvents::commit_with(tx)` and the `DbTransaction` trait (via `jaeb-persistence`) |
| `sqlx`       | off     | `persistence` plus `DbTransaction` for `sqlx::Transaction` (sqlx 0.9) |
| `testing`    | off     | `EventBus::record::<E>()`: a `Recorder` of published events for test assertions |
| `trace`      | off     | Adds span propagation and trace-level dispatch events (`dispatch.start`, `dispatch.listener`, `handler.completed`, `middleware.rejected`) |

Failures are always logged through `tracing` (no feature needed): `handler.failed` (warn for a sync listener, whose
error `publish` returns to the caller, and for a deliberate `non_retryable` error; error for other async and dead-letter
listener failures and for panics), `handler.retry` (warn),
`handler.dropped` (warn, the listener was at its `max_concurrent` limit with `WhenFull::Drop`),
`dead_letter.dropped` (warn, typed `DeadLetter` middleware rejected it), `dead_letter.no_listener` (debug).

When `metrics` is enabled, JAEB records through the [`metrics`](https://docs.rs/metrics) **0.25** facade, so install a
recorder built on `metrics` 0.25 (e.g. `metrics-exporter-prometheus` 0.19, or `metrics-util` 0.21's `DebuggingRecorder`
in tests); a recorder built on another `metrics` version silently receives nothing or fails with "multiple versions of
crate `metrics`".

- `eventbus.publish` (counter, labels: `event`): every accepted publish, including ones middleware then rejects and the
  bus's own `jaeb::DeadLetter` publishes
- `eventbus.handler.duration_seconds` (histogram, labels: `event`, `handler`): one sample per attempt, in seconds
- `eventbus.handler.error` (counter, labels: `event`, `handler`): terminal failures only
- `eventbus.handler.retry` (counter, labels: `event`, `handler`): one per retry, so failures that later succeed show up
- `eventbus.handler.dropped` (counter, labels: `event`, `handler`): events dropped by a listener's `max_concurrent` limit (`WhenFull::Drop` only)
- `eventbus.dead_letter` (counter, labels: `event`, `handler`) — fires when a dead letter is created
- `eventbus.permit_wait_seconds` (histogram, labels: `event`, `handler`, `kind`): time spent waiting for a concurrency
  permit, `kind` = `listener` (a full `max_concurrent` slot) or `bus` (`max_concurrent_async`). Recorded only when the
  permit was not free at once (the fast path records nothing), including waits deferred into a nested publish's spawned
  task and waits that end in `PermitTimeout`
- `eventbus.permit_timeout` (counter, labels: `event`, `handler`, `kind`): permit waits that hit `publish_permit_timeout`
- `eventbus.stream.lagged` (counter, labels: `event`): events dropped from a full `stream()` buffer (one per dropped event)
- `eventbus.scheduled.pending` (gauge, no labels): pending `publish_after` events, summed over every bus
  (moved by +1/-1, so it mirrors the sum of `BusStats::scheduled_pending`)
- `eventbus.scheduled.cancelled` (counter, labels: `event`): scheduled publishes cancelled before firing, by `cancel()`,
  `shutdown` or dropping the bus

Every metric is described (help text and unit) when an `EventBus` is built, so install the recorder **before**
building the bus to get Prometheus `# HELP` lines. With `PrometheusBuilder::with_recommended_naming(true)` counters gain
a `_total` suffix; `duration_seconds` and `permit_wait_seconds` already end in their unit and are not renamed.

`handler` is always present: the listener's name, or `unnamed` for an unnamed listener, so every series of a metric
has the same label set. All unnamed listeners of one event share the `unnamed` series (so subscribing closures at runtime
adds no new series); name listeners to tell them apart in metrics.

## summer-rs Integration

Use [`summer-jaeb`](https://github.com/LinkeTh/jaeb/tree/main/summer-jaeb) and
[`summer-jaeb-macros`](https://github.com/LinkeTh/jaeb/tree/main/summer-jaeb-macros) for plugin-based
auto-registration via `#[event_listener]` (policy attributes mirror `SubscriptionPolicy`). See
[summer-rs integration](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#summer-rs-integration) and
`examples/summer-jaeb-demo`.

## Notes

- JAEB requires a running Tokio runtime.
- Events published through JAEB must be `Send + Sync + 'static`.
- The crate enforces `#![forbid(unsafe_code)]`.

## License

jaeb is distributed under the [MIT License](https://github.com/LinkeTh/jaeb/blob/main/LICENSE).

Copyright (c) 2025-2026 Linke Thomas

This project uses third-party libraries. See [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES)
for dependency and license details.
