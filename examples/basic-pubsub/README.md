# basic-pubsub

The simplest jaeb example: one event, an async `EventHandler`, two `SyncEventHandler`s ordered with
`SubscriptionPolicy::order` (lower runs first), a sync and an async closure, one publish.
A good starting point for understanding the core API.

## Run

```bash
cargo run -p basic-pubsub
```

## What it demonstrates

| Concept                                        | Where                                                         |
|------------------------------------------------|---------------------------------------------------------------|
| `EventBus::builder().build()`                  | Creates a bus with default runtime settings                   |
| `bus.subscribe`                                | Registers an `EventHandler` implementation or a closure       |
| `bus.subscribe_with_policy` + `with_order`     | Registers `SyncEventHandler`s with an explicit order          |
| Sync closure `\|e: &E, bus: &EventBus\|`         | Receives `&E`, runs inline                                    |
| Async closure `\|e: E, bus: EventBus\| async move` | Receives `E` by value (a clone, so the event is `Clone`)     |
| `bus.publish`                                  | Runs sync listeners inline; async ones are spawned            |
| `bus.shutdown`                                 | Waits for in-flight async listeners and stops the bus         |
