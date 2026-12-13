# Macro and Plugin Contracts

Guarantees of `summer-jaeb`, `jaeb-macros` and `summer-jaeb-macros`.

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
- The `testing` feature only forwards `jaeb/testing` (`EventBus::record()`), so users who depend on jaeb through summer-jaeb can find it.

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
- Dead-letter listeners (`DeadLetter`) may be sync or async; they register through `subscribe_with_policy::<DeadLetter, ..>` like
  every listener (the bus forces their `dead_letter` off).
- Policy attributes match `#[handler]`: `retries`, `retry_strategy`, `retry_base_ms`, `retry_max_ms`, `retry_if`, `condition`, `name`, `order`, `dead_letter`, `timeout_ms`, `max_concurrent`, `when_full`.
- Dead-letter listeners accept only `name`, `order` and `condition`; failure policy attrs are rejected.
- `dead_letter`, `timeout_ms`, `max_concurrent` and `when_full` are rejected on sync (non-DeadLetter) listeners.
- Generated code must use absolute paths (`::jaeb`, `::summer`, `::summer_jaeb`) to avoid import fragility. Generated locals and method parameters use `__jaeb_*` names (`__jaeb_bus`, `__jaeb_deps`, `__jaeb_handler`, `__jaeb_app`)
  so spliced user paths such as `retry_if` cannot resolve to them.

