# AGENTS.md

Guidance for autonomous coding agents working in this repository.
Rust-specific guidelines are in `RUST_RULES.md`.

## Mission

- Maintain and evolve `jaeb`, an in-process snapshot-driven event bus for Tokio.
- Preserve correctness for dispatch, retry/dead-letter behavior, and shutdown guarantees.
- Keep public APIs and docs coherent across workspace crates.

## Workspace Overview

- Root crate: `jaeb` (library, integration tests)
- Plugin crate: `summer-jaeb` (summer-rs integration)
- Proc-macro crate: `jaeb-macros` (`#[handler]`, `#[dead_letter_handler]`; deprecated, removed before 1.0)
- Proc-macro crate: `summer-jaeb-macros` (`#[event_listener]`)
- Persistence crate: `jaeb-persistence` (DB-only `DbTransaction` trait + per-DB impls behind features, e.g. `sqlx`; it does
  NOT depend on `jaeb`, because `jaeb` depends on it optionally: `jaeb`'s `persistence` / `sqlx` features add
  `TransactionalEvents::commit_with(tx)` and `CommitError<DbErr> { Database, Stopped, Events }` in `src/persistence.rs`.
  A stopped bus with buffered events rolls back (drops `tx`) and returns `Stopped`, so data is never committed without its events.
  Otherwise DB commit first; on failure events are discarded (`Database`), on success published (first publish error as `Events`).
  New backends: a feature + `impl DbTransaction` in `jaeb-persistence` (orphan rule), a forwarding feature in `jaeb`
  (and summer-jaeb). Its tests (`cargo test -p jaeb-persistence --features sqlx`, SQLite in-memory) use `jaeb` as a
  path-only dev-dependency (stripped on publish). Publish order: `jaeb-persistence` before `jaeb`.
- Support crate: `jaeb-macro-support` (shared policy attribute parsing/validation/codegen used by `jaeb-macros` and
  `summer-jaeb-macros`)
- Examples: `examples/*` (workspace members, indexed in `USAGE.md` "Examples"); each small one runs to completion
  with `cargo run -p <name>` (`testing-recorder`: `cargo test -p testing-recorder`).

Key paths:

- `src/lib.rs` - public re-exports and module surface
- `src/bus.rs` - `EventBus` API and builder
- `src/bus/builder.rs` - `EventBusBuilder` with DI, sync `build()`
- `src/deps.rs` (private module; `Deps`, deprecated hidden `Dep<T>` and `__MacroDep` re-exported at the root) - dependency container for handler DI
- `src/registry.rs` - snapshot registry, dispatch lanes, async task tracking, failure notifications
- `src/handler.rs` - async/sync handler traits + type erasure (`IntoHandler`), `HandlerDescriptor`, `DeadLetterDescriptor`
- `src/types.rs` - `Event`, `SubscriptionPolicy`, `RetryStrategy`, `DeadLetter`, internal `BusConfig`
- `src/subscription.rs` - unsubscribe handle
- `src/bus/transactional.rs` - `EventBus::transactional()` / `TransactionalEvents` (buffer events, publish on commit)
- `src/error.rs` - bus/handler error types
- `tests/*.rs` - API-level behavior contracts
- `README.md` - overview + quick start (doctested via `src/lib.rs`); `USAGE.md` - the feature guide, doctested with
  `--all-features` (`UsageGuideDoctests` in `src/lib.rs`)
- `jaeb-macros/src/lib.rs` - `#[handler]` and `#[dead_letter_handler]` proc macros
- `jaeb-macros/src/codegen.rs` - code generation for handler structs and descriptor impls
- `summer-jaeb/src/lib.rs` - plugin registration pipeline
- `summer-jaeb-macros/src/lib.rs` - macro expansion and compile-time validation

## Build, Test, and Validation Commands

Run from repository root unless noted.

- Format: `cargo fmt --all`
- Lints: `cargo clippy --all-targets --all-features -- -D warnings`
- Root tests: `cargo test`
- Metrics feature tests: `cargo test --features metrics`
- Full workspace tests: `cargo test --workspace`
- Docs: `cargo doc --no-deps --all-features`
- Concurrency models: `RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests` (and with `--all-features`; loom, `src/**/loom_tests.rs`).
- Public API snapshots (CI job `public-api` diffs them; needs `cargo install --locked cargo-public-api@0.53.0` and
  `rustup toolchain install nightly-2026-12-10 --profile minimal`, the pinned nightly in `.github/workflows/ci.yml`):
  `cargo +nightly-2026-12-10 public-api -p jaeb --all-features -ss > public-api.txt` and
  `cargo +nightly-2026-12-10 public-api -p summer-jaeb --all-features -ss > public-api-summer-jaeb.txt`.
  Regenerate after any public API change and review the diff: every added line is new public surface.

Notes:

- CI enforces warnings as errors (`RUSTFLAGS=-Dwarnings`).
- CI also runs fmt, clippy, docs, security audit, and tests on Linux/macOS/Windows and stable/nightly.

## Architectural Model (Do Not Break)

### Core event bus model

- `EventBus` is a cloneable handle over shared runtime state (`Arc<Inner>`).
- Registered listeners hold only a weak bus handle (`WeakEventBus`), so dropping every `EventBus` frees the bus even without `shutdown`.
- Listener and middleware routing data is exposed as immutable snapshots (`ArcSwap<RegistrySnapshot>`).
- `publish` dispatches directly against the current snapshot and waits for sync listeners.
- Registry operations are synchronous (`subscribe*`, `add_middleware`, `unsubscribe`, `stats`, `EventBusBuilder::build`,
  descriptor `register`); only `publish`, `publish_and_wait` and `shutdown` are async. `SubscriptionGuard` unsubscribes synchronously on drop.

### Listener dispatch semantics

- Dispatch mode is inferred from trait implementation:
    - `EventHandler<E>` -> async dispatch
    - `SyncEventHandler<E>` -> sync dispatch
- Within one `publish`, sync and async listeners share one order (`SubscriptionPolicy::order`, lower first like Spring `@Order`, default 0; ties: registration order).
  Sync listeners run inline; async listeners are spawned when their turn comes. There is no per-type lock:
  concurrent publishers of the same event type do not serialize behind each other.
- Conditional listeners: `EventHandler::condition` / `SyncEventHandler::condition` (default `true`; closures via the
  `Conditional` wrapper; macros via `condition = path`) is evaluated in the listener's order slot, before spawn, the bus
  permit and the `max_concurrent` `try_acquire`. `false` skips: not an invocation (no retries, metrics, dead letter;
  only a `handler.skipped` trace event). A panicking condition fails the listener like a handler panic (it becomes
  the first attempt's error). Dead-letter listeners honor it too; the macros reject the attribute on them.
- A terminal sync failure (after retries, or a panic) stops the remaining listeners and `publish` returns
  `EventBusError::HandlerFailed` (Spring semantics). Later listeners (sync and async) do not run; async listeners spawned earlier keep running.
- Async listeners are spawned as tracked Tokio tasks; `publish` may return before they finish.
- Events are `Arc`-shared; only async *closure* handlers (`Fn(E, EventBus) -> Fut`) require `E: Clone`.
- `max_concurrent_async` applies backpressure: `publish` waits for a permit before spawning, and the permit is held for the
  whole task including retries. Publishes from inside an async handler of the same bus don't wait (the spawned task waits instead) to avoid deadlock.
  Those deferred tasks are unbounded (documented on `max_concurrent_async`; a real bound would need a second limit).
  Tasks a handler `tokio::spawn`s do not inherit the marker (no spawn hook): awaiting such a task that publishes can deadlock at the limit.
  Opt-in `publish_permit_timeout` turns that into `EventBusError::PermitTimeout` (`publish.permit_timeout` WARN): the waiting listener and all
  later ones are skipped, like a terminal sync failure. It applies only to waits in `publish`, not to deferred waits in spawned tasks.
- `publish_and_wait` dispatches like `publish` (passing an `AsyncWaiter` through `DispatchContext`; plain `publish` passes `None`),
  then waits for exactly the async listener tasks it spawned (retries and dead-letter delivery included; not follow-ups, not other publishes).
  Each task reports over an mpsc channel; fewer reports than spawned tasks means a shutdown-timeout abort -> `ShutdownTimeout`.
  Terminal async failures -> `EventBusError::AsyncHandlersFailed { failures: Vec<HandlerFailure> }` (dispatch order;
  `HandlerFailure` is shared with `HandlerFailed(Box<HandlerFailure>)`, built by `ListenerFailure::to_public`).
  A `publish` error (e.g. sync `HandlerFailed`) is returned after the already-spawned tasks finish. Inside an async listener of the same bus
  (`IN_ASYNC_HANDLER`, which also covers middleware of a publish awaited there) with `max_concurrent_async` set it fails with
  `EventBusError::WouldDeadlock` (permit deadlock); without the limit it is allowed. It fails the same way (from `spawn_async_listener`,
  after already-spawned tasks finish) for a `WhenFull::Wait` listener whose `max_concurrent` slot is held by the calling task or by a
  `publish_and_wait` caller waiting for it: `IN_ASYNC_HANDLER` (`AsyncTaskScope`) carries the task's own slot plus, when spawned by a
  `publish_and_wait`, the caller's held slots (compared by `Arc::ptr_eq`). Plain `publish` still defers. Dropping the future only stops the wait.
- `EventBus::next::<E>()` returns `NextEvent<E>` (resolves to `Arc<E>`), registered synchronously at the call (not first poll)
  in the bus's `NextWaiters` observer store (`Inner::waiters`, outside the snapshot: per-type map of `Observer`s under a mutex, plus an
  atomic count so publish skips the lock when nobody observes; O(1) register/drop), not a listener: after middleware, before every listener,
  `wake` removes the type's `Observer::Once` waiters (first publish wins) and pushes to its `Observer::Sink`s. Hidden from `stats()`,
  no metrics/logging. Observers hold only a weak bus handle and their id; dropping or resolving one removes it, and shutdown's drain end
  (or dropping the bus) drops all of them -> `next` gives `Stopped`, sinks close (`SinkHandle` closes on drop).
- `EventBus::stream::<E>()` / `stream_with_capacity` (`EventStream<E>`, `Stream<Item = Result<Arc<E>, Lagged>>`) and, behind the
  `testing` feature, `EventBus::record::<E>()` (`Recorder<E>`) are sinks in the same store (`src/bus/stream.rs`, `src/bus/recorder.rs`):
  a per-observer `VecDeque` buffer; a stream's is bounded (full -> drop oldest, next item `Lagged { missed }`; capacity 0 panics),
  a recorder's unbounded. Publishers never wait. A stream ends after its buffered events when closed; on a stopped bus or for a
  reference event type (WARN `stream.rejected`) the sink starts closed.
- Middleware: two traits, `Middleware<E>` (async) and `SyncMiddleware<E>` (sync; blanket impl for `Fn(&E) -> MiddlewareDecision`),
  no `event_name` parameter. One registration, `add_middleware::<E, M, Mode>` / builder `middleware`, through the
  `IntoMiddleware<E, Mode>` trick (like `IntoHandler`, `src/middleware.rs`); `E = AnyEvent` routes (by `TypeId`) to the global list,
  any other `E` to its type slot. Erased fns take `(event_name, &EventType)`; only global middleware builds an `AnyEvent`
  (stack value for sync/`after`, one `Arc` for async). Order: global, then typed, each by registration.
- Middleware `after` hooks (provided no-op on both traits, erased as the `ErasedMiddleware::after` field): when one dispatch ends
  (`MiddlewareChain::finish` in `dispatch_with_snapshot`, also on early stops and rejections), every middleware whose `process`
  returned `Continue` gets `after(.., &PublishOutcome { result, elapsed, async_spawned, cancelled })` in reverse order exactly once
  (`MiddlewareChain::finish`; its `Drop` calls them with `cancelled: true`, `result: Ok(())` if the publish future is dropped); rejecting/panicking
  ones and later ones get none. Panics are caught (`middleware.after_panicked` ERROR), never change the result. Async listener
  results are not included. Dead-letter delivery: `DeadLetter` middleware only (global skipped), `async_spawned: 0`. The no-listener fast path runs none.
- Wildcard listeners (`subscribe_all`, or any `subscribe*` with `E = AnyEvent`; `ListenerEntry::wildcard`): kept in `MutableRegistry::wildcards`,
  merged by `listener_sort_key` into every type slot's cached list except `DeadLetter`'s (adding/removing one rebuilds all slots),
  plus a snapshot-level wildcard-only slot (`RegistrySnapshot::slot_for`, never for `DeadLetter`) for types without a slot,
  so the no-listener fast path also requires no wildcards. Dispatch wraps the event in an `AnyEvent` (`handler_event`) for
  their condition and handler; failure records / dead letters keep the original event and name. `stats()`: only in
  `BusStats::wildcard_subscriptions`, counted once in `total_subscriptions()`.
- `publish_arc` dispatches an `Arc<E>` as `E` (`dispatch_accepted` takes `Arc<E>`). Every entry point
  calls `reject_unsupported_event_type`: `&X`, `Arc<X>`/`Box<X>` (last path segment before the first `<` of `type_name`)
  and `AnyEvent` -> `EventBusError::UnsupportedEventType` (Display tells reference from wrapper); `stream`/`record` start
  closed, `next` errors. `subscribe*` with `E = AnyEvent` is the exception: it registers a wildcard listener.
- `publish_detached` (for sync listeners) takes the dispatch guard before returning `Ok` and runs the publish as a tracked task,
  so shutdown's dispatch drain delivers every accepted detached event.
- `publish_after` (`src/bus/scheduled.rs`, sync, return `ScheduledPublish`): not durable, plain `tokio::spawn`
  (NOT the tracker, so not in flight: `wait_idle` and the shutdown drain never wait for a delay), holding only a `WeakEventBus`.
  The task `select!`s (biased) `stopping()` (obtained at schedule time), `cancel()` (`Notify`), then the sleep. On fire it takes
  `begin_owned_dispatch` (closed -> cancelled) and dispatches as a tracked task like `publish_detached` (`publish_after.failed` ERROR).
  So once shutdown started nothing pending is delivered, even if due. Rejected with `Stopped` once stopped (no own-work exception).
  `Inner::scheduled_pending` is decremented exactly once by whoever wins `State::finish` (PENDING -> FIRED/CANCELLED:
  the firing task, `cancel()`, or the task's `PendingGuard` on any other exit); `is_pending()`/`cancel()` also treat a
  stopped or dropped bus (`State::inner`, weak) as cancelled. It feeds `BusStats::scheduled_pending` and the single
  `publish_after.cancelled` WARN (`count`) on the first `close_dispatches` in `shutdown`. Dropping the handle does not cancel.

### Transactional events

- `bus.transactional()` returns `TransactionalEvents` (`Send + Sync`, holds a strong `EventBus`, short-lived).
- `publish` is sync and only buffers (type-erased, order-preserving, no `E: Clone`); it rejects reference and `Arc`/`Box` event types
  eagerly, but `Stopped` is only reported at commit.
- `commit().await` publishes every buffered event in order through the normal `publish`. A failure does not stop the
  rest: the first error is returned, later ones are logged WARN `transactional.publish_failed`. On `Stopped` the rest
  is discarded (one WARN with `discarded` count). Not cancel-safe (unpublished events are dropped).
- `rollback()` / drop discards the buffer (debug `transactional.discarded` when non-empty).

### Failure handling and dead letters

- Each listener has one `SubscriptionPolicy` (sync and async alike):
    - `order` (lower runs first)
    - `max_retries`
    - `retry_strategy` (default `Fixed(SubscriptionPolicy::DEFAULT_RETRY_DELAY)`, 100 ms; validated at subscribe; exponential needs `0 < base <= max`, else `ConfigError::InvalidRetryStrategy`)
    - optional `retry_if` fn-pointer predicate (compared by address in `PartialEq`, keeps the policy `Copy`)
    - `dead_letter` toggle (async listeners only; ignored for sync)
    - optional `timeout` (async only; overrides bus `handler_timeout`; zero rejected at subscribe/build)
    - optional `max_concurrent` (async only; per-listener FIFO semaphore, taken before the bus permit; zero rejected as `ZeroConcurrency`)
      with `when_full` (`WhenFull`, `#[non_exhaustive]`): `Wait` (default) waits via `acquire_permit` in the listener's order slot
      (`publish.permit_wait`, `publish_permit_timeout` -> `PermitTimeout`; deferred into the spawned task when nested in an async
      handler of the same bus, then the bus permit is deferred too); `Drop` `try_acquire`s and drops the event with `handler.dropped`
      WARN + `eventbus.handler.dropped`, `publish` returns `Ok`, no dead letter. Macros: `when_full = "wait" | "drop"` (async only, needs `max_concurrent`)
    - optional `name` (overrides the handler's `name()`).
      `name()` defaults to the handler type's short name (`None` for closures and fn pointers).
- There is no bus-wide default policy: `subscribe` uses `SubscriptionPolicy::default()`; only `handler_timeout` is bus-wide.
- Retries happen per listener invocation, for both sync and async listeners. A handler panic is never retried (wrapped as `NonRetryable` internally).
- A panic fails with the public `HandlerPanicked` error, an async timeout with `HandlerTimedOut` (retried like any error).
- An error wrapped in `NonRetryable` (`non_retryable(e)`) or rejected by `retry_if` ends retries early; the bus unwraps
  `NonRetryable` before building the dead letter / `HandlerFailed`.
- Dead letters are emitted after terminal **async** failure when enabled; sync failures propagate to the publisher instead.
- Dead-letter listeners may be sync or async. `deliver_dead_letter` runs them in `order`, awaited inline in the failing
  async listener's task (async ones via `execute_async_listener`: retries, `condition`, bus `handler_timeout`; never spawned,
  no `max_concurrent`/bus permit, while the failing task keeps its own). So `publish_and_wait` and shutdown drain cover them.
- One failing dead-letter listener does not stop the other dead-letter listeners.
- Failures are always logged via `tracing` (`handler.failed`, `handler.retry`, `handler.dropped`, `dead_letter.dropped`, `dead_letter.no_listener`).
  `handler.failed` is WARN for a sync listener whose error `publish` returns and for a user `non_retryable` error (never for a panic), ERROR otherwise;
  the `trace` feature only adds span propagation and trace-level events.
- Dead-letter delivery skips global middleware (only `DeadLetter` middleware applies), so allow-lists cannot drop failure records.
- `DeadLetter::event` is the original event as an `AnyEvent` (`name()`, `downcast_ref`; no separate `event_name` field),
  never a wildcard listener's `AnyEvent` wrapper. `AnyEvent::event_type_id()` (not `type_id`, which would shadow `Any::type_id`).
- Dead-letter recursion is explicitly guarded (a `DeadLetter` failure must not produce another dead letter).
- Every `DeadLetter` listener gets `dead_letter = false` (forced in `subscribe_internal`); `subscribe_dead_letters` is
  `subscribe` for `DeadLetter` (policy `SubscriptionPolicy::default()`), `subscribe_with_policy::<DeadLetter, ..>` sets order etc.
- Terminal failures are finalized directly, including dead-letter publication when enabled.

### Shutdown semantics

- `shutdown` marks the bus stopped, closes ingress, drains accepted publish dispatch tasks, then waits for queued/running async work.
  Called from inside the same bus's own work (async listener, or middleware/sync listener of an accepted dispatch), it closes ingress and drains in a spawned task instead (no self-deadlock).
- `shutdown_timeout` defaults to 30 s (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`); remaining worker tasks are aborted at
  the deadline. `shutdown_timeout_unbounded()` removes the deadline.
- `EventBus::stopping()` resolves once `close_dispatches` flips the closed bit (a `watch::Sender<bool>` on `Inner`), or
  when the bus is dropped (closed channel); it holds only a receiver, so it never keeps the bus alive. `shutdown_deadline()`
  is set once in the same place (first close, before the signal) to now + `shutdown_timeout`; `None` while running or unbounded.
- After shutdown, all operations should return `EventBusError::Stopped`, except the read-only `stats()`, which keeps working.
  Exception: while the drain runs (and has not timed out), the bus's own in-flight work may publish follow-ups: async listener
  tasks (task-local `IN_ASYNC_HANDLER`) and the middleware/sync listeners of an accepted dispatch (task-local `IN_DISPATCH`, a chain of bus ids, so it survives an awaited dispatch of another bus);
  they are accepted and drained too (`in_own_work_during_drain` in `begin_dispatch`).

## summer-jaeb Plugin Contracts

- Reads config under `[jaeb]` (see `summer-jaeb/src/config.rs`); every duration key is in milliseconds (`*_ms`).
- Builds `EventBus` through `EventBus::builder()` and registers it as a summer component.
- Discovers listeners through `inventory` and calls registrar `register()` during plugin build. The registrar trait
  (`TypedListenerRegistrar`) lives in the `#[doc(hidden)] _private` module with the `inventory` re-export; macro codegen
  names `::summer_jaeb::_private::TypedListenerRegistrar`.
- `JaebConfig` (`config::Config`) is `#[non_exhaustive]`: users get it from summer's config (serde `Default`), never by struct literal.
- Listener auto-registration is expected to work without manual wiring.
- Registration order is `inventory` (link) order, so equal `order` values have no defined relative order (as in Spring); docs tell users to give distinct values when order matters.
- Registers a summer shutdown hook that calls `EventBus::shutdown()`; a shutdown error is logged, not propagated.
- An invalid `[jaeb]` section (wrong types, unknown keys via `deny_unknown_fields`) panics at startup; a missing section means defaults.
- The `sqlx` feature only forwards `jaeb/sqlx` and re-exports `CommitError` / `DbTransaction`; no DB code lives in summer-jaeb.

## `#[handler]` and `#[dead_letter_handler]` Macro Contracts (DEPRECATED, frozen)

Deprecated since 0.8.0 (`#[deprecated]` on the proc-macro functions, so each use site warns); removal before 1.0.
Frozen: no new attributes or features; only fixes. Internal uses (tests, trybuild) need `#![allow(deprecated)]`
at module/crate level (an item-level `#[allow]` does not cover the attribute itself). Docs and examples teach plain
handlers instead (USAGE.md "Migrating from the standalone macros"). `jaeb-macro-support` stays (summer uses it).

These macros live in `jaeb-macros` and generate structs implementing `HandlerDescriptor`
and `DeadLetterDescriptor` respectively. Registration happens through `EventBusBuilder`.

- `#[handler]` — applies to free async or sync functions taking `&EventType`.
    - Keeps the function callable under its own name (`Dep<T>` params rewritten to `::jaeb::__MacroDep<&T>`, the
      non-deprecated hidden alias of the deprecated `Dep`, with `#[allow(deprecated)]` on the param for the user's `Dep(x)`
      pattern; the generated handler impl allows it too, so users see only the macro warning plus one for importing `Dep`) and generates
      `<PascalCase>Handler` (`on_order` -> `OnOrderHandler`), which users register; no same-name const.
    - Generates `impl HandlerDescriptor` calling `bus.subscribe_with_policy` (policy starts from `SubscriptionPolicy::default()`).
    - **Compile error** if applied to a function taking `&DeadLetter` — use `#[dead_letter_handler]` instead.
    - Policy attributes: `retries`, `retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `condition`, `name`, `order` — allowed on both async and sync handlers; `dead_letter`, `timeout_ms`, `max_concurrent` and `when_full` are async-only (compile error on sync functions); `when_full` requires `max_concurrent`.
    - Return type must be explicit; it is checked by the compiler (the generated call is spanned at the return type), not by spelling.
    - Retry strategy attributes and `retry_if` require `retries` > 0 (`retries = 0` is rejected like a missing `retries`); exponential/jitter require both `retry_base_ms` and `retry_max_ms`,
      with `0 < retry_base_ms <= retry_max_ms` (mirrors the runtime `ConfigError::InvalidRetryStrategy`).
    - A function name whose PascalCase form does not start with a letter (`_1st`) is a compile error.
- `#[dead_letter_handler]` — applies to sync or async free functions taking `&DeadLetter`.
    - Keeps the function callable; generates `<PascalCase>Handler` implementing `SyncEventHandler<DeadLetter>` (sync) or `EventHandler<DeadLetter>` (async).
    - Generates `impl DeadLetterDescriptor` calling `bus.subscribe_dead_letters`.
    - **Compile error** if event type is not `DeadLetter`, or if policy attrs are present (`name` is allowed).
- Generated code uses absolute paths (`::jaeb`) to avoid import fragility. Generated locals and method parameters use `__jaeb_*` names (`__jaeb_bus`, `__jaeb_deps`, `__jaeb_handler`, `__jaeb_app`)
  so spliced user paths such as `retry_if` cannot resolve to them.

## `#[event_listener]` Macro Contracts

The macro in `summer-jaeb-macros` must keep these guarantees:

- Target must be a free function (not a method).
- First parameter must be `&EventType`.
- Return type must be explicit (`-> HandlerResult`).
- Additional parameters must use `Component(name): Component<Type>` syntax. The kept function's `Component<T>` params are rewritten
  to `Component<&T>`; the listener holds each component (cloned once at registration) and lends it per event (no per-event clone).
- Async functions map to `EventHandler`; sync functions map to `SyncEventHandler`.
- Dead-letter listeners (`DeadLetter`) may be sync or async; they register through `subscribe_dead_letters`.
- Policy attributes match `#[handler]`: `retries`, `retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `condition`, `name`, `order`, `dead_letter`, `timeout_ms`, `max_concurrent`, `when_full`.
- Failure policy attrs are rejected for dead-letter listeners.
- `dead_letter`, `timeout_ms`, `max_concurrent` and `when_full` are rejected on sync (non-DeadLetter) listeners.
- Generated code must use absolute paths (`::jaeb`, `::summer`, `::summer_jaeb`) to avoid import fragility. Generated locals and method parameters use `__jaeb_*` names (`__jaeb_bus`, `__jaeb_deps`, `__jaeb_handler`, `__jaeb_app`)
  so spliced user paths such as `retry_if` cannot resolve to them.

## Style and Conventions

- Rust edition: 2024.
- Unsafe code is forbidden (`#![forbid(unsafe_code)]` in root crate).
- `IntoHandler` / `IntoMiddleware` are sealed (supertraits in the private `handler::sealed` module; only the blanket impls
  over the handler/middleware traits exist). The `AsyncMode` / `SyncMode` markers are `#[doc(hidden)]` but stay exported
  for turbofish use. Modules are private; the API is the root re-exports.
- Use `tracing` for operational signals; preserve existing event/span names where possible.
- Follow existing test style:
    - integration tests in `tests/`
    - explicit `expect("...")` messages
    - deterministic assertions for async behavior (timeouts/notifications when needed)
- Keep `rustfmt.toml` constraints in mind (`max_width = 150`).

## Change Guidance by Area

### If editing dispatch/runtime logic

- Atomics, `Mutex` and `Notify` in `bus.rs`, `bus/scheduled.rs`, `registry/tracker.rs` and `registry/waiters.rs` come from `crate::sync`
  (swapped for loom under `cfg(jaeb_loom)`); keep using the shim there and re-run the loom models after changing those protocols.
  Under `jaeb_loom` only the `loom_tests` filter works (the `Notify` stand-in never wakes).
- Re-run at least: `dispatch`, `retry`, `dead_letter`, `shutdown`, `panic_safety` tests.
- Verify behavior for both sync and async handlers.
- Verify dead-letter behavior during normal operation and shutdown-drain path.

### If editing public API (`bus.rs`, `types.rs`, `handler.rs`)

- Update docs/examples in code comments and `README.md`.
- Preserve re-exports in `src/lib.rs` unless intentionally changing API surface.
- Add or adjust integration tests for any behavior change.

### If editing macro/plugin crates

- Run workspace tests (`cargo test --workspace`).
- Validate compile-time diagnostics remain clear and specific.
- For `jaeb-macros`: verify generated `HandlerDescriptor`/`DeadLetterDescriptor` impls compile correctly with the builder.
- Ensure state injection and inventory registration still work in `summer-jaeb-demo`.

## Known Nuances

- `cargo test` at workspace root primarily exercises the root package; use `--workspace` (or `-p`) when touching sub-crates.

## Checklist for Agents

- Code compiles and is formatted.
- Reviewer subagent was invoked and issues are addressed.
- Clippy passes with `-D warnings`.
- Relevant tests pass (feature/workspace scope based on change).
- Public docs updated when semantics or API changed.
- `CHANGELOG.md` updated when introducing user-visible behavior changes.
- CHANGELOG `[Unreleased]` + MIGRATION.md updated for breaking changes.
- Ask user about increasing the patch version in `Cargo.toml` after a code change.
- `cargo doc --workspace --no-deps --all-features`
- Public API snapshots (`public-api.txt`, `public-api-summer-jaeb.txt`) regenerated and their diff reviewed when the API changed.
