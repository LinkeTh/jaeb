# Architecture

Runtime model and invariants of `jaeb`. Do not break these; update this file when a change alters them.

## Persistence (`jaeb-persistence`)

- `jaeb-persistence` is a DB-only `DbTransaction` trait + per-DB impls behind features (e.g. `sqlx`). It does NOT depend
  on `jaeb`, because `jaeb` depends on it optionally: `jaeb`'s `persistence` / `sqlx` features add
  `TransactionalEvents::commit_with(tx)` and `CommitError<DbErr> { Database, Stopped, Events }` in `src/persistence.rs`.
- A stopped bus with buffered events rolls back (drops `tx`) and returns `Stopped`, so data is never committed without its events.
  Otherwise DB commit first; on failure events are discarded (`Database`), on success published (first publish error as `Events`).
  `CommitError::is_committed()` is `true` exactly for `Events` (data saved); keep it so if variants are added.
  Not cancel-safe after the DB commit: a dropped future loses the unpublished events (WARN, see below); callers that
  can be cancelled spawn it.
- New backends: a feature + `impl DbTransaction` in `jaeb-persistence` (orphan rule), a forwarding feature in `jaeb`
  (and summer-jaeb).
- Its tests (`cargo test -p jaeb-persistence --features sqlx`, SQLite in-memory) use `jaeb` as a path-only
  dev-dependency (stripped on publish). Publish order: `jaeb-persistence` before `jaeb`.

## Core event bus model

- `EventBus` is a cloneable handle over shared runtime state (`Arc<Inner>`).
- Registered listeners hold only a weak bus handle (`WeakEventBus`), so dropping every `EventBus` frees the bus even without `shutdown`.
- Listener and middleware routing data is exposed as immutable snapshots (`ArcSwap<RegistrySnapshot>`).
- `publish` dispatches directly against the current snapshot and waits for sync listeners.
- Registry operations are synchronous (`subscribe*`, `add_middleware`, `unsubscribe`, `stats`, `EventBusBuilder::build`,
  descriptor `register`); only `publish`, `publish_and_wait` and `shutdown` are async. `SubscriptionGuard` unsubscribes synchronously on drop.

## Listener dispatch semantics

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
  the first attempt's error). Dead-letter listeners honor it too; `#[event_listener]` accepts it on them, the deprecated `#[dead_letter_handler]` does not.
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
  `ArcSwap<HashSet<TypeId>>` of every type observed since the last `clear` (a superset of the keys, grown under the mutex,
  emptied only at shutdown, so a `next()` loop does not rewrite it per event), so publish skips the lock for every type
  never observed; a stale entry only costs the lock; O(1) register/drop), not a listener: after middleware, before every listener,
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

## Transactional events

- `bus.transactional()` returns `TransactionalEvents` (`Send + Sync`, holds a strong `EventBus`, short-lived).
- `publish` is sync and only buffers (type-erased, order-preserving, no `E: Clone`); it rejects reference and `Arc`/`Box` event types
  eagerly, but `Stopped` is only reported at commit.
- `commit().await` publishes every buffered event in order through the normal `publish`. A failure does not stop the
  rest: the first error is returned, later ones are logged WARN `transactional.publish_failed`. On `Stopped` the rest
  is discarded (one WARN with `discarded` count). Not cancel-safe: the unpublished events stay in `pending` (reversed,
  drained with `pop()`), so dropping the future mid-publish discards them with WARN `transactional.commit_cancelled`
  (`discarded` count of untouched events, plus `in_flight` when one was mid-publish and may be partly delivered).
- `rollback()` / drop discards the buffer (debug `transactional.discarded` when non-empty).

## Failure handling and dead letters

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

## Shutdown semantics

- `shutdown` marks the bus stopped, closes ingress, drains accepted publish dispatch tasks, then waits for queued/running async work.
  Called from inside the same bus's own work (async listener, or middleware/sync listener of an accepted dispatch), it closes ingress and drains in a spawned task instead (no self-deadlock).
- `shutdown_timeout` defaults to 30 s (`EventBusBuilder::DEFAULT_SHUTDOWN_TIMEOUT`); remaining worker tasks are aborted at
  the deadline. `shutdown_timeout_unbounded()` removes the deadline.
- When the drain ends (done or timed out), `drain_after_close` empties the registry and publishes an empty snapshot
  (`EventBus::release_handlers`): a stopped bus never calls its listeners/middleware again, and a user listener that
  owns an `EventBus` clone would otherwise keep the bus and its captures (e.g. a DB pool) alive forever. `stats()` keeps
  reporting the subscriptions from a copy frozen at that point (`MutableRegistry::released`). Work still running after a
  timeout keeps the snapshot it loaded; the old registry and snapshot are dropped after unlocking (a handler's drop may re-lock).
- `EventBus::stopping()` resolves once `close_dispatches` flips the closed bit (a `watch::Sender<bool>` on `Inner`), or
  when the bus is dropped (closed channel); it holds only a receiver, so it never keeps the bus alive. `shutdown_deadline()`
  is set once in the same place (first close, before the signal) to now + `shutdown_timeout`; `None` while running or unbounded.
- After shutdown, all operations should return `EventBusError::Stopped`, except the read-only `stats()`, which keeps working.
  Exception: while the drain runs (and has not timed out), the bus's own in-flight work may publish follow-ups: async listener
  tasks (task-local `IN_ASYNC_HANDLER`) and the middleware/sync listeners of an accepted dispatch (task-local `IN_DISPATCH`, a chain of bus ids, so it survives an awaited dispatch of another bus);
  they are accepted and drained too (`in_own_work_during_drain` in `begin_dispatch`).

