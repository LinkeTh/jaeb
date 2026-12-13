# CLAUDE.md

Guidance for coding agents working in this repository.

## Task Tracking (jdi)

Tasks for this repository are tracked with jdi via `jdi-cli` (project `jaeb`); use the `jdi` skill.

- Check `jdi-cli task list` for open work; `jdi-cli task show <id>` before starting, `jdi-cli task start <id>` when you begin.
- Finish with `jdi-cli task review <id> -c "..."` (default for code changes the user hasn't accepted), `done -c` or `defer -c`.
  The comment says what changed, how it was verified, and what is still open.
- Work found outside the current task is recorded with `jdi-cli task add "<title>" -d "<details>"`, not done on the side.
- Exit code 3 means the jdi service is not running: tell the user, do not start it yourself.

## Memory (oosoom)

Project knowledge lives in oosoom under `projects/jaeb/` (start at `projects/jaeb/index`). Use the `oosoom-memory` skill.

- **Before** non-trivial work: `oosoom grep -i -l '<topic>' 'projects/jaeb'` and read what's relevant. Trust the code over the wiki when they disagree, and fix the wiki.
- **After** a task, distill what you learned that is still true next month into the matching doc (architecture, api, modules/*, data-model, security, dev, decisions, gotchas):
  - Record: design decisions and their reasons, new or changed APIs, invariants, non-obvious behaviour, pitfalls you hit, commands that work.
  - Don't record: git refs, task or PR status, metrics, timestamps, line numbers, debugging transcripts, guesses, secrets of any kind.
- Update existing docs (`cat`, then `edit`/`append --if-rev N`) rather than creating new ones. Remove or correct facts your change made false.
- Keep entries short and factual, and cite file paths and symbols, not line numbers.
- If `oosoom` exits with 3, the service is down: mention it and carry on without memory, don't start it.
- `design/*.md` stays the source of truth for invariants and contracts; the wiki summarizes and cross-links them.

## Mission

- Maintain and evolve `jaeb`, an in-process snapshot-driven event bus for Tokio.
- Preserve correctness for dispatch, retry/dead-letter behavior, and shutdown guarantees.
- Keep public APIs and docs coherent across workspace crates.

## Workspace Overview

- Root crate: `jaeb` (library, integration tests)
- Plugin crate: `summer-jaeb` (summer-rs integration)
- Proc-macro crate: `jaeb-macros` (`#[handler]`, `#[dead_letter_handler]`; deprecated, removed before 1.0)
- Proc-macro crate: `summer-jaeb-macros` (`#[event_listener]`)
- Persistence crate: `jaeb-persistence` (DB-only `DbTransaction` trait + per-DB impls behind features, e.g. `sqlx`;
  see `design/architecture.md` "Persistence")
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

## Design Docs (read before changing the area)

- `design/architecture.md` - runtime model and invariants (do not break): bus model, dispatch, middleware, observers,
  transactional events and persistence, failure handling and dead letters, shutdown.
- `design/macros-and-plugin.md` - `summer-jaeb` plugin contracts and the `#[handler]` / `#[dead_letter_handler]` /
  `#[event_listener]` macro contracts.

Keep these in sync when a change alters semantics.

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
- `design/` docs updated when architecture or contracts changed.
- jdi task moved to review/done with a comment.
- Clippy passes with `-D warnings`.
- Relevant tests pass (feature/workspace scope based on change).
- Public docs updated when semantics or API changed.
- `CHANGELOG.md` updated when introducing user-visible behavior changes.
- CHANGELOG `[Unreleased]` + MIGRATION.md updated for breaking changes.
- `cargo doc --workspace --no-deps --all-features`
- Public API snapshots (`public-api.txt`, `public-api-summer-jaeb.txt`) regenerated and their diff reviewed when the API changed.
- Version bumps: ask which level. Then bump every crate changed since its last release (check `summer-jaeb-macros` and
  `jaeb-macro-support` too), along with the internal dependency requirements on it.
