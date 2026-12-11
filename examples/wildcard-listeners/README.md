# wildcard-listeners

Listen to every event type with `bus.subscribe_all` (`AnyEvent`), and publish an already shared `Arc<E>`
with `bus.publish_arc`.

## Run

```bash
cargo run -p wildcard-listeners
```

## What it demonstrates

| Concept                                   | Where                                                                            |
|-------------------------------------------|----------------------------------------------------------------------------------|
| `subscribe_with_policy::<AnyEvent, ..>`   | A sync audit listener for every event, `order = -100`, named `"audit"`           |
| `AnyEvent::name()` / `is::<E>()` / `downcast_ref::<E>()` | Inspecting the type-erased event                                  |
| Async wildcard closure + `Conditional`    | `\|event: AnyEvent, bus: EventBus\| async move { .. }`, only for `OrderPlaced`     |
| `bus.publish_arc(arc)`                    | Publishes a shared `Arc<Report>` to the `Report` listeners without copying       |
| `EventBusError::UnsupportedEventType`     | `publish(Arc<Report>)` is rejected: `Arc<Report>` would be its own event type    |
| `stats().wildcard_subscriptions`          | Wildcards are listed once, not per event type                                    |

## Expected output

```
audit: wildcard_listeners::OrderPlaced
audit: wildcard_listeners::UserSignedUp
audit: wildcard_listeners::Report
report listener: 3 rows
publish(Arc<Report>) rejected: wrapper type alloc::sync::Arc<wildcard_listeners::Report>
wildcard listeners: [Some("audit"), None]
order mirror: order 7
audited 3 events
```

`order mirror` is an async listener, so its line may appear earlier.
