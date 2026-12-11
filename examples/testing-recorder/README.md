# testing-recorder

Assert on published events in tests with `bus.record::<E>()` (the `testing` feature, enabled as a
dev-dependency only so production builds do not carry it).

## Run

```bash
cargo test -p testing-recorder
```

## What it demonstrates

| Concept                            | Where                                                                         |
|------------------------------------|-------------------------------------------------------------------------------|
| `testing` feature as dev-dependency | `Cargo.toml`: `[dev-dependencies] jaeb = { .., features = ["testing"] }`     |
| Shared wiring                      | `wiring()` returns the app's `EventBusBuilder` (middleware included)          |
| `bus.record::<E>()`                | Registered before the publish; records every later `E` that passes middleware |
| `Recorder::wait_for(n, timeout)`   | Waits for the `InvoiceIssued` follow-up published by an async listener        |
| `last()`, `len()`, `is_empty()`    | Read the recording, also after `shutdown`                                     |
| Middleware rejections              | A rejected `OrderPlaced` is never recorded                                    |
