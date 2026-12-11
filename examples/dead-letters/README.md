# dead-letters

Demonstrates the full dead-letter pipeline: an async handler that always fails exhausts
its retries and the event is routed to sync and async `DeadLetter` listeners.

## Run

```bash
cargo run -p dead-letters
```

## What it demonstrates

| Concept                  | Where                                                                                            |
|--------------------------|--------------------------------------------------------------------------------------------------|
| `dead_letter` (default on) | Async listener failures become dead letters; `SubscriptionPolicy::default()` has it on           |
| `subscribe_dead_letters` | Registers a sync (`DeadLetterSink`) or async (`AlertOnDeadLetter`, closure) listener; forces `dead_letter=false` |
| Async dead-letter listeners | Awaited in the failing listener's task, in `order`; `shutdown` waits for them                 |
| `DeadLetter` fields      | `event` (`AnyEvent`), `handler_name`, `subscription_id`, `attempts`, `error`, `permanent` |
| Payload downcast         | `dl.event.downcast_ref::<Payment>()` recovers the original event (`dl.event.name()` its type name) |
| Fixed retry strategy     | 2 retries at 50 ms intervals before terminal failure                                             |

## Flow

```
publish(Payment { id: 99 })
  → OnPayment: fails (attempt 1)
  → OnPayment: fails (attempt 2 — retry)
  → OnPayment: fails (attempt 3 — retry)
  → dead letter emitted
  → DeadLetterSink (sync): prints original payload
  → AlertOnDeadLetter (async): awaited, then the closure listener
```

## Expected output

```
dead letter: event=dead_letters::Payment, handler=Some("payment-handler"), attempts=3, permanent=false, error=gateway unavailable for payment 99
  original payload: Payment { id: 99 }
alert sent for failed dead_letters::Payment (listener #1)
closure saw dead letter after 3 attempts
done
```
