//! Event streams: `bus.stream::<E>()` yields every later `E`; `bus.next::<E>()` waits for one.
//!
//! A stream is registered when it is created, sees events after middleware and before every listener,
//! and never slows publishers down: it buffers up to its capacity and, when full, drops the oldest
//! unread events, reported as `Err(Lagged { missed })`. It ends after `shutdown`.

use std::time::Duration;

use futures_util::StreamExt;
use jaeb::EventBus;

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Debug)]
struct PriceChanged {
    symbol: &'static str,
    price: u32,
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");

    // 1. A consumer task reading a stream while the publisher runs.
    let mut prices = bus.stream::<PriceChanged>();
    let consumer = tokio::spawn(async move {
        let mut seen = 0;
        // `None` once the bus is shut down and the buffered events are read.
        while let Some(item) = prices.next().await {
            match item {
                Ok(event) => {
                    println!("stream: {} = {}", event.symbol, event.price);
                    seen += 1;
                }
                Err(lagged) => println!("stream: {lagged}"),
            }
        }
        seen
    });

    // 2. A slow reader with a tiny buffer falls behind: the oldest unread events are dropped.
    let mut slow = bus.stream_with_capacity::<PriceChanged>(2);

    for price in [100, 101, 102, 103, 104] {
        bus.publish(PriceChanged { symbol: "ACME", price }).await.expect("publish failed");
    }

    // Capacity 2, five events: three were dropped, so the first item is `Err(Lagged { missed: 3 })`.
    let first = slow.next().await.expect("stream open");
    println!("slow stream first item: {first:?}");
    assert_eq!(first.expect_err("lagged").missed, 3);
    let kept: Vec<u32> = [slow.next().await, slow.next().await]
        .into_iter()
        .map(|item| item.expect("stream open").expect("event").price)
        .collect();
    println!("slow stream kept the newest: {kept:?}");
    assert_eq!(kept, [103, 104]);
    drop(slow); // dropping a stream unregisters it

    // 3. `next` waits for exactly one event; registered at the call, so publishing first cannot miss it.
    let next = bus.next::<PriceChanged>();
    bus.publish(PriceChanged { symbol: "INIT", price: 1 }).await.expect("publish failed");
    let event = tokio::time::timeout(Duration::from_secs(1), next)
        .await
        .expect("no PriceChanged within 1 s")
        .expect("bus stopped");
    println!("next: {} = {}", event.symbol, event.price);

    // Shutdown ends every stream: the consumer task finishes.
    bus.shutdown().await.expect("shutdown failed");
    let seen = consumer.await.expect("consumer task panicked");
    println!("consumer saw {seen} events");
    assert_eq!(seen, 6);
}
