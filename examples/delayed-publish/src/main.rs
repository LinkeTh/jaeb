//! Delayed publishing: `publish_after` schedules an event, `cancel` withdraws it, and
//! `shutdown` cancels whatever is still pending.
//!
//! Scheduled events live in memory only (not durable). When their time comes they are dispatched like
//! `publish_detached`: the caller sees no result, failures are logged as `publish_after.failed`.

use std::time::Duration;

use jaeb::{EventBus, HandlerResult};
use tokio::time::Instant;

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Debug)]
struct PaymentReminder {
    order_id: u32,
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");
    let start = Instant::now();

    bus.subscribe(move |event: &PaymentReminder, _bus: &EventBus| -> HandlerResult {
        println!("[{:>4} ms] reminder for order {}", start.elapsed().as_millis(), event.order_id);
        Ok(())
    })
    .expect("subscribe failed");

    // Delivered after 100 ms. The calls are sync, so they also work inside sync listeners.
    let _first = bus
        .publish_after(Duration::from_millis(100), PaymentReminder { order_id: 1 })
        .expect("schedule failed");
    // At an absolute instant: convert it to a delay.
    let at = Instant::now() + Duration::from_millis(200);
    let _second = bus
        .publish_after(at.saturating_duration_since(Instant::now()), PaymentReminder { order_id: 2 })
        .expect("schedule failed");

    // Cancelled before it fires: the payment arrived in time. Dropping the handle would NOT cancel it.
    let paid = bus
        .publish_after(Duration::from_millis(150), PaymentReminder { order_id: 3 })
        .expect("schedule failed");

    // Far in the future: shutdown cancels it (one WARN `publish_after.cancelled` log with the count).
    let _late = bus
        .publish_after(Duration::from_secs(3600), PaymentReminder { order_id: 4 })
        .expect("schedule failed");

    println!("pending scheduled publishes: {}", bus.stats().scheduled_pending); // 4

    assert!(paid.cancel(), "still pending, so cancel succeeds");
    println!("order 3 paid: reminder cancelled");

    // Scheduled events are not in-flight work: `wait_idle` and `shutdown` do not wait for them,
    // so give the first two time to fire.
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("pending after 300 ms: {}", bus.stats().scheduled_pending); // 1 (order 4)

    bus.shutdown().await.expect("shutdown failed");
    // Once shutdown has started, a pending event is never delivered.
    println!("shutdown done: order 4's reminder is never delivered");

    // A stopped bus rejects new schedules.
    let err = bus
        .publish_after(Duration::from_millis(10), PaymentReminder { order_id: 5 })
        .expect_err("bus is stopped");
    println!("publish_after after shutdown: {err}");
}
