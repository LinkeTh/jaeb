# event-streams

Consume events as a `futures_util::Stream` with `bus.stream::<E>()`, see how a slow reader lags, and wait for a
single event with `bus.next::<E>()`.

## Run

```bash
cargo run -p event-streams
```

## What it demonstrates

| Concept                         | Where                                                                              |
|---------------------------------|------------------------------------------------------------------------------------|
| `bus.stream::<E>()`             | A consumer task reads every `PriceChanged` published after the stream was created  |
| `bus.stream_with_capacity(n)`   | A reader with a 2-event buffer; publishers never wait for it                       |
| `Err(Lagged { missed })`        | The full buffer dropped the 3 oldest unread events; the newest two are still there |
| `bus.next::<E>()`               | One event, registered at the call (before the publish), wrapped in a timeout       |
| Stream end                      | `shutdown` ends every stream after its buffered events (`None`)                    |

## Expected output

```
stream: ACME = 100
...
slow stream first item: Err(Lagged { missed: 3 })
slow stream kept the newest: [103, 104]
next: INIT = 1
stream: INIT = 1
consumer saw 6 events
```

The consumer task's lines interleave with the others.
