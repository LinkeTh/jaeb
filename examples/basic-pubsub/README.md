# basic-pubsub

The simplest jaeb example: one event, one async `EventHandler` and two `SyncEventHandler`s
ordered with `SubscriptionPolicy::order` (lower runs first), one publish.
A good starting point for understanding the core API.

## Run

```bash
cargo run -p basic-pubsub
```

## What it demonstrates

| Concept                                              | Where                                                      |
|------------------------------------------------------|------------------------------------------------------------|
| `EventBus::builder().build()`       | Creates a bus with default runtime settings                |
| `bus.subscribe`                                      | Registers an `EventHandler` implementation                 |
| `bus.subscribe_with_policy` + `with_order`           | Registers `SyncEventHandler`s with an explicit order       |
| `bus.publish`                                        | Runs sync listeners inline; async ones are spawned         |
| `bus.shutdown`                                       | Waits for in-flight async listeners and stops the bus      |
