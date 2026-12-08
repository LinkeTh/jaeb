//! The `*_fn` helpers let closures be written without parameter type annotations.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jaeb::{EventBus, EventBusError, MiddlewareDecision, async_handler_fn, sync_handler_fn, sync_middleware_fn, typed_sync_middleware_fn};

#[derive(Clone)]
struct Order {
    amount: u64,
}

#[derive(Clone)]
struct Shipped;

#[tokio::test]
async fn unannotated_middleware_closures_on_the_bus() {
    let bus = EventBus::builder().build().expect("build");
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let _ = bus
        .add_sync_middleware(sync_middleware_fn(move |_name, _event| {
            counter.fetch_add(1, Ordering::SeqCst);
            MiddlewareDecision::Continue
        }))
        .expect("global middleware");
    let _ = bus
        .add_typed_sync_middleware(typed_sync_middleware_fn::<Order, _>(|_name, order| {
            if order.amount > 0 {
                MiddlewareDecision::Continue
            } else {
                MiddlewareDecision::Reject("empty order".into())
            }
        }))
        .expect("typed middleware");

    bus.publish(Order { amount: 5 }).await.expect("accepted");
    let err = bus.publish(Order { amount: 0 }).await.expect_err("rejected");
    assert!(matches!(err, EventBusError::MiddlewareRejected { .. }), "got {err:?}");
    assert_eq!(seen.load(Ordering::SeqCst), 2, "global middleware saw both publishes");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn unannotated_closures_on_the_builder() {
    let handled = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&handled);
    let bus = EventBus::builder()
        .sync_middleware(sync_middleware_fn(|_name, _event| MiddlewareDecision::Continue))
        .typed_sync_middleware::<Order, _>(typed_sync_middleware_fn::<Order, _>(|_name, order| {
            if order.amount > 0 {
                MiddlewareDecision::Continue
            } else {
                MiddlewareDecision::Reject("empty order".into())
            }
        }))
        .build()
        .expect("build");
    let _ = bus
        .subscribe(sync_handler_fn::<Order, _>(move |order, _bus| {
            counter.fetch_add(order.amount as usize, Ordering::SeqCst);
            Ok(())
        }))
        .expect("subscribe");

    bus.publish(Order { amount: 3 }).await.expect("publish");
    bus.publish(Order { amount: 0 }).await.expect_err("builder typed middleware rejects");
    assert_eq!(handled.load(Ordering::SeqCst), 3);
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn unannotated_async_handler_publishes_follow_up() {
    let bus = EventBus::builder().build().expect("build");
    let shipped = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&shipped);
    let _ = bus
        .subscribe(sync_handler_fn::<Shipped, _>(move |_shipped, _bus| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
        .expect("subscribe shipped");
    let _ = bus
        .subscribe(async_handler_fn::<Order, _, _>(|_order, bus| async move {
            bus.publish(Shipped).await?;
            Ok(())
        }))
        .expect("subscribe order");

    bus.publish(Order { amount: 1 }).await.expect("publish");
    tokio::time::timeout(std::time::Duration::from_secs(5), bus.wait_idle())
        .await
        .expect("idle");
    assert_eq!(shipped.load(Ordering::SeqCst), 1);
    bus.shutdown().await.expect("shutdown");
}
