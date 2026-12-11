//! Wildcard listeners and `publish_arc`.
//!
//! `bus.subscribe_all(h)` registers one listener for every event type; it receives an `AnyEvent` that can be
//! inspected (`name`, `is::<E>`, `downcast_ref::<E>`). It runs in the same `order` walk as typed listeners.
//!
//! Event types are matched exactly, so publishing an `Arc<X>` with `publish` is rejected (`UnsupportedEventType`):
//! use `publish_arc` to publish an already shared `Arc<X>` to the `X` listeners without copying it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{AnyEvent, Conditional, EventBus, EventBusError, HandlerResult, SubscriptionPolicy};

// ── Events ──────────────────────────────────────────────────────────────

#[derive(Debug)]
struct OrderPlaced {
    id: u32,
}

#[derive(Debug)]
struct UserSignedUp;

#[derive(Debug)]
struct Report {
    rows: Vec<u64>,
}

// ── Main ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let bus = EventBus::builder().build().expect("valid config");
    let audited = Arc::new(AtomicUsize::new(0));

    // Sync wildcard: an audit trail of everything published. `order = -100` runs it before typed listeners.
    let counter = Arc::clone(&audited);
    bus.subscribe_with_policy::<AnyEvent, _, _>(
        move |event: &AnyEvent, _bus: &EventBus| -> HandlerResult {
            counter.fetch_add(1, Ordering::SeqCst);
            println!("audit: {}", event.name());
            Ok(())
        },
        SubscriptionPolicy::default().with_order(-100).with_name("audit"),
    )
    .expect("subscribe wildcard failed");

    // Async wildcard, filtered with a condition: only orders.
    bus.subscribe_all(Conditional::new(
        |event: AnyEvent, _bus: EventBus| async move {
            let order = event.downcast_ref::<OrderPlaced>().expect("condition admits only orders");
            println!("order mirror: order {}", order.id);
            Ok(())
        },
        |event: &AnyEvent| event.is::<OrderPlaced>(),
    ))
    .expect("subscribe_all failed");

    // A typed listener for `Report`.
    bus.subscribe(|report: &Report, _bus: &EventBus| -> HandlerResult {
        println!("report listener: {} rows", report.rows.len());
        Ok(())
    })
    .expect("subscribe failed");

    bus.publish(OrderPlaced { id: 7 }).await.expect("publish failed");
    bus.publish(UserSignedUp).await.expect("publish failed");

    // An `Arc<Report>` that is shared elsewhere: publish it without copying.
    let report = Arc::new(Report { rows: vec![1, 2, 3] });
    bus.publish_arc(Arc::clone(&report)).await.expect("publish_arc failed");

    // `publish(Arc<Report>)` would be a different event type that no `Report` listener sees: it is rejected.
    match bus.publish(Arc::clone(&report)).await {
        Err(EventBusError::UnsupportedEventType { type_name, .. }) => println!("publish(Arc<Report>) rejected: wrapper type {type_name}"),
        other => panic!("expected UnsupportedEventType, got {other:?}"),
    }

    // Wildcards are listed once, in `wildcard_subscriptions`.
    let stats = bus.stats();
    let names: Vec<_> = stats.wildcard_subscriptions.iter().map(|info| info.name).collect();
    println!("wildcard listeners: {names:?}");

    bus.shutdown().await.expect("shutdown failed");
    assert_eq!(audited.load(Ordering::SeqCst), 3);
    println!("audited {} events", audited.load(Ordering::SeqCst));
}
