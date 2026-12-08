# panic-safety

Verifies that a panicking handler does not crash the bus or affect other
unrelated handlers.

## Run

```bash
cargo run -p panic-safety
```

## What it demonstrates

| Concept                  | Where                                                                                       |
|--------------------------|---------------------------------------------------------------------------------------------|
| Panic isolation          | `PanicHandler` (sync) panics — the bus catches it and `publish` returns `HandlerFailed`     |
| Bus continues operating  | After the panic, `SafeCounter` handles `Safe` events normally                               |
| Cross-event independence | `Boom` and `Safe` are separate event types; a failure in one does not affect the other |

## Expected output

```
publish reported: listener #1 ('PanicHandler') failed for panic_safety::Boom after 1 attempt(s): handler panicked: handler exploded!
safe handler invoked
bus survived the panic, safe count = 1
```
