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
- Proc-macro crate: `jaeb-macros` (`#[handler]`, `#[dead_letter_handler]`)
- Proc-macro crate: `summer-jaeb-macros` (`#[event_listener]`)
- Support crate: `jaeb-macro-support` (shared policy attribute parsing/validation/codegen used by `jaeb-macros` and
  `summer-jaeb-macros`)
- Examples:
    - `examples/jaeb-demo`
    - `examples/summer-jaeb-demo`

Key paths:

- `src/lib.rs` - public re-exports and module surface
- `src/bus.rs` - `EventBus` API and builder
- `src/bus/builder.rs` - `EventBusBuilder` with DI, sync `build()`
- `src/deps.rs` - `Deps`/`Dep<T>` dependency container for handler DI
- `src/registry.rs` - snapshot registry, dispatch lanes, async task tracking, failure notifications
- `src/handler.rs` - async/sync handler traits + type erasure (`IntoHandler`), `HandlerDescriptor`, `DeadLetterDescriptor`
- `src/types.rs` - `Event`, `SubscriptionPolicy`, `RetryStrategy`, `DeadLetter`, internal `BusConfig`
- `src/subscription.rs` - unsubscribe handle
- `src/error.rs` - bus/handler error types
- `tests/*.rs` - API-level behavior contracts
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

Notes:

- CI enforces warnings as errors (`RUSTFLAGS=-Dwarnings`).
- CI also runs fmt, clippy, docs, security audit, and tests on Linux/macOS/Windows and stable/nightly.

## Architectural Model (Do Not Break)

### Core event bus model

- `EventBus` is a cloneable handle over shared runtime state (`Arc<Inner>`).
- Registered listeners hold only a weak bus handle (`WeakEventBus`), so dropping every `EventBus` frees the bus even without `shutdown`.
- Listener and middleware routing data is exposed as immutable snapshots (`ArcSwap<RegistrySnapshot>`).
- `publish` dispatches directly against the current snapshot and waits for sync listeners.
- Registry operations are synchronous (`subscribe*`, `add_*middleware`, `unsubscribe`, `stats`, `EventBusBuilder::build`,
  descriptor `register`); only `publish` and `shutdown` are async. `SubscriptionGuard` unsubscribes synchronously on drop.

### Listener dispatch semantics

- Dispatch mode is inferred from trait implementation:
    - `EventHandler<E>` -> async dispatch
    - `SyncEventHandler<E>` -> sync dispatch
- Within one `publish`, sync and async listeners share one order (`SubscriptionPolicy::order`, lower first like Spring `@Order`, default 0; ties: registration order).
  Sync listeners run inline; async listeners are spawned when their turn comes. There is no per-type lock:
  concurrent publishers of the same event type do not serialize behind each other.
- A terminal sync failure (after retries, or a panic) stops the remaining listeners and `publish` returns
  `EventBusError::HandlerFailed` (Spring semantics). Later listeners (sync and async) do not run; async listeners spawned earlier keep running.
- Async listeners are spawned as tracked Tokio tasks; `publish` may return before they finish.
- Events are `Arc`-shared; only async *closure* handlers (`Fn(E, EventBus) -> Fut`) require `E: Clone`.
- `max_concurrent_async` applies backpressure: `publish` waits for a permit before spawning, and the permit is held for the
  whole task including retries. Publishes from inside an async handler of the same bus don't wait (the spawned task waits instead) to avoid deadlock.
  Those deferred tasks are unbounded (documented on `max_concurrent_async`; a real bound would need a second limit).
- `publish_detached` (for sync listeners) takes the dispatch guard before returning `Ok` and runs the publish as a tracked task,
  so shutdown's dispatch drain delivers every accepted detached event.

### Failure handling and dead letters

- Each listener has one `SubscriptionPolicy` (sync and async alike):
    - `order` (lower runs first)
    - `max_retries`
    - optional `retry_strategy` (none = fixed `SubscriptionPolicy::DEFAULT_RETRY_DELAY`, 100 ms; exponential needs `0 < base <= max`, else `ConfigError::InvalidRetryStrategy`)
    - optional `retry_if` fn-pointer predicate (compared by address in `PartialEq`, keeps the policy `Copy`)
    - `dead_letter` toggle (async listeners only; ignored for sync)
    - optional `timeout` (async only; overrides bus `handler_timeout`; zero rejected at subscribe/build)
    - optional `max_concurrent` (async only; per-listener semaphore, `try_acquire` before the bus permit: a full listener
      drops the event with `handler.dropped` WARN + `eventbus.handler.dropped`, `publish` returns `Ok`, no dead letter; zero rejected as `ZeroConcurrency`)
    - optional `name` (overrides the handler's `name()`; stripped from the builder's default policy).
      `name()` defaults to the handler type's short name (`None` for closures and fn pointers).
- Retries happen per listener invocation, for both sync and async listeners, and are configured per listener only:
  `build()` rejects a `default_subscription_policy` that sets `max_retries`/`retry_strategy`/`retry_if`
  (`ConfigError::RetryInDefaultPolicy`). A handler panic is never retried (wrapped as `NonRetryable` internally).
- A panic fails with the public `HandlerPanicked` error, an async timeout with `HandlerTimedOut` (retried like any error).
- An error wrapped in `NonRetryable` (`non_retryable(e)`) or rejected by `retry_if` ends retries early; the bus unwraps
  `NonRetryable` before building the dead letter / `HandlerFailed`.
- Dead letters are emitted after terminal **async** failure when enabled; sync failures propagate to the publisher instead.
- One failing dead-letter listener does not stop the other dead-letter listeners.
- Failures are always logged via `tracing` (`handler.failed`, `handler.retry`, `handler.dropped`, `dead_letter.dropped`, `dead_letter.no_listener`).
  `handler.failed` is WARN for a sync listener whose error `publish` returns and for a user `non_retryable` error (never for a panic), ERROR otherwise;
  the `trace` feature only adds span propagation and trace-level events.
- Dead-letter delivery skips global middleware (only typed `DeadLetter` middleware applies), so allow-lists cannot drop failure records.
- Dead-letter recursion is explicitly guarded (a `DeadLetter` failure must not produce another dead letter).
- `subscribe_dead_letters` always forces `dead_letter = false` for that listener.
- Terminal failures are finalized directly, including dead-letter publication when enabled.

### Shutdown semantics

- `shutdown` marks the bus stopped, closes ingress, drains accepted publish dispatch tasks, then waits for queued/running async work.
  Called from inside the same bus's own work (async listener, or middleware/sync listener of an accepted dispatch), it closes ingress and drains in a spawned task instead (no self-deadlock).
- `shutdown_timeout` defaults to 30 s (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`); remaining worker tasks are aborted at
  the deadline. `shutdown_timeout_unbounded()` removes the deadline.
- After shutdown, all operations should return `EventBusError::Stopped`, except the read-only `stats()`, which keeps working.
  Exception: while the drain runs (and has not timed out), the bus's own in-flight work may publish follow-ups: async listener
  tasks (task-local `IN_ASYNC_HANDLER`) and the middleware/sync listeners of an accepted dispatch (task-local `IN_DISPATCH`);
  they are accepted and drained too (`in_own_work_during_drain` in `begin_dispatch`).

## summer-jaeb Plugin Contracts

- Reads config under `[jaeb]` (see `summer-jaeb/src/config.rs`).
- Builds `EventBus` through `EventBus::builder()` and registers it as a summer component.
- Discovers listeners through `inventory` and calls registrar `register()` during plugin build.
- Listener auto-registration is expected to work without manual wiring.
- Registration order is `inventory` (link) order, so equal `order` values have no defined relative order (as in Spring); docs tell users to give distinct values when order matters.
- Registers a summer shutdown hook that calls `EventBus::shutdown()`; a shutdown error is logged, not propagated.
- An invalid `[jaeb]` section (wrong types, unknown keys via `deny_unknown_fields`) panics at startup; a missing section means defaults.

## `#[handler]` and `#[dead_letter_handler]` Macro Contracts

These macros live in `jaeb-macros` and generate structs implementing `HandlerDescriptor`
and `DeadLetterDescriptor` respectively. Registration happens through `EventBusBuilder`.

- `#[handler]` — applies to free async or sync functions taking `&EventType`.
    - Keeps the function callable under its own name (`Dep<T>` params rewritten to `Dep<&T>`) and generates
      `<PascalCase>Handler` (`on_order` -> `OnOrderHandler`), which users register; no same-name const.
    - Generates `impl HandlerDescriptor` calling `bus.subscribe_with_policy` (policy starts from `bus.default_policy()`).
    - **Compile error** if applied to a function taking `&DeadLetter` — use `#[dead_letter_handler]` instead.
    - Policy attributes: `retries`, `retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `name`, `order` — allowed on both async and sync handlers; `dead_letter`, `timeout_ms` and `max_concurrent` are async-only (compile error on sync functions).
    - Return type must be explicit; it is checked by the compiler (the generated call is spanned at the return type), not by spelling.
    - Retry strategy attributes and `retry_if` require `retries`; exponential/jitter require both `retry_base_ms` and `retry_max_ms`,
      with `0 < retry_base_ms <= retry_max_ms` (mirrors the runtime `ConfigError::InvalidRetryStrategy`).
    - A function name whose PascalCase form does not start with a letter (`_1st`) is a compile error.
- `#[dead_letter_handler]` — applies to sync-only free functions taking `&DeadLetter`.
    - Keeps the function callable; generates `<PascalCase>Handler` implementing `SyncEventHandler<DeadLetter>`.
    - Generates `impl DeadLetterDescriptor` calling `bus.subscribe_dead_letters`.
    - **Compile error** if `async`, if event type is not `DeadLetter`, or if policy attrs are present (`name` is allowed).
- Generated code uses absolute paths (`::jaeb`) to avoid import fragility.

## `#[event_listener]` Macro Contracts

The macro in `summer-jaeb-macros` must keep these guarantees:

- Target must be a free function (not a method).
- First parameter must be `&EventType`.
- Return type must be explicit (`-> HandlerResult`).
- Additional parameters must use `Component(name): Component<Type>` syntax.
- Async functions map to `EventHandler`; sync functions map to `SyncEventHandler`.
- Dead-letter listeners (`DeadLetter`) must be sync.
- Policy attributes match `#[handler]`: `retries`, `retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `name`, `order`, `dead_letter`, `timeout_ms`, `max_concurrent`.
- Failure policy attrs are rejected for dead-letter listeners.
- `dead_letter`, `timeout_ms` and `max_concurrent` are rejected on sync (non-DeadLetter) listeners.
- Generated code must use absolute paths (`::jaeb`, `::summer`, `::summer_jaeb`) to avoid import fragility.

## Style and Conventions

- Rust edition: 2024.
- Unsafe code is forbidden (`#![forbid(unsafe_code)]` in root crate).
- Use `tracing` for operational signals; preserve existing event/span names where possible.
- Follow existing test style:
    - integration tests in `tests/`
    - explicit `expect("...")` messages
    - deterministic assertions for async behavior (timeouts/notifications when needed)
- Keep `rustfmt.toml` constraints in mind (`max_width = 150`).

## Change Guidance by Area

### If editing dispatch/runtime logic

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
- Ask user about increasing the patch version in `Cargo.toml` after a code change.
- `cargo doc --workspace --no-deps --all-features`
