//! `EventBus::wait_idle` waits for async listeners and their follow-up publishes.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, HandlerResult};

#[derive(Clone)]
struct First;

#[derive(Clone)]
struct Second;

#[tokio::test]
async fn wait_idle_returns_immediately_on_idle_bus() {
    let bus = EventBus::builder().build().expect("build bus");
    tokio::time::timeout(Duration::from_secs(1), bus.wait_idle()).await.expect("idle bus");
}

#[tokio::test]
async fn wait_idle_waits_for_async_follow_ups() {
    let bus = EventBus::builder().build().expect("build bus");
    let done = Arc::new(AtomicUsize::new(0));

    let _ = bus
        .subscribe::<First, _, _>(|_: First, bus: EventBus| async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            bus.publish(Second).await?;
            HandlerResult::Ok(())
        })
        .expect("subscribe first");
    let d = Arc::clone(&done);
    let _ = bus
        .subscribe::<Second, _, _>(move |_: Second, _: EventBus| {
            let d = Arc::clone(&d);
            async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                d.fetch_add(1, Ordering::SeqCst);
                HandlerResult::Ok(())
            }
        })
        .expect("subscribe second");

    bus.publish(First).await.expect("publish");
    assert_eq!(done.load(Ordering::SeqCst), 0, "publish returns before async work");
    tokio::time::timeout(Duration::from_secs(2), bus.wait_idle()).await.expect("bus settles");
    assert_eq!(done.load(Ordering::SeqCst), 1, "follow-up listener finished");

    // The bus stays usable: wait_idle does not shut it down.
    bus.publish(First).await.expect("publish again");
    tokio::time::timeout(Duration::from_secs(2), bus.wait_idle())
        .await
        .expect("bus settles again");
    assert_eq!(done.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn wait_idle_inside_own_async_listener_returns_immediately() {
    let bus = EventBus::builder().build().expect("build bus");
    let done = Arc::new(AtomicUsize::new(0));
    let d = Arc::clone(&done);
    let _ = bus
        .subscribe::<First, _, _>(move |_: First, bus: EventBus| {
            let d = Arc::clone(&d);
            async move {
                bus.wait_idle().await; // would wait for its own task without the in-own-work check
                d.fetch_add(1, Ordering::SeqCst);
                HandlerResult::Ok(())
            }
        })
        .expect("subscribe");

    bus.publish(First).await.expect("publish");
    tokio::time::timeout(Duration::from_secs(2), bus.wait_idle())
        .await
        .expect("no self-deadlock");
    assert_eq!(done.load(Ordering::SeqCst), 1);
}
