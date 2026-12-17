# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.0] - 2026-12-17

Breaking: see the [0.8 to 0.9 migration guide](MIGRATION.md#migrating-from-jaeb-08-to-09).

### Removed

- The deprecated standalone macros `#[handler]` and `#[dead_letter_handler]`: the `macros` feature, the `jaeb-macros`
  crate and `jaeb::Dep<T>` are gone. Use handler structs or closures with `SubscriptionPolicy`
  ([migration](MIGRATION.md#migrating-from-the-standalone-macros)).
- `summer-jaeb`, `summer-jaeb-macros` and `jaeb-macro-support` moved to their own repository,
  [summer-jaeb](https://github.com/LinkeTh/summer-jaeb), and are released from there. jaeb no longer depends on, or is
  released together with, any summer-rs crate.

### Changed

- jaeb no longer enables tokio's `rt-multi-thread` feature; it never used the multi-thread scheduler itself. Apps that
  run `#[tokio::main]` or `Runtime::new()` must enable `rt-multi-thread` in their own tokio dependency; current-thread
  apps no longer compile the multi-thread scheduler.
- The `HandlerDescriptor` / `DeadLetterDescriptor` "not implemented" diagnostics no longer mention the removed macros.

Earlier summer-jaeb releases stay listed below; later ones are in the summer-jaeb repository. summer-jaeb 0.8.2 pinned
`serde-toml-merge` to `=0.3.11` (its 0.3.12 moved to `toml` 1 and broke `summer` 0.7.2 on fresh resolution).

## [0.8.3] - 2026-12-14

### Fixed

- `shutdown()` now drops every listener and middleware once its drain ends (also after a `ShutdownTimeout`). A listener
  that holds a clone of the bus (e.g. app state with the bus and a DB pool) used to keep the bus, and everything it
  captured, alive forever after shutdown. `stats()` still reports the subscriptions the bus had.

## [0.8.2] - 2026-12-13

### Added

- `CommitError::is_committed()`: `true` only for `Events` (the database commit succeeded, only a publish failed), so
  callers can tell a saved write from a failed one without matching every variant.
- summer-jaeb: `testing` feature, forwarding `jaeb/testing` (`EventBus::record()`), documented in its README.
- summer-jaeb: `#[event_listener]` accepts `order` and `condition` on `DeadLetter` listeners (the runtime already
  honoured both), so dead-letter listeners can be ordered and filtered.

### Documentation

- docs.rs labels feature-gated items with the feature they need (`doc_cfg`), for jaeb and summer-jaeb; summer-jaeb's
  docs.rs build now enables all features, so its `sqlx` re-exports are documented.
- `commit_with` is documented as not cancel-safe after the database commit (spawn it if the caller can be cancelled).
- `publish` docs no longer claim that events with no listeners are dropped without allocating.

### Performance

- An active `stream()`, `next()` or recorder for one event type no longer makes publishes of other event types take the
  observer lock (nor lose the no-listener fast path).

### Fixed

- Dropping a `TransactionalEvents::commit` / `commit_with` future mid-publish no longer loses the unpublished events
  silently: they are logged at WARN as `transactional.commit_cancelled` with a `discarded` count (and `in_flight`
  when an event was cancelled mid-publish).
- `#[event_listener(order = -2147483648, ..)]` (i32::MIN followed by another attribute) now compiles.

## [0.8.1] - 2026-12-11

### Documentation

- USAGE.md: new "Delivery guarantees" section: in-memory delivery (lost on a crash; retries can run a listener
  more than once), what each `publish` result means for sync and async listeners, start order vs. completion, and
  a table of how retries, timeouts, `max_concurrent`, dead letters, middleware, panics, streams, shutdown and
  `publish_after` interact.
- Transactional events: state that `commit_with` is not an outbox (a crash after the commit loses the events).
- README: new tagline (no longer "lightweight"), when to use something else; clearer crate description.

## [0.8.0] - 2026-12-11

Upgrading from 0.7: see [MIGRATION.md](MIGRATION.md).

### Added

- Conditional listeners, like Spring's `@EventListener(condition = ..)`: a provided `EventHandler::condition` /
  `SyncEventHandler::condition` (default `true`) lets a listener skip an event; `Conditional::new(handler, |e: &E| ..)`
  adds one to closures; `#[handler(condition = path)]` / `#[event_listener(condition = path)]` take a `fn(&E) -> bool`
  (compile error on dead-letter handlers). The condition runs in the listener's `order` slot, before an async listener
  is spawned or takes a `max_concurrent_async` permit or `max_concurrent` slot. A skip is not an invocation: no retries,
  metrics, dead letter or `handler.dropped`, only a `handler.skipped` trace event with the `trace` feature. A panicking
  condition fails the listener like a panicking handler. Dead-letter listeners honour `condition()` too.
  Note: a handler type that also implements another in-scope trait with a `condition` method may need
  fully qualified calls (`EventHandler::condition(&h, e)`) at its own call sites.
- `WhenFull` (`Wait`, the default, or `Drop`) and `SubscriptionPolicy::with_when_full`; the `when_full = "wait" | "drop"`
  attribute on `#[handler]` / `#[event_listener]` (async-only, requires `max_concurrent`). `stats()` reports it for async
  listeners. See the `max_concurrent` entry under Changed.
- Opt-in `EventBusBuilder::publish_permit_timeout(d)` (summer-jaeb: `publish_permit_timeout_ms`): a `publish` that waits
  longer than `d` for a `max_concurrent_async` permit or a listener's `max_concurrent` slot fails with
  `EventBusError::PermitTimeout { event_name, timeout }` (logged as `publish.permit_timeout`) instead of hanging; the
  waiting listener and every later one for that event are skipped. This breaks permit cycles the bus cannot see, such as
  a handler awaiting a spawned task or an actor that publishes to the same bus while every permit is held.
- `EventBus::publish_and_wait(event)`: dispatches like `publish`, then waits until every async listener task that publish
  spawned has finished (retries and dead-letter delivery included; not follow-up publishes or other publishes). Returns
  `EventBusError::AsyncHandlersFailed { event_name, failures: Vec<HandlerFailure> }` (dispatch order) if any failed
  terminally; condition-skipped and `WhenFull::Drop`-dropped listeners are not failures. A `publish` error such as
  `HandlerFailed` is returned after the already-spawned listeners finish, `ShutdownTimeout` if a timed-out shutdown
  aborted one of them. It fails at once with `EventBusError::WouldDeadlock` instead of hanging when called inside an
  async listener of the same bus while `max_concurrent_async` is set, or when it needs a `max_concurrent` slot the
  calling task (or a `publish_and_wait` caller up the chain) holds.
- `EventBus::next::<E>()` returns a `NextEvent<E>` future resolving to the next published `E` as `Arc<E>` (no
  `E: Clone`). It is registered when called, so `let f = bus.next::<E>(); bus.publish(e).await?; f.await?` never misses
  the event. It sees only events that pass middleware, gets them before every listener regardless of `order`, takes
  exactly one event and is not counted in `stats()`. Dropping it unregisters it; `shutdown` or dropping the bus resolves
  it to `Err(EventBusError::Stopped)`. Works for `DeadLetter` too.
- `EventBus::stream::<E>()` / `stream_with_capacity(n)` (`EventBus::DEFAULT_STREAM_CAPACITY` = 1024): an `EventStream<E>`
  (`futures_util::Stream<Item = Result<Arc<E>, Lagged>>`) of every later `E`. Registered at the call, sees events after
  middleware and before listeners like `next()`, never makes publishers wait (when its buffer is full the oldest event is
  dropped and reported as `Err(Lagged { missed })`), and ends after `shutdown` or when the bus is dropped.
- `EventBus::publish_after(delay, event)`: publish later from a background task (for an absolute `Instant` pass
  `at.saturating_duration_since(Instant::now())`), dispatched like `publish_detached` (failures logged as
  `publish_after.failed`). The returned `ScheduledPublish` has `cancel()` and `is_pending()` (`false` as soon as shutdown
  starts); dropping it does not cancel. Not durable and not in flight (`wait_idle` and shutdown never wait for a delay):
  shutdown, or dropping the bus, cancels pending ones and logs one WARN `publish_after.cancelled` with `count`.
  `BusStats::scheduled_pending` counts them (a successful `cancel()` stops counting at once). Needs a Tokio runtime with
  time enabled.
- Wildcard listeners: `EventBus::subscribe_all` (short for `subscribe::<AnyEvent, _, _>`; `subscribe_with_policy` and
  `HandlerDescriptor`s subscribing `AnyEvent` register one too) takes any handler or closure for the new `AnyEvent`
  (`name()`, `downcast_ref::<E>()`, `is::<E>()`, `event_type_id()`, `as_any()`) and receives every event type except
  `DeadLetter`, as normal listeners in each type's `order` walk (retries, timeout, condition, `max_concurrent` (shared
  across types), dead letters carrying the original event, `publish_and_wait`). `BusStats::wildcard_subscriptions` lists
  them; `subscriptions_by_event` / `listeners_for` do not include them.
- `EventBus::publish_arc(Arc<E>)`: publish an `Arc<E>` as `E` without copying it (no `E: Clone`).
- Async dead-letter listeners: `subscribe_dead_letters` accepts any handler or closure, like `subscribe`;
  `#[dead_letter_handler]` and summer's `#[event_listener]` on `&DeadLetter` accept `async fn`. Dead-letter listeners run
  in `order`, awaited in the failing listener's task (no extra permit or `max_concurrent` slot; the failing task keeps
  its own permit meanwhile), honour `condition` and `handler_timeout`, and are waited for by `publish_and_wait` and
  `shutdown`.
- Middleware `after` hook: `Middleware<E>` and `SyncMiddleware<E>` have a provided no-op
  `after(&self, event: &E, outcome: &PublishOutcome<'_>)`. It runs once a dispatch ends, in reverse order, on every
  middleware whose `process` returned `Continue`, with the dispatch result, the elapsed time and the number of async
  listener tasks spawned (their results are not included). A panic in `after` is caught and logged as
  `middleware.after_panicked` (ERROR) and never changes the result. A publish future dropped mid-dispatch still calls
  each of those hooks once, with `PublishOutcome::cancelled` set.
- `EventBus::stopping()`: a future that resolves once `shutdown()` starts (immediately if already stopped) or when every
  `EventBus` handle is dropped. Cancel-safe and does not keep the bus alive: race long async work against it with
  `tokio::select!` to checkpoint instead of being aborted at `shutdown_timeout`. `EventBus::shutdown_deadline()` is the
  instant the shutdown drain will abort remaining async listener tasks (`None` while running or with
  `shutdown_timeout_unbounded()`).
- `EventBus::transactional()` / `TransactionalEvents`: buffer events (`publish`, sync) and publish them in order on
  `commit().await`, like Spring's `@TransactionalEventListener(AFTER_COMMIT)`. A failing publish does not stop the rest;
  the first error is returned, later ones are logged as `transactional.publish_failed` (a stopped bus ends the commit with
  `Stopped`). `rollback()` or drop discards the buffer.
- `sqlx` feature (sqlx 0.9, matching summer-sqlx 0.7) with `TransactionalEvents::commit_with(tx)`: commits the database
  transaction first and publishes the buffered events only on success; errors are the `#[non_exhaustive]`
  `CommitError::{Database, Stopped, Events}`. If the bus is already stopped and events are buffered, the transaction is
  rolled back (`CommitError::Stopped`) instead of committing data whose events would be lost (the bus's own work during
  the shutdown drain still commits and publishes). The DB-agnostic `DbTransaction` trait (`persistence` feature) lives in
  the new `jaeb-persistence` crate, which holds one adapter per database behind a feature (sea-orm and diesel can
  follow). Works in axum, summer-rs or standalone; summer-jaeb's `sqlx` feature forwards to it and re-exports
  `CommitError` / `DbTransaction`.
- `testing` feature: `EventBus::record::<E>()` returns a `Recorder<E>` (`events`, `last`, `len`, `is_empty`, `clear`,
  `wait_for(n, timeout)` failing with `WaitTimeout { expected, got }`), an unbounded recording for assertions in tests.
- Metrics: `eventbus.permit_wait_seconds` histogram (`event`, `handler`, `kind` = `listener` | `bus`), recorded only when
  a `max_concurrent` slot or `max_concurrent_async` permit was not free at once (timed-out and deferred waits included),
  and an `eventbus.permit_timeout` counter (same labels) for `publish_permit_timeout`; `eventbus.stream.lagged` counter
  (`event`), one per event dropped from a full `stream()` buffer; `eventbus.scheduled.pending` gauge (no labels, summed
  over all buses) and `eventbus.scheduled.cancelled` counter (`event`) for `cancel()`, shutdown or dropping the bus.
- Examples: `event-streams`, `delayed-publish`, `wildcard-listeners` and `testing-recorder`; `graceful-shutdown` shows
  `stopping()` / `shutdown_deadline()`, `middleware` the `after` hook, `dead-letters` async dead-letter listeners,
  `concurrency-limit` `WhenFull::Wait` vs `WhenFull::Drop`.
- Criterion benchmarks (`cargo bench`): sync/async fan-out, contended publish, subscribe churn.
- CI: `cargo-semver-checks` against the latest crates.io release; a `public-api` job diffs `cargo public-api` output for
  `jaeb` and `summer-jaeb` (`--all-features`, pinned nightly) against the committed `public-api.txt` /
  `public-api-summer-jaeb.txt`; Loom concurrency model tests for the dispatch counter, async task tracker,
  `next()`/stream observer store and the scheduled-publish state machine
  (`RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests`). No user-visible change.

### Changed

- **Breaking:** (behaviour) a listener at its `max_concurrent` limit now makes `publish` wait for a free slot instead of
  dropping the event. Slots are handed out in request order, so with `max_concurrent = 1` one publisher's events run one
  at a time, in publish order. The wait logs `publish.permit_wait` after 5 s and honours `publish_permit_timeout`
  (`EventBusError::PermitTimeout`); a publish from inside an async handler of the same bus waits inside the spawned task
  instead. `.with_when_full(WhenFull::Drop)` (or `when_full = "drop"`) restores dropping; `handler.dropped` and
  `eventbus.handler.dropped` now fire only then.
- **Breaking:** `SubscriptionPolicy` gains the public field `when_full` (affects exhaustive destructuring), and
  `SubscriptionPolicy::retry_strategy` is a `RetryStrategy` (was `Option<RetryStrategy>`), defaulting to
  `RetryStrategy::Fixed(SubscriptionPolicy::DEFAULT_RETRY_DELAY)` (the same 100 ms as before); `with_retry_strategy`
  is unchanged. `RetryStrategy::delay_for_attempt` is no longer public.
- **Breaking:** `Arc<_>`, `Box<_>` and `AnyEvent` are rejected as event types everywhere (publish variants, subscribe,
  `add_middleware`, `next`, transactional publish, `publish_after`) with `EventBusError::UnsupportedEventType { type_name }`
  (subscribing `AnyEvent` registers a wildcard listener, middleware for `AnyEvent` is global middleware); `stream` /
  `record` end at once with a WARN `stream.rejected`. Before, publishing an `Arc<X>` returned `Ok`, reached no `X`
  listener and logged a WARN hint (gone). Use `publish_arc`. Detection is by name, so a user type literally named `Arc`
  or `Box` with generic parameters is rejected too.
- **Breaking:** error variants regrouped so `ConfigError` only holds build/policy/dependency validation:
  - `EventBusError::MissingDependency { type_name: String }` -> `EventBusError::InvalidConfig { error:
    ConfigError::MissingDependency { type_name: &'static str } }` (from `Deps::get_required` and `build()`).
  - `ConfigError::ReferenceEventType` -> top-level `EventBusError::UnsupportedEventType { type_name }`; its message
    tells a reference (`&X`) from a wrapper.
  - `EventBusError::HandlerFailed { event_name, subscription_id, handler_name, attempts, error }` is now
    `HandlerFailed(Box<HandlerFailure>)`; the new `#[non_exhaustive] HandlerFailure { event_name, subscription_id,
    handler_name, attempts, error, permanent }` is also the element of `AsyncHandlersFailed::failures`. `permanent` means
    the same as `DeadLetter::permanent`. Display and `source()` are unchanged. Migration:
    `HandlerFailed { attempts, error, .. } => ..` -> `HandlerFailed(failure) => failure.attempts ..`.
- **Breaking:** middleware is one pair of traits and one registration method. `Middleware<E>` (async) and
  `SyncMiddleware<E>` (sync) replace `Middleware`, `SyncMiddleware`, `TypedMiddleware<E>` and `TypedSyncMiddleware<E>`;
  `process` no longer takes `event_name`. Global middleware is middleware for `AnyEvent` (`event.name()`,
  `event.downcast_ref::<X>()`, `event.is::<X>()` instead of `event_name` and `&dyn Any`). `EventBus::add_middleware(m)`
  registers all four kinds (async or sync, typed or global, chosen by the traits `m` implements via the new sealed
  `IntoMiddleware<E, Mode>`; name `E` with `add_middleware::<E, _, _>` if ambiguous) and replaces `add_sync_middleware`,
  `add_typed_middleware` and `add_typed_sync_middleware`; `EventBusBuilder::middleware` replaces `sync_middleware`,
  `typed_middleware` and `typed_sync_middleware`. Closure middleware is `|event: &E| ..` (was `|event_name, event| ..`),
  and `middleware_fn::<E, _>` replaces `sync_middleware_fn` and `typed_sync_middleware_fn`. Ordering (global first, then
  typed, each by registration), rejection, panics and dead-letter handling are unchanged.
- **Breaking:** `DeadLetter::event` is an `AnyEvent` (was `Arc<dyn Any + Send + Sync>`), and `DeadLetter::event_name`
  and `DeadLetter::event_as` are removed. Migration: `dl.event_name` -> `dl.event.name()`, `dl.event_as::<E>()` ->
  `dl.event.downcast_ref::<E>()` (also `dl.event.is::<E>()`).
- **Breaking:** `subscribe_dead_letters` gained a type parameter (`<H, M>`, it now takes async handlers too); calls that
  name its generics explicitly need updating.
- **Breaking:** `BusStats::total_subscriptions` is a method, `total_subscriptions()`, derived from
  `subscriptions_by_event` and `wildcard_subscriptions`.
- **Breaking:** the `jaeb::deps` module is private; use the root re-export `jaeb::Deps` (was also
  `jaeb::deps::Deps`). `IntoHandler` (and the new `IntoMiddleware`) are sealed: they were only implementable in theory
  (a hidden method returning a private type); implement `EventHandler` / `SyncEventHandler` instead. The `AsyncMode` /
  `SyncMode` markers are hidden from the docs but still exported for turbofish use.
- **Breaking:** `#[handler]` / `#[event_listener]` reject `retry_strategy` / `retry_base_ms` / `retry_max_ms` and
  `retry_if` at compile time with `retries = 0`, as they already did without `retries`: they would never take effect.
- **Breaking:** (summer-jaeb config) every duration in `[jaeb]` is in milliseconds: `handler_timeout_secs` ->
  `handler_timeout_ms` and `shutdown_timeout_secs` -> `shutdown_timeout_ms` (multiply by 1000), matching
  `publish_permit_timeout_ms`. The section is `deny_unknown_fields`, so a config that still uses an old key panics at
  startup.
- **Breaking:** (summer-jaeb) `#[event_listener]` lends `Component<T>` state by reference instead of cloning it on every
  event. The kept function's parameter becomes `Component<&T>`, so `Component(db): Component<DbPool>` binds
  `db: &DbPool`: a direct call passes `Component(&db)`, and a listener body that needs an owned value (moves it into
  `tokio::spawn`, passes it by value, binds `Component(mut db)`) clones it first: `let db = db.clone();`.
- **Breaking:** (summer-jaeb) `TypedListenerRegistrar` moved to the hidden `summer_jaeb::_private` module (it is only
  implemented by `#[event_listener]` expansions, which are updated), and `JaebConfig` is `#[non_exhaustive]` (build it
  from `app.toml` / `Default`, not with a struct literal).
- Metrics: unnamed listeners are labelled `handler="unnamed"` instead of `handler="listener #N"`, so subscribing closures
  at runtime no longer creates a new, never-removed time series per subscription.
- `jaeb_macro_support::gen_handler_impl` takes `&PolicyAttrs` instead of a separate `name` argument (internal support
  crate for the macros).
- Performance: lower per-publish and per-listener overhead (sync and async dispatch, wildcard listeners, subscribe/unsubscribe); behaviour unchanged.
- Docs: README trimmed to overview, install, quick start and feature links; USAGE.md is the single feature guide (one
  section per feature, each pointing to its example), and its code blocks are doctested with `--all-features`.

### Deprecated

- The standalone macros `#[handler]` and `#[dead_letter_handler]` (crate `jaeb-macros`, feature `macros`) are
  deprecated and will be removed before 1.0; every use site now gets a `deprecated` warning. Implement
  `EventHandler` / `SyncEventHandler` (or use a closure) and subscribe it with `subscribe_with_policy` and a
  `SubscriptionPolicy`, holding dependencies as struct fields (or resolving them from `Deps` in a `HandlerDescriptor`
  registered with `EventBusBuilder::handler`); dead-letter handlers go to `subscribe_dead_letters`. See
  [Migrating from the standalone macros](MIGRATION.md#migrating-from-the-standalone-macros). summer-jaeb's
  `#[event_listener]` is not affected.
- `jaeb::Dep<T>` (only meaningful as a `#[handler]` / `#[dead_letter_handler]` parameter) is deprecated with them and
  hidden from the docs. Using the macros with `Dep` parameters warns once for the macro and once for importing `Dep`;
  the macro-generated code adds no further warnings.

### Removed

- **Breaking:** the bus-wide default subscription policy: `EventBusBuilder::default_subscription_policy`,
  `EventBus::default_policy` and `ConfigError::RetryInDefaultPolicy` are gone. `subscribe` / `subscribe_all` use
  `SubscriptionPolicy::default()`, and `#[handler]` / `#[event_listener]` attributes override
  `SubscriptionPolicy::default()` instead of the bus default. The bus-wide `handler_timeout` stays. Migration: build the
  policy per listener (`SubscriptionPolicy::default().with_dead_letter(false)` ...) and pass it to
  `subscribe_with_policy`; replace `bus.default_policy()` with `SubscriptionPolicy::default()`.
- **Breaking:** `ConfigError::AsyncDeadLetterListener` (async dead-letter listeners are allowed now).
- **Breaking:** `BusStats::registered_event_types` (use `subscriptions_by_event.keys()`).
- Examples: `jaeb-demo` (redundant; its Prometheus exporter targeted metrics 0.24 and received no jaeb metrics),
  `macro-handlers` and `axum-integration-macros` (they taught the deprecated macros; `axum-integration` shows the same
  app with plain handler structs); `closure-handlers` is merged into `basic-pubsub`.

### Fixed

- Generated `#[handler]` / `#[dead_letter_handler]` / `#[event_listener]` registration code no longer binds plain `bus`,
  `deps`, `handler` or `app` names: a `retry_if` path with one of those names now resolves to the user's function instead
  of failing with a type error.
- `BusStats::subscriptions_by_event` no longer loses listeners when two event types share a `type_name` (e.g. two
  versions of one crate); their listeners are merged under one entry.
- A publish that comes back to a bus through another bus's dispatch is now accepted during that bus's shutdown drain
  instead of returning `EventBusError::Stopped` (bus A's middleware or sync listener awaits `B.publish`, whose sync
  listener publishes to A). `shutdown` and `wait_idle` called along such a chain no longer wait for themselves.

## [0.7.0] - 2026-12-10

### Breaking Changes

- The handler duration histogram is renamed `eventbus.handler.duration` -> `eventbus.handler.duration_seconds`
  (Prometheus: `eventbus_handler_duration_seconds`), so the name carries its unit. Migration: rename it in dashboards
  and alerts (the observability-stack Grafana dashboard is updated). (#1)
- The `metrics` feature uses the `metrics` 0.25 facade (was 0.24): install a recorder built on 0.25 (`metrics-exporter-prometheus` 0.19,
  `metrics-util` 0.21).

### Added

- Every metric is described (help text and unit, via `describe_counter!`/`describe_histogram!`) when an `EventBus` is
  built, so Prometheus gets `# HELP` lines. Install the recorder before building the bus. (#1)
- `SubscriptionPolicy::max_concurrent` / `with_max_concurrent(n)` and the `max_concurrent = N` attribute on `#[handler]`
  and `#[event_listener]`: a per-listener limit for async listeners that **drops** events while `n` invocations are
  queued or running, instead of waiting like the bus-wide `max_concurrent_async`. A drop is logged as `handler.dropped`
  (WARN) and counted in the new `eventbus.handler.dropped` metric; `publish` returns `Ok` and no dead letter is created.
  Zero is rejected with `ConfigError::ZeroConcurrency`; the macros reject it, and the attribute on sync functions, at compile time. (#2)

## [0.6.0] - 2026-12-08

### Breaking Changes

- Every non-unit `EventBusError` variant is a struct variant: `InvalidConfig { error }` and `MissingDependency { type_name }`
  (were tuple variants), as is `ConfigError::DuplicateDependency { type_name }`. Migration: `InvalidConfig(e)` ->
  `InvalidConfig { error: e, .. }`, `MissingDependency(t)` -> `MissingDependency { type_name: t, .. }`.
- A reference event type is rejected by `subscribe*`, `add_typed_*middleware`, `publish` and `publish_detached` with the new
  `ConfigError::ReferenceEventType { type_name }`. It used to come from `|e: &X, bus: EventBus| async move { .. }`, which
  compiled but subscribed to `&'static X`, so publishing `X` never reached it. This also rejects deliberate `&'static T`
  events such as `bus.publish("literal")`; migration: wrap the value in a newtype (`struct Notice(&'static str)`).

- `shutdown_timeout` defaults to 30 s (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`) instead of none, so a self-republishing
  listener or a bus wedged at the `max_concurrent_async` limit cannot hang process exit; work still running then is
  aborted and `shutdown` returns `ShutdownTimeout`. Migration: `.shutdown_timeout(d)` for a longer deadline, or the new
  `.shutdown_timeout_unbounded()` for the old behaviour. summer-jaeb's `shutdown_timeout_secs` inherits the default.
- A panicking middleware is reported as the new `EventBusError::MiddlewarePanicked { event_name, message }` instead of
  `MiddlewareRejected { reason: "middleware panicked: .." }`, so a rejection always means a deliberate `Reject`. A `dead_letter.dropped` caused by a
  middleware panic logs at ERROR.

- Handler metrics use one label key, `handler`, and every series has it: the listener's name, or `listener #N` when it has
  none. Before, `eventbus.handler.error` used `listener`, and unnamed listeners had no label at all.
- `BusStats::subscriptions_by_event` and `typed_middlewares` are `BTreeMap`s (sorted by event name) instead of `HashMap`s.
- Inserting the same type into `Deps` twice makes `build()` fail with the new `ConfigError::DuplicateDependency { type_name }`
  (before, the last value silently won).

- `SubscriptionId` numbers listeners and middleware separately (each from 1) and displays as `listener #N` /
  `middleware #N`; `as_u64()` is the number within its kind and the new `is_middleware()` tells them apart. Before, one
  counter served both, so the first listener after two middlewares was `listener #3`.
- `EventBusError::MiddlewareRejected` is now `#[non_exhaustive] MiddlewareRejected { event_name, reason }`, displayed as
  `middleware rejected <event>: <reason>`. Migration: `MiddlewareRejected(reason)` -> `MiddlewareRejected { reason, .. }`.

- `EventBusError::HandlerFailed` displays one shape for every listener: `listener #N ('name') failed for <event> after <n>
  attempt(s)`, with the `('name')` part only when the listener has a name (was `handler 'name' failed ...: <error>` for
  named listeners). The handler's error is no longer part of the message: it is the error's `source()` and its `error`
  field, so error reporters (`anyhow`'s `{:#}`, `tracing`) no longer print it twice.
- A handler timeout now fails with the public `HandlerTimedOut` error (was a plain message error); a panic with the public
  `HandlerPanicked`. Their `Display` text is unchanged.

- Retries are configured per listener only: `EventBusBuilder::build` now fails with
  `ConfigError::RetryInDefaultPolicy` when the `default_subscription_policy` sets `max_retries`, `retry_strategy` or
  `retry_if`, so a bus-wide retry no longer silently retries validators and sync listeners. Migration: move the retry
  settings to the listeners that need them (`#[handler(retries = N)]` or `bus.default_policy().with_max_retries(N)`).
- A panicking handler (sync or async) is no longer retried, whatever its `max_retries`: a panic is a bug, not a
  transient fault. It still fails terminally (`HandlerFailed` for sync, a dead letter for async).
- A handler struct that does not override `name()` is now named after its type without the module path (`OrderAuditor`) instead of `None`, in
  `stats()`, logs, metrics and `DeadLetter::handler_name`. Plain `fn` items get
  their function name; closures stay unnamed. `#[handler(name = "")]` / `#[event_listener(name = "")]` still mean no name.

- Global middleware (`add_middleware`, `add_sync_middleware`) no longer sees `DeadLetter` events, so an allow-list can no
  longer drop failure records by accident. Use typed middleware for `DeadLetter` (`add_typed_sync_middleware::<DeadLetter, _>`)
  to filter dead letters; its rejections are still logged as `dead_letter.dropped`.
- `SubscriptionPolicy::priority` / `with_priority` are renamed to `order` / `with_order` and now follow Spring's `@Order`:
  the **lower** value runs first (default `0`, ties by registration order). Migration: negate old `priority` values.
  The `#[handler]` and `#[event_listener]` attribute `priority = N` is now `order = N`.
- Sync and async listeners of one event type now run in a single order (lower `order` first, ties by registration order).
  Async listeners are spawned when their turn comes instead of all before the sync listeners, so an async listener ranked
  below a slow sync listener starts only after that sync listener returns.
- `#[handler]` / `#[dead_letter_handler]`: `Dep(x): Dep<T>` now binds `x: &T` (and `x: Dep<T>` is a `Dep<&T>`). Dependencies are
  cloned once at `build()` instead of on every event. Code that moved the owned value (e.g. into `tokio::spawn`) must `.clone()` it.
- `#[handler]` / `#[dead_letter_handler]` no longer replace the function with a same-name `const`: the function stays
  callable (e.g. from unit tests, with `Dep<T>` parameters rewritten to `Dep<&T>`), and you register the generated
  PascalCase struct instead. Migration: `.handler(on_order)` -> `.handler(OnOrderHandler)`,
  `.dead_letter(on_dead_letter)` -> `.dead_letter(OnDeadLetterHandler)`. Passing the function still compiles to an error
  whose note names the struct. `#[event_listener]` is unaffected.
- A panicking sync listener now reports `"handler panicked: <msg>"`, the same text as async listeners (was `"<msg>"`).
- summer-jaeb: `TypedListenerRegistrar::register` is now a plain `fn` instead of returning a boxed future. Only affects
  hand-written registrars; `#[event_listener]` is unaffected.
- Registry operations are now synchronous (drop the `.await`): `subscribe`, `subscribe_with_policy`, `subscribe_dead_letters`,
  all `add_*middleware*`, `unsubscribe`, `Subscription::unsubscribe`, `stats` and `EventBusBuilder::build`.
  `publish` and `shutdown` stay async.
- `HandlerDescriptor::register` and `DeadLetterDescriptor::register_dead_letter` now return `Result<Subscription, EventBusError>`
  directly instead of a boxed future.
- One `SubscriptionPolicy { order, max_retries, retry_strategy, dead_letter }` replaces `AsyncSubscriptionPolicy` /
  `SyncSubscriptionPolicy` (both removed). `default_subscription_policy(SubscriptionPolicy)` replaces
  `default_subscription_policies(SubscriptionDefaults)` on `EventBusBuilder`.
  Migration: `.default_subscription_policies(SubscriptionDefaults { policy, .. })` -> `.default_subscription_policy(policy)`.
- Retries without a `RetryStrategy` now wait 100 ms (`SubscriptionPolicy::DEFAULT_RETRY_DELAY`) instead of retrying immediately.
  Use `RetryStrategy::Fixed(Duration::ZERO)` for the old behaviour.
- A sync listener that fails terminally (after retries, or by panicking) now makes `publish` return
  `EventBusError::HandlerFailed { event_name, subscription_id, handler_name, attempts, error }` and stops all later
  listeners, sync and async (Spring semantics). Async listeners spawned before it keep running. Sync failures no longer
  produce dead letters (`dead_letter` is ignored for sync listeners); dead letters are for async failures only.
- `EventBusError` no longer implements `PartialEq`/`Eq`; use `matches!(err, EventBusError::Stopped)`.
- `DeadLetter::error` is now `Arc<dyn Error + Send + Sync>` instead of `String`; use `error.downcast_ref::<MyError>()` or
  `error.to_string()`.
- `#[non_exhaustive]` added to `EventBusError`, `ConfigError`, `RetryStrategy`, `MiddlewareDecision`, `DeadLetter`, `BusStats`,
  `HandlerInfo`, and `SubscriptionPolicy`. Build `SubscriptionPolicy` via `default()` + `with_*` and add `_` arms to matches.
  The `EventBusError::HandlerFailed` variant is also `#[non_exhaustive]`: destructure it with `..`.
- `tracing` is now a required dependency.
- `#[handler]` and `#[event_listener]` reject `dead_letter` on sync functions (it had no effect: sync failures are returned from
  `publish`). Remove the attribute or make the handler async.
- summer-jaeb: requires summer-rs 0.7 (was 0.5). No API changes in summer-jaeb itself.
- summer-jaeb: an invalid `[jaeb]` section (wrong types, or unknown keys via `deny_unknown_fields`) now panics at startup instead of
  silently falling back to defaults. A missing section still means defaults.
- `SyncFnMode` and `AsyncFnMode` are removed: closures now implement `SyncEventHandler` / `EventHandler` directly. Code that named
  them in a turbofish uses `SyncMode` / `AsyncMode`. A hand-written `impl SyncEventHandler<E> for fn(&E, &EventBus) -> HandlerResult`
  now conflicts with the built-in impl; delete it.
- `EventBus::is_healthy()` is renamed to `is_running()`: it only reports whether `shutdown` has been called.
- `TestBus` and the `test-utils` feature are removed. Migration: build the bus from your app's own builder and capture events with a sync
  listener that pushes into an `Arc<Mutex<Vec<E>>>` (see "Testing" in USAGE.md).
- `SubscriptionPolicy` has a new public field `retry_if` (the struct is `#[non_exhaustive]`, so only exhaustive
  destructuring is affected).

### Changed

- An exponential `RetryStrategy` with a zero `base` or `max < base` is rejected: `subscribe_with_policy` returns
  `ConfigError::InvalidRetryStrategy`, and the macros report it at compile time.
- MSRV is 1.96 (checked in CI).
- `unsubscribe` of an id that is already gone no longer rebuilds the registry snapshot.
- Docs: `max_concurrent_async` states that publishes from inside an async handler queue without bound.
- Examples: `closure-handlers`, `retry-strategies`, `dead-letters` and `concurrency-limit` no longer sleep before
  `shutdown`; `observability-stack` drops two unused dependencies.
- Macro errors for `timeout_ms`/`dead_letter` on sync handlers and for policy attributes on dead-letter handlers point at
  the offending attribute and name it; on error the original fn is still emitted, so direct calls to it add no errors.
- `ConfigError::ZeroHandlerTimeout` message names both `handler_timeout` and `SubscriptionPolicy::timeout`.
- Subscribe/unsubscribe keep a type's listeners sorted on insert instead of re-sorting on every change.
- CI: compile-fail (trybuild) tests run in one job pinned to rustc 1.96.0 (skipped elsewhere via `JAEB_SKIP_TRYBUILD`),
  which also checks the MSRV; `cargo test -p jaeb` runs with default and with all features.
- A publish of `Arc<X>` / `Box<X>` that no listener hears logs `publish.no_listener` at WARN (was debug), with a hint that
  listeners subscribe the inner type. The README documents the variant shapes of `EventBusError` and `ConfigError`.

- An async (or dead-letter) listener failure the handler marked `non_retryable` logs `handler.failed` at WARN (a deliberate
  decline); exhausted retries, timeouts and panics stay ERROR.
- `stats()` reports each listener's effective policy: for sync listeners `timeout = None` and `dead_letter = false`, and
  `policy.name` is the listener's name (same as `HandlerInfo::name`).

- Docs: the README no longer claims follow-up publishes "cannot deadlock" under `max_concurrent_async` (publishes from
  tasks a handler spawns and awaits can), and says what happens when every handle is dropped without `shutdown`.

- Docs (README): why async closures take `E, EventBus` by value and need `E: Clone`; `retry_if` also decides timeout retries (`HandlerTimedOut`);
  an async `DeadLetter` listener through generic `subscribe` fails only at runtime; the compatible `metrics` version (0.24) and what
  `eventbus.publish` counts; all `ConfigError`s; the annotated-closure form of builder typed middleware.

- `DeadLetter` is defined at the crate root, so its event name (stats keys, logs, metric labels) is `jaeb::DeadLetter`
  instead of `jaeb::types::DeadLetter`.
- Docs: `publish_detached` returns `Err(Stopped)` when the bus no longer accepts events and only logs failures of the
  detached publish; visibility advice covers `main.rs` / `tests/` next to a library (`pub`); the README names
  `EventBusError::InvalidConfig(ConfigError::..)` and `shutdown_timeout(d)`, and says a timed-out shutdown aborts the
  remaining async listener tasks mid-run (later `shutdown` calls report `ShutdownTimeout` again); the USAGE testing
  example bounds `wait_idle()` with a timeout.

- `stats()` returns `BusStats` instead of `Result<BusStats, EventBusError>` and keeps working after `shutdown`, so the
  final state (e.g. after a `ShutdownTimeout`) can be inspected. Migration: drop the `?` / `.expect(..)`.
- The `handler.retry` log field `retries_left` now counts the retry about to run (`retries_left=1` means one more attempt),
  instead of reading one too low.
- Docs: the `publish_detached` example no longer uses `let _ =`, and "Coming from Spring" warns that `let _ = bus.publish(e);`
  in a sync listener publishes nothing. Handler-function visibility advice is `pub(crate)` everywhere; the `EventBus`
  shutdown docs name the drain and `stats()` exceptions; `Subscription::id()` is documented in the README.

- A terminal **sync** listener failure now logs `handler.failed` at WARN instead of ERROR: `publish` returns it to the
  caller, so an expected business rejection no longer looks like an alert. Async and dead-letter listener failures and
  panics still log at ERROR.
- `Subscription` is no longer `#[must_use]`: dropping it never unsubscribes, so `let _ =` is no longer needed.
  `SubscriptionGuard` (which does unsubscribe on drop) keeps `#[must_use]`.
- docs.rs builds with all features, so the macros (`macros`) are documented.
- Docs: the README and `#[handler]` docs list the `retry_strategy` values and what each requires, the README and
  USAGE.md show the four middleware trait signatures, the `publish` docs now say an unheard event is logged at debug
  level (`publish.no_listener`) instead of "silently dropped", and the README recommends `pub(crate)` for handler
  functions so a private event type does not trigger a `private_interfaces` warning.

- The "not a jaeb event handler" diagnostic no longer suggests `Clone` as the cause for un-annotated sync closures; it points
  at missing argument types first.
- During `shutdown`, async listeners that are still running may keep publishing follow-up events (`publish` and
  `publish_detached`), as in Spring; they are delivered and shutdown waits for them. Other publishers still get `Stopped`.
- Spawning an async listener no longer takes a global mutex; a timed-out shutdown cancels tasks through a shared signal.
- Subscribing or unsubscribing rebuilds only the affected event type instead of every listener of every type.
- `publish` no longer holds an `arc-swap` guard across `.await` points.
- README documents the `SubscriptionPolicy` defaults (`dead_letter = true`), that `handler_timeout` applies to async listeners
  only, and that caught panics are still printed by the default panic hook.
- `jaeb-macros` and `summer-jaeb-macros` are versioned 0.6.0 (both had kept their old version although the macros changed).
- README: "Coming from Spring" notes (`order` matches `@Order`; sync listeners publish follow-ups with `publish_detached`).
- `order` now also orders async listener spawn order; sync listeners can retry. `#[handler]` and `#[event_listener]` accept
  `order` on async and `retries`/retry strategies on sync handlers.
- `#[handler]`, `#[dead_letter_handler]` and `#[event_listener]` share one attribute parser/validator in the new
  `jaeb-macro-support` crate. Retry attribute errors now point at the offending attribute instead of the whole function.
- Failures are always logged, independent of the `trace` feature: `handler.failed` (error; warn for a sync listener
  failure that `publish` returns and for a `non_retryable` error, see above), `handler.retry` (warn),
  new `dead_letter.dropped` (warn, middleware rejected or panicked on a `DeadLetter`), and `dead_letter.no_listener` (debug).
  The `trace` feature now only adds span propagation and trace-level events.
- Dead-letter handler failures now log as `handler.failed` (was `dead_letter_handler.failed`).
- `max_concurrent_async` now applies backpressure: `publish` waits for a permit before spawning, and the permit is held for the whole
  task including retries. Publishes from inside an async handler do not wait (the spawned task waits instead), so a
  handler's own follow-up publishes do not deadlock (publishes from tasks it spawns and awaits still can). The handler duration metric excludes permit
  wait and retry backoff.
- Concurrent publishers of the same event type no longer serialize behind each other's sync listeners (per-type sync lock removed).
  Listener order within one `publish` is unchanged.
- summer-jaeb: the plugin now calls `EventBus::shutdown()` from a summer shutdown hook, draining async listeners;
  `shutdown_timeout_secs` is now effective. A shutdown timeout is logged, not propagated.
- Calling `shutdown` from an async middleware no longer hangs: like inside an async listener, it closes the bus, drains in the
  background and returns `Ok(())` at once.
- `examples/sync-handler` is merged into `examples/basic-pubsub`, which now shows async and sync listeners ordered by `order`.
- The published crate no longer ships the README screenshots, `AGENTS.md` or CI files; README images use absolute URLs so they
  render on crates.io and docs.rs.
- Docs: `#[event_listener]` listeners with equal `order` have no defined relative order (registration follows `inventory`
  link order); give distinct values when order matters.
- `#[handler]`, `#[dead_letter_handler]` and `#[event_listener]`: `retry_max_ms` with `retry_strategy = "fixed"` is a
  compile error instead of being silently ignored.
- The handler macros reject functions with type or const generic parameters with a clear error (was E0282 inside
  generated code).
- `max_concurrent_async` backpressure now applies to publishes made from *another* bus's async handler; only publishes
  from this bus's own async handlers defer the permit wait.

### Added

- `eventbus.handler.retry` counter (labels `event`, `handler`): one per retry, so failures that later succeed are visible (`eventbus.handler.error`
  counts terminal failures only).

- A wait of more than 5 s for a `max_concurrent_async` permit logs a `publish.permit_wait` warning (with the listener and
  whether the wait was deferred into the listener's task), so a bus wedged by a handler awaiting a spawned task that
  publishes is visible instead of silent. A permit that is free is taken without a timer.

- `DeadLetter::permanent`: `true` when retries were cut short (`NonRetryable`, a `retry_if` rejection, a panic), `false`
  when they ran out, so a dead-letter consumer can tell a permanent failure from an exhausted one.

- `HandlerInfo::policy` and `HandlerInfo::is_async`, so `stats()` shows each listener's order, retries, timeout and
  dead-letter setting.

- `sync_middleware_fn`, `typed_sync_middleware_fn::<E, _>`, `sync_handler_fn::<E, _>` and `async_handler_fn::<E, _, _>`:
  closure helpers whose `Fn` bound lets rustc infer the parameter types, so closures need no annotations.

- Sync closures implement `SyncMiddleware` / `TypedSyncMiddleware<E>` (annotate the parameters). The middleware traits
  have `on_unimplemented` diagnostics, e.g. an async closure passed to `add_middleware` says to use sync middleware.
- `EventBusBuilder::{middleware, sync_middleware, typed_middleware, typed_sync_middleware}`: `build()` installs builder
  middleware before registering any handler.
- `HandlerTimedOut` (`timeout()`) and `HandlerPanicked` (`message()`) error types, to recognise a timeout or panic in a
  `DeadLetter` or `HandlerFailed` with `downcast_ref`.
- `DeadLetter::event_as::<E>()` and `BusStats::listeners_for::<E>()`.
- USAGE.md "Testing" section: reuse the app's builder and capture events with a sync listener.

- `SubscriptionPolicy::timeout` / `with_timeout`: per-listener timeout for async listeners, overriding the bus-wide
  `handler_timeout`; `#[handler]` / `#[event_listener]` attribute `timeout_ms = N` (a compile error on sync functions).
  A zero timeout is rejected with `ConfigError::ZeroHandlerTimeout`.
- `SubscriptionPolicy::name` / `with_name`: name a listener (e.g. a closure) for `stats()`, logs, metrics and
  `DeadLetter::handler_name`. Ignored in the builder's default policy.
- `BusStats::global_middlewares` and `BusStats::typed_middlewares` (count per event type).
- `trace` feature: trace-level `dispatch.start`, `dispatch.listener`, `handler.completed` and `middleware.rejected` events (previously only
  subscribe/unsubscribe were traced).
- `EventBus::publish_detached(event)`: publish from a sync listener (or any non-async code inside a Tokio runtime) without
  awaiting. The publish runs as a tracked task; an event accepted before `shutdown` is delivered before `shutdown` returns (unless `shutdown_timeout`
  expires first). Detached publishes are not ordered relative to each other.
  Errors are logged as `publish_detached.failed`.
- `EventBus::default_policy()` returns the bus-level default subscription policy.
- Passing something that is not a handler to `subscribe*` now gets a readable compiler error, including the hint that async
  closures need a `Clone` event type.
- `ConfigError::ZeroHandlerTimeout`: `build()` rejects `handler_timeout(Duration::ZERO)` (it failed every async handler).
- `NonRetryable` / `non_retryable(err)`: return `Err(non_retryable(e))` from a handler to fail without retries (e.g. a
  declined payment or failed validation). The failure is otherwise handled as usual (dead letter or `HandlerFailed`), and
  the bus unwraps the marker so `error.downcast_ref::<MyError>()` works.
- `SubscriptionPolicy::with_retry_if(fn)` / `retry_if`: a predicate that decides per error whether to retry. Also available as
  the `retry_if = path::to_fn` attribute on `#[handler]` and `#[event_listener]` (requires `retries`).
- `EventBus::wait_idle()`: wait until no publish is dispatching and no async listener (including
  follow-up publishes) is running, instead of polling `stats()`. Called from inside the bus's own work it returns immediately.
- `publish` of an event type with no listener logs a debug-level `publish.no_listener` event.
- Passing a `#[dead_letter_handler]` struct to `.handler(..)` now gets a compiler note pointing to `.dead_letter(..)`.
- Documented that the generated `XxxHandler` struct has the function's visibility (make the fn `pub(crate)` to register
  it from another module).
- Documented the `bus: &EventBus` parameter of `#[handler]` functions (for publishing follow-up events).

### Fixed

- `max_concurrent_async` above Tokio's `Semaphore::MAX_PERMITS` no longer panics in `build()`; it is clamped.
- Calling `EventBusBuilder::deps` twice merges the containers instead of silently dropping the first; a type supplied
  by both fails `build()` with `ConfigError::DuplicateDependency`.
- `EventBusError::InvalidConfig` no longer returns its `ConfigError` from `source()` (it is already in the message).
- A rejected subscribe (async `DeadLetter` listener) no longer uses up a listener id.
- An empty listener name (`with_name("")`, or a handler whose `name()` is `Some("")`) means "no name", as in the macros.
- `#[handler]`/`#[dead_letter_handler]` on a function like `_1st` reports a clear error instead of panicking.
- Publishing `Arc<X>`/`Box<X>` with no listener logs the WARN `publish.no_listener` again on toolchains whose
  `type_name` spelling differs (e.g. nightly); detection now matches the path segment, not the full prefix.
- A listener with `max_retries = usize::MAX` no longer panics with an overflow when `handler.retry` is logged.
- A very large `shutdown_timeout` no longer panics at shutdown; it behaves as unbounded.
- `RetryStrategy::ExponentialWithJitter` with a huge `base`/`max` no longer overflows.
- `#[handler]`, `#[dead_letter_handler]` and `#[event_listener]` on functions named `event` or `bus` compile.
- `#[event_listener]` no longer clashes with user types named `Handler` or `Registrar`.
- The USAGE.md "Testing" capture helper runs its listener first (`order = i32::MIN`), so a failing sync listener no
  longer stops it and every published event is captured.
- Examples: `axum-integration` and `axum-integration-macros` shut the bus down after the server stopped accepting
  requests (it used to drain inside the shutdown signal, so requests arriving meanwhile got 503).
- Examples: `macro-handlers` and `jaeb-demo` no longer sleep before `shutdown`, which already waits for async work.
- Docs: corrected `retry_if` (timeouts arrive as `HandlerTimedOut`; panics never reach it), `EventBusError::Stopped`
  (`stats` keeps working), the jitter source, `BusStats::total_subscriptions` (listeners only), unsubscribing
  builder-registered handlers, and the summer-jaeb install instructions (`SummerJaeb::new()`, all three crates).
- `stats()` lists each event type's listeners in dispatch order, as documented (it listed them in registration order).

- `#[handler]`, `#[dead_letter_handler]` and `#[event_listener]` accept any spelling of `HandlerResult`
  (`Result<(), HandlerError>`, type aliases): the compiler checks the return type instead of a name match, and reports a
  mismatch at the return type.
- Docs: `subscribe_with_policy` replaces the bus default policy; README/USAGE examples now start from
  `bus.default_policy()` so bus-wide settings such as `dead_letter` are kept.
- A `#[handler]`/`#[event_listener]` with any policy attribute (e.g. only `order`) no longer drops the bus default policy (e.g. default retries);
  unset attributes now keep `default_subscription_policy`.

- Calling `EventBus::shutdown()` from inside an async listener no longer hangs (or aborts its own caller). It closes the bus,
  returns `Ok(())` at once and drains in a background task; a timeout there is logged as `bus.shutdown.failed`.
- `SubscriptionGuard` now reliably unsubscribes on drop, including outside a Tokio runtime.
- One failing dead-letter listener no longer prevents the remaining dead-letter listeners from running.
- A bus dropped without `shutdown()` is now freed together with its listeners and the resources they hold. Listeners keep only
  a weak bus handle; an invocation after the last `EventBus` handle is gone fails with "event bus was dropped".
- Subscribing an async handler to `DeadLetter` now returns `EventBusError::InvalidConfig(ConfigError::AsyncDeadLetterListener)`
  instead of panicking on every later registry operation.
- A `publish` waiting for a `max_concurrent_async` permit when the shutdown deadline passes now returns `EventBusError::Stopped`
  instead of `Ok(())` with its async listeners silently dropped.
- `publish(dead_letter)` (e.g. re-publishing a received `DeadLetter`) now reaches dead-letter listeners; it returned `Ok(())`
  without running any listener.
- README/USAGE: removed the non-existent `examples/fire-once` entry, stale `.await`s and old policy types.
- A second or concurrent `shutdown()` call returned `Ok(())` immediately; every call now waits for in-flight publishes and
  async listeners to drain, and reports `ShutdownTimeout` if an earlier or concurrent call's timeout aborted listeners.
- `subscribe_dead_letters` now accepts a closure `|dl: &DeadLetter, bus: &EventBus| -> HandlerResult`.
- During `shutdown`, follow-ups published by sync listeners and middleware of an accepted dispatch (e.g. a chain of
  `publish_detached` calls from sync listeners) are now delivered; only the first hop was, later hops were dropped silently.
- `#[handler]`: a `bus: &EventBus` parameter declared before a `Dep<T>` parameter no longer fails to compile (the bus was
  always passed last); a second `&EventBus` parameter is now a clear compile error. Same fix for `#[event_listener]` with
  `Component` parameters.
- `EventBusError::MissingDependency` now says that `Deps` matches exact types (`T` vs `Arc<T>`).
- Docs: `SyncEventHandler` recommends `publish_detached` for follow-ups; a failing sync listener skips all later listeners (not just sync ones);
  `subscribe` lists the real closure shapes and the `AsyncDeadLetterListener` error; event type names are `std::any::type_name` values.
- Unsubscribing a listener that owns a `SubscriptionGuard` no longer deadlocks: the old snapshot is dropped after the
  registry lock is released.
- `Subscription` and `SubscriptionGuard` hold a weak bus reference, so a listener that stores its own subscription no
  longer keeps a dropped bus alive. Once the bus is gone, `unsubscribe` returns `EventBusError::Stopped`.
- Calling `shutdown` again after a timed-out shutdown returns `ShutdownTimeout` immediately instead of waiting the full
  timeout again.
- The `eventbus.publish` metric also counts publishes that have no listeners and no global middleware.
- `#[handler]`/`#[dead_letter_handler]` on a raw-identifier function (`fn r#type`) no longer panics; the default
  listener name (also for `#[event_listener]`) drops the `r#`.
- Generated macro code uses absolute paths for `Option`/`Some`/`None`/`Clone`, so `use MyEnum::{Some, None}` in the
  caller's module no longer breaks it.
- A `Dep`/`Component` parameter named `bus`, `deps` or `app` no longer clashes with the generated registration code.

### Removed

- `SubscriptionDefaults` and `default_subscription_policies(...)`.
- `AsyncSubscriptionPolicy` / `SyncSubscriptionPolicy` type aliases: use `SubscriptionPolicy`.
- `BusStats::shutdown_called`. Use `EventBus::is_running()`.
- Unused internal fire-once machinery (no public API impact).

## [0.5.0] - 2026-04-16

### Breaking Changes

- Subscription policy configuration is now mode-specific:
    - `AsyncSubscriptionPolicy { max_retries, retry_strategy, dead_letter }`
    - `SyncSubscriptionPolicy { priority, dead_letter }`
    - `SubscriptionDefaults { policy, sync_policy }`
- `#[handler]` and `#[event_listener]` now reject `priority` on async handlers with explicit compile-time diagnostics.
- `EventBusBuilder::default_subscription_policies(...)` and `TestBusBuilder::default_subscription_policies(...)` now replace the old singular
  default-policy configuration and select async vs sync defaults by handler mode.
- `EventHandler::handle` now takes `&EventBus` as a second parameter:
  `fn handle(&self, event: &E, bus: &EventBus) -> impl Future<Output = HandlerResult> + Send`.
- `SyncEventHandler::handle` now takes `&EventBus` as a second parameter:
  `fn handle(&self, event: &E, bus: &EventBus) -> HandlerResult`.
- Sync closure handlers now require the signature `Fn(&E, &EventBus) -> HandlerResult`.
- Async closure handlers now require the signature `Fn(E, EventBus) -> Fut`.
- Removed **Once-off subscriptions.** `EventBus::subscribe_once()`

### Changed

- Removed the failure/dead-letter control loop; terminal listener failures are now finalized directly.
- Async dispatch now spawns one tracked Tokio task per listener invocation instead of routing through per-listener runtimes.
- Shutdown now stops ingress, drains accepted publish dispatch tasks, and waits for tracked async work before timing out or aborting tasks.
- Equal-priority listener ordering is now deterministic FIFO by registration order during snapshot rebuilds.
- `EventBus::subscribe()` now picks defaults by dispatch mode instead of normalizing a catch-all public policy.
- `BusStats::in_flight_async` now reports tracked in-flight async tasks.
- `EventBus::is_healthy()` now reflects whether the bus is still running rather than the status of a separate control task.
- `README.md`, `USAGE.md`, examples, and inline docs were updated to reflect the split async/sync policy model and direct async task spawning.

### Fixed

- `SubscriptionGuard::drop` no longer panics when dropped outside an active Tokio runtime; it only spawns best-effort async cleanup when a runtime
  handle is available.
- Fixed a shutdown hang where queued async work could miss job-completion accounting if listener runtime state dropped before the worker finished.

### Added

- Trybuild compile-fail coverage for `jaeb-macros` and `summer-jaeb` macros, including async-priority rejection and invalid handler/dead-letter
  signatures.
- Handlers can now publish events, query `stats`, or perform
  other bus operations directly from inside the handler body via the `bus` parameter.
- `#[handler]` macro: declare `bus: &EventBus` as an optional parameter in handler
  functions to receive bus access. Dead-letter handlers (`#[dead_letter_handler]`)
  cannot use this parameter (compile-time error).
- `#[event_listener]` macro: same support — declare `bus: &EventBus` alongside
  `Component<T>` params. Dead-letter listeners cannot use this parameter.
- `tests/bus_in_handler.rs` — integration tests covering async/sync struct handlers,
  async/sync closure handlers, and the `#[handler]` macro all using bus access.

## [0.4.0] - 2026-04-12

### Added

- `Deps` / `Dep<T>` dependency injection container (`src/deps.rs`) for supplying
  typed values to handlers at build time without touching the publish hot path.
- `HandlerDescriptor` trait: implemented by handler types to register themselves
  on an `EventBus` via `EventBusBuilder::handler`. Generated automatically by
  `#[handler]`.
- `DeadLetterDescriptor` trait: implemented by dead-letter handler types for
  registration via `EventBusBuilder::dead_letter`. Generated automatically by
  `#[dead_letter_handler]`.
- `EventBusBuilder::handler`, `::dead_letter`, `::deps` methods.
- New `#[dead_letter_handler]` proc macro (replaces the old `#[handler]`
  auto-detect behaviour for `&DeadLetter` functions). Must be sync; policy attrs
  are a compile-time error.
- `#[handler]` and `#[dead_letter_handler]` support `Dep<T>` parameters for
  build-time dependency injection.
    - Supported syntax forms: `Dep(name): Dep<T>` (destructured) and
      `name: Dep<T>` (plain identifier).
    - Multiple `Dep<T>` parameters are supported.
    - Missing dependencies return `EventBusError::MissingDependency` at build
      time.
- `EventBusError::MissingDependency(String)` variant.
- `tests/builder_handlers.rs` — integration tests for descriptor and DI
  registration.
- `tests/macro_dep_handlers.rs` — integration tests for macro handlers with
  `Dep<T>`.

### Changed

- **Breaking:** `EventBus::new()` removed. Construct buses exclusively via
  `EventBus::builder().build().await`.
- **Breaking:** `EventBusBuilder::build()` is now `async`.
- **Breaking:** `#[handler]` now generates `impl HandlerDescriptor` instead of
  an inherent `register(&EventBus)` method and `HandlerRegistrar` impl. Register
  via `.handler(MyHandler)` on the builder, not `MyHandler::register(&bus).await`.
- **Breaking:** `#[handler]` on a `&DeadLetter` function is now a **compile-time
  error** — use `#[dead_letter_handler]` instead.
- **Breaking:** `register_handlers!` macro removed.
- `jaeb-macros` updated for descriptor registration + `Dep<T>` support.
- `examples/macro-handlers` rewritten to use builder + `#[handler]` +
  `#[dead_letter_handler]`.
- `examples/macro-handlers-auto` deleted (auto-discovery via inventory removed).

### Removed

- `EventBus::new()` (use `EventBus::builder().build().await`).
- `macros_support` module and `HandlerRegistrar` trait.
- `register_handlers!` macro.
- `inventory` dependency from the root crate.

## [0.3.12] - 2026-04-12

### Added

- `eventbus.dead_letter` counter (gated by `metrics` feature) emitted when a
  dead letter is created, after the recursion guard and `dead_letter = true`
  policy check pass. Labels: `event` (event type name), `handler` (if named).

### Changed

- `examples/observability-stack`: removed manual `jaeb.dead_letter.total`
  counter from `DeadLetterSink`; the core `eventbus.dead_letter` metric is now
  the canonical source.
- Grafana dashboard updated to query `eventbus_dead_letter` instead of
  `jaeb_dead_letter_total`.

## [0.3.11] - 2026-04-12

### Fixed

- Fixed grafana dashboard and metrics

## [0.3.10] - 2026-04-12

### Added

- Automatic tracing span propagation for async handlers behind the `trace`
  feature gate. The bus captures `Span::current()` at publish time and
  instruments spawned async handler futures so they inherit the caller's trace
  context without any event-payload changes. Works for both `publish` and
  `try_publish`, and covers the persistent worker path.
- `tests/trace_propagation.rs` — 5 tests covering `publish`, `try_publish`,
  sync handler baseline, worker path, and no-span graceful degradation.
- `examples/observability-stack` — full Docker Compose example integrating
  Prometheus, Loki, Tempo, and Grafana with pre-built dashboards.

## [0.3.8] - 2026-04-12

### Added

- Added grouped integration suites for production-hardening coverage:
  `tests/edge_cases.rs`, `tests/proptest_dispatch.rs`, `tests/metrics.rs`, and `tests/stress.rs`.
- Added property-based dispatch invariants via `proptest` for listener
  delivery, ordering, retries, dead-letter behavior, once semantics, and
  unsubscribe guarantees.
- Added metrics-feature integration tests using `metrics-util` debugging
  recorder snapshots.

### Changed

- Hardened middleware dispatch against panics in global and typed middleware (sync and async), converting panic conditions into
  `EventBusError::MiddlewareRejected` instead of unwinding.
- Stabilized timing-sensitive tests in `tests/snapshot.rs`,
  `tests/unsubscribe.rs`, `tests/retry.rs`, and `tests/shutdown.rs` by
  removing brittle timing assumptions and adding deterministic coordination/
  wider timing tolerances.
- Ensured metrics publication counters are recorded consistently across
  publish-path fast paths and regular middleware paths.

## [0.3.7] - 2026-04-11

### Changed

- Expand `BusStats` by `publish_permits_available` and `publish_in_flight`
- Update `README.md` '
- Refreshed `examples/jaeb-visualizer` runtime UX so simulation completion now
  freezes elapsed/average-rate metrics and exposes in-app post-run controls:
  `R` rerun with the same configuration and `C` return to configuration.
- Expanded the visualizer configuration model from hardcoded two event types to
  a dynamic event-type list with add/remove/edit interactions and listener
  index remapping.
- Reworked the visualizer simulation event model to a dynamic envelope event,
  enabling runtime event-type scaling without fixed `SimEventA/B` types.
- Replaced the single large global throughput chart with compact per-handler
  realtime charts and per-handler flow lanes.
- Improved visualizer telemetry readability with explicit units/legends for
  throughput and backpressure and a more vibrant dashboard color palette.

## [0.3.6] - 2026-04-11

### Changed

- Reduced publish-path snapshot overhead by switching dispatch reads from
  `ArcSwap::load_full()` to `ArcSwap::load()` and threading borrowed snapshot
  references through dispatch helpers.
- Optimized async fanout throughput by batching multi-listener async dispatch
  into one tracked task using `FuturesUnordered`, while preserving
  per-listener retry, dead-letter, and timeout semantics.
- Added a single-listener async fast path to avoid batching overhead in
  non-fanout workloads.
- Reduced publish-path snapshot overhead by loading the routing snapshot once
  in `publish`/`try_publish` and reusing it through dispatch.
- Added a sync-only publish fast path that avoids unconditional shared-event
  allocation when dispatch does not require async fanout.
- Added snapshot-level async middleware flags and slot reuse in publish hot
  path to reduce lookup and branch overhead.
- Added an optimistic semaphore permit fast path in `publish` that attempts
  `try_acquire()` before falling back to `acquire().await`, reducing steady-state
  async publish overhead when permits are available.
- Added a no-middleware dispatch fast path in `publish_erased` that directly
  invokes slot dispatch when no global or type middleware is registered,
  bypassing extra dispatch indirection.
- Replaced single-listener async spawn dispatch with a persistent per-slot async
  worker queue (for non-`once` listeners), avoiding per-publish `tokio::spawn`
  cost while preserving retry, dead-letter, panic-safety, and shutdown
  guarantees.

## [0.3.5] - 2026-04-11

### Changed

- Reduced async publish-path overhead in `AsyncTaskTracker` by disabling
  abort-handle map bookkeeping when `shutdown_timeout` is not configured,
  while preserving timeout-based shutdown abort semantics when it is configured.
- Reduced per-listener async dispatch capture size by introducing lightweight
  listener metadata for retry/dead-letter handling in the spawn path.
- Split snapshot listener storage into typed `AsyncListenerEntry` and
  `SyncListenerEntry`, eliminating per-dispatch enum matching.
- Added fast-path in dispatch that skips middleware iteration when none
  are registered.
- Eliminated per-publish `DispatchContext` allocation overhead by switching
  from owned `Arc`/sender fields to borrowed references, removing 4 atomic
  operations (2 clone + 2 drop) per publish call.

### Fixed

- Fixed TOCTOU race in `AsyncTaskTracker::finish_task` — replaced
  separate load + compare with `fetch_sub` return-value check.

## [0.3.4] - 2026-04-11

### Added

- New standalone proc-macro crate `jaeb-macros` with:
    - `#[handler]` for generating JAEB handler structs from free functions
    - `register_handlers!(bus, ...)` for batch async registration with `?`-based error propagation
    - `register_handlers!(bus)` for `inventory`-based auto-discovery and registration
- New optional `macros` feature on `jaeb` that re-exports `handler` and
  `register_handlers`, and enables internal `inventory` support required for
  auto-discovery.
- New `examples/macro-handlers` demonstrating standalone macro usage without
  summer-rs.
- New `examples/macro-handlers-auto` showing zero-argument macro registration.

### Changed

- Optimized async dispatch hot path by removing an internal nested
  `tokio::spawn` during listener execution; async handler futures are now
  executed directly in the tracked task with panic capture.
- Reduced tracker overhead by switching internal async-task handle storage from
  `tokio::sync::Mutex` to `std::sync::Mutex` and making task tracking updates
  synchronous.
- Consolidated panic-message extraction for sync and async handler paths.

### Performance

- `comparison_async_single_listener` (`jaeb_publish`): ~`1.96 us` -> ~`1.39 us`
  (~29% faster)
- `comparison_async_fanout_10` (`jaeb_publish`): ~`19.16 us` -> ~`10.64 us`
  (~45% faster)
- `comparison_contention_4_publishers` (`jaeb_publish`): ~`1.83 us` -> ~`0.45 us`
  (~75% faster)

## [0.3.3] - 2026-04-11

### Added

- Listener priority support via `priority` on subscription policies, with
  higher-priority listeners dispatched first and stable registration order for
  equal priority.
- New policy types:
    - `SubscriptionPolicy { priority, max_retries, retry_strategy, dead_letter }`
    - `SyncSubscriptionPolicy { priority, dead_letter }`
- New compile-time compatibility trait name: `IntoSubscriptionPolicy<M>`.
- Priority integration tests in `tests/priority.rs`.
- Cross-library criterion benchmark harness in `benches/comparison.rs` for
  `jaeb`, `eventbuzz`, and `evno` (where stable).
- New `examples/axum-integration` showcasing REST endpoints that publish domain
  events and consume dead letters.

### Changed

- Renamed public policy API from failure-centric names to subscription-centric
  names throughout docs and examples.
- `EventBusBuilder::default_failure_policy(...)` renamed to
  `default_subscription_policy(...)`.
- `TestBusBuilder::default_failure_policy(...)` renamed to
  `default_subscription_policy(...)`.
- `#[event_listener]` macro now supports a `priority = <int>` attribute and
  generates policy chains using `SubscriptionPolicy` / `SyncSubscriptionPolicy`.
- README was expanded and updated with architecture, policy model, benchmark,
  and example guidance.

### Deprecated

- `FailurePolicy` (use `SubscriptionPolicy`).
- `NoRetryPolicy` (use `SyncSubscriptionPolicy`).
- `IntoFailurePolicy` (use `IntoSubscriptionPolicy`).
- `EventBusBuilder::default_failure_policy(...)` (use
  `default_subscription_policy(...)`).
- `TestBusBuilder::default_failure_policy(...)` (use
  `default_subscription_policy(...)`).

## [0.3.2] - 2026-04-10

### Added

- Added missing public API comments/docs.

### Changed (summer-jaeb 0.2.1)

- Minor version update

## [0.3.1] - 2026-04-10

### Added

- Multiple examples in the `examples/` directory

### Changed (summer-jaeb 0.2.0)

- Minor version update

## [0.3.0] - 2026-04-10

### Changed

- Renamed `EventBusError::ActorStopped` to `EventBusError::Stopped` to use
  architecture-neutral terminology.
- **Major dispatch architecture redesign for latency.** Replaced the
  actor->worker dispatch roundtrip with direct publish-path dispatch over an
  `ArcSwap` snapshot registry (`src/registry.rs`).
- **Dual-lane per-type dispatch.** Sync handlers remain serialized (FIFO), while
  async handlers are spawned on a separate lane so same-type async work is no
  longer stalled by slow sync handlers.
- **Backpressure semantics updated.** `try_publish` now returns
  `EventBusError::ChannelFull` when immediate dispatch capacity/permits are not
  available, rather than actor-mailbox fullness.
- **Control loop simplified.** Control flow now focuses on failure/dead-letter
  notifications and shutdown orchestration.
- Removed internal `actor.rs` + `worker.rs` dispatch machinery and replaced
  with snapshot-driven dispatch internals.

### Removed

- Internal `actor.rs` and `worker.rs` dispatch model in favor of snapshot
  dispatch internals.

## [0.2.4] - 2026-04-09

### Changed

- Refactored internal dispatch from per-handler `dyn Any` downcasts to a typed
  listener registry keyed by event `TypeId`, preserving the single-actor
  orchestration model and existing public API behavior.

### Added

- Closure handler support for `EventBus::subscribe*` APIs:
    - sync closures: `Fn(&E) -> HandlerResult`
    - async closures: `Fn(E) -> impl Future<Output = HandlerResult>`
- Typed per-event middleware:
    - `TypedMiddleware<E>` (async)
    - `TypedSyncMiddleware<E>` (sync)
    - new APIs `EventBus::add_typed_middleware` and
      `EventBus::add_typed_sync_middleware`
- New integration coverage for closure handlers and typed middleware behavior.

## [summer-jaeb 0.1.4] - 2026-04-09

### Added

- **Plugin dependency support for `SummerJaeb`.** `SummerJaeb` is now a builder
  struct (was a unit struct). Use `SummerJaeb::new()` or `SummerJaeb::default()`
  where you previously wrote `SummerJaeb`. Declare plugin build-order
  dependencies via `.with_dependency("PluginName")` or
  `.with_dependencies(["A", "B"])`, which overrides `Plugin::dependencies()` so
  summer-rs builds the named plugins first. This eliminates non-deterministic
  startup panics when `#[event_listener]` functions inject components from
  plugins that may not yet have been built.

### Breaking Changes

- `SummerJaeb` is no longer a unit struct. All uses of the bare `SummerJaeb`
  expression must be replaced with `SummerJaeb::new()` (or
  `SummerJaeb::default()`).

## [0.2.3] - 2026-04-09

### Breaking Changes

- **`DeadLetter` struct has new fields.** `event: Arc<dyn Any + Send + Sync>`
  holds the original event payload, `failed_at: SystemTime` records when the
  failure occurred, and `listener_name: Option<&'static str>` identifies the
  handler that failed. Code that constructs or pattern-matches `DeadLetter`
  must be updated.
- **`EventBus::publish()` now returns middleware rejections.** The return type
  is unchanged (`Result<(), EventBusError>`) but a new
  `EventBusError::MiddlewareRejected(String)` variant may be returned when a
  middleware rejects the event.
- **`subscribe_with_policy` now requires `IntoFailurePolicy<M>` instead of
  `FailurePolicy`.** Passing a `FailurePolicy` (with retries) to a sync handler
  is now a compile error. Use `NoRetryPolicy` for sync handlers.
- **Removed `EventBusError::SyncRetryNotSupported`.** This runtime check is no
  longer needed because the type system prevents the invalid combination at
  compile time.
- **Removed `retry_delay_ms`. Use `retry_strategy = "fixed", retry_base_ms = N` instead.

### Added

- **Richer dead-letter context.** `DeadLetter` now carries the original event
  payload (`event`), a failure timestamp (`failed_at`), and the listener name (`listener_name`). Consumers can downcast `event` back to the original
  type.
- **Named subscriptions.** `EventHandler` and `SyncEventHandler` gain an
  optional `fn name(&self) -> Option<&'static str>` default method. The name
  is threaded through to `DeadLetter`, tracing spans, and introspection.
- **Introspection API.** `EventBus::stats()` returns a `BusStats` snapshot
  with total subscription count, per-event-type listener info (including
  names), registered event types, in-flight async task count, queue capacity,
  and shutdown status. New types: `BusStats`, `ListenerInfo`.
- **Once-off subscriptions.** `EventBus::subscribe_once()` and
  `subscribe_once_with_policy()` register handlers that fire exactly once and
  are then auto-removed. Retries are forced to zero. The `Subscription`
  handle's `unsubscribe()` returns `false` after auto-removal.
- **Middleware / interceptors.** `EventBus::add_middleware()` and
  `add_sync_middleware()` register cross-cutting, untyped middleware that runs
  before handler dispatch. Middleware returns `MiddlewareDecision::Continue` or
  `Reject(reason)`. On rejection, `publish()` returns
  `EventBusError::MiddlewareRejected`. Middlewares execute in FIFO order and
  can be removed via the returned `Subscription`. New traits: `Middleware`,
  `SyncMiddleware`. New type: `MiddlewareDecision`.
- **Test utilities.** Feature-gated `test-utils` module with `TestBus` — a
  wrapper around `EventBus` with per-type event capture buffers. Methods:
  `capture::<E>()`, `published::<E>()`, `assert_count::<E>(n)`,
  `assert_empty::<E>()`. Also includes `TestBusBuilder`.
- **`IntoFailurePolicy<M>` sealed trait.** Leverages existing `AsyncMode` /
  `SyncMode` marker types to enforce at compile time that sync handlers cannot
  be given retry policies.
- **`NoRetryPolicy` supports both sync and async handlers.** `NoRetryPolicy`
  implements `IntoFailurePolicy<AsyncMode>` as well, so it can be used with
  async handlers when retries are not desired.

### Changed (summer-jaeb-macros 0.1.3)

- `#[event_listener]` on sync handlers now generates `::jaeb::NoRetryPolicy`
  chains instead of `::jaeb::FailurePolicy`.
- Removed `retry_delay_ms` from all error messages and documentation.

### Added (summer-jaeb-macros 0.1.3)

- **Named subscriptions in `#[event_listener]`.** Macro-generated handlers now
  override `fn name()` automatically. By default the function name is used;
  `name = "custom"` overrides it; `name = ""` opts out (returns `None`).
- Attribute-parsing unit tests (13 tests covering name, retry, strategy, and
  error cases).

### Added (summer-jaeb 0.1.3)

- trybuild compile-fail test suite (12 tests covering all macro error paths).
- Config unit tests for deserialization and defaults.
- `serde_json` dev-dependency for config tests.

## [0.2.2] - 2026-04-09

### Fixed

- Async handler failures are now reaped promptly even when the bus is idle,
  using `tokio::select!` in the actor loop instead of polling only after
  processing a new message.
- Handler panics now flow through the retry/dead-letter pipeline instead of
  being silently logged and dropped.
- Type-erasure downcast failures now return an error instead of silently
  succeeding with `Ok(())`.
- Fixed redundant doc-link target in crate-level documentation.
- **Sync handlers no longer support retries.** Previously, sync handler retries
  with `retry_delay` would either block the actor loop (pre-0.2.2) or violate
  the "sync listeners complete before publish returns" contract (by spawning
  delayed retries into background tasks). Sync handlers now execute exactly once;
  on failure, a dead letter is emitted when enabled. Subscribing a sync handler
  with `max_retries > 0` returns `EventBusError::SyncRetryNotSupported`. This
  aligns with the ecosystem consensus that in-process sync dispatch is one-shot.
- **Actor `JoinHandle` is now stored and joined on shutdown.** The actor task
  handle was previously dropped immediately after spawning; it is now retained
  and awaited during `shutdown()` to observe panics.
- **Shutdown is now idempotent.** Calling `shutdown()` multiple times returns
  `Ok(())` on subsequent calls instead of erroring.

### Added

- Comprehensive doc comments on `FailurePolicy` fields, `DeadLetter` struct,
  `EventBus::unsubscribe`, and crate-level Tokio runtime requirement.
- `SubscriptionGuard` -- RAII wrapper that auto-unsubscribes on drop. Created
  via `Subscription::into_guard()`. Call `guard.disarm()` to prevent auto-
  unsubscribe.
- `EventBus::is_healthy()` -- returns whether the internal actor task is still
  running.
- `EventBusError::SyncRetryNotSupported` variant -- returned when subscribing a
  sync handler with `max_retries > 0`.
- `ConfigError` enum with `ZeroBufferSize` and `ZeroConcurrency` variants.
- `EventBusError::InvalidConfig(ConfigError)` variant for structured config
  validation errors.
- Async handler panic safety test.
- Concurrent publish/unsubscribe race test.
- `SubscriptionGuard` test suite (drop, disarm, post-shutdown safety).
- Backpressure test for `publish()` succeeding after channel drains.
- Mixed sync/async and contention benchmarks.

### Added (summer-jaeb-macros 0.1.2)

- `#[event_listener]` now validates that the return type is `HandlerResult`.
- Duplicate macro attributes (e.g. `retries` specified twice) now produce a
  compile error instead of silently using the last value.
- Split `lib.rs` into `attrs`, `validate`, and `codegen` modules.
- Collapsed nested `if` blocks to use Rust 2024 let-chains.

### Fixed (summer-jaeb 0.1.2)

- Removed redundant `#[must_use]` on internal `auto_listeners()` function (clippy `double_must_use`).
- Documented plugin startup panic behavior.

### Changed

- `Subscription` is now `#[must_use]` to prevent accidental drops that leave
  listeners registered.
- `SubscriptionId` generation uses `checked_add` and panics on overflow instead
  of silently saturating at `u64::MAX`.
- Narrowed `tokio` dependency from `features = ["full"]` to only the features
  actually used (`rt`, `rt-multi-thread`, `sync`, `macros`, `time`).
- Replaced sleep-based test synchronization with deterministic `shutdown()`
  draining for more reliable CI.
- CI now tests the full workspace (`--workspace`) including `summer-jaeb` and
  `summer-jaeb-macros`.
- Improved `jaeb-demo` example: reduced 20s sleep to 1s + shutdown, added
  `PaymentFailedEvent` demonstrating the dead-letter pipeline end-to-end.
- **`EventBus::new()` is now fallible**, returning `Result<EventBus, EventBusError>`
  instead of `EventBus`. Use `.expect("valid config")` or `?` at call sites.
- Comprehensive doc comments added to `actor.rs` and `handler.rs` documenting
  allocation costs per publish, O(n) listener removal, and the `Clone`
  requirement on async event types.
- Actor loop now eagerly reaps completed async tasks before processing each
  message, preventing dead-letter starvation under sustained publish load.

### Changed (summer-jaeb-macros 0.1.2)

- `retry_delay_ms` without `retries` now produces a compile error instead of
  being silently ignored.
- `retries` and `retry_delay_ms` on sync (non-async) listener functions now
  produce a compile error — retries are only supported for async handlers.

### Changed (summer-jaeb 0.1.2)

- Config loading failure now falls back to defaults with a warning log instead
  of panicking.
- Plugin docs updated to note that automatic shutdown is not supported (summer's
  `Plugin` trait has no teardown hook).

## [0.2.1]

### Fixed

- Documentation and metadata updates.

## [0.2.0]

### Changed

- `EventBus::shutdown()` now returns `Err(EventBusError::ShutdownTimeout)` when a
  configured `shutdown_timeout` deadline expires and in-flight async tasks are
  forcibly aborted. Previously, shutdown always returned `Ok(())` even when tasks
  were aborted.

## [0.1.0]

### Added

- Actor-based in-process event bus for Tokio applications.
- Typed event routing via `TypeId` with the blanket `Event` trait.
- Synchronous dispatch (`SyncEventHandler`) -- handlers run inline, publish
  awaits completion.
- Asynchronous dispatch (`EventHandler`) -- handlers run concurrently via
  `JoinSet`, publish returns immediately.
- `FailurePolicy` with configurable retries, retry delay, and dead-letter
  toggle.
- Dead-letter support with recursion guard preventing infinite loops.
- `Subscription` handles for unsubscribing by value or by `SubscriptionId`.
- `try_publish` for non-blocking, backpressure-aware publishing.
- Graceful `shutdown()` that drains queued messages and waits for in-flight
  async handlers.
- `EventBus::builder()` with `EventBusBuilder` for fine-grained configuration:
    - `handler_timeout` -- per-invocation timeout; exceeded handlers are treated
      as failures eligible for retry / dead-letter.
    - `max_concurrent_async` -- semaphore-bounded async task concurrency.
    - `default_failure_policy` -- applied to subscriptions that don't specify one.
    - `shutdown_timeout` -- deadline after which remaining async tasks are aborted.
- Optional `metrics` feature gate for Prometheus-compatible counters and
  histograms.
- Tracing instrumentation throughout the actor lifecycle.
- `ShutdownTimeout` error variant in `EventBusError`.
- CI/CD pipeline (GitHub Actions) with fmt, clippy, test matrix, doc build,
  and security audit.
- Criterion benchmarks for publish throughput, fan-out latency, and
  `try_publish`.
- Doc-tested examples on all public `EventBus` and `EventBusBuilder` methods.
- Crates.io metadata (`keywords`, `categories`, `readme`, `rust-version`).
