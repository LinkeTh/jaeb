//! `publish_permit_timeout`: a publish that cannot get a `max_concurrent_async` permit in time fails with
//! `PermitTimeout` instead of hanging.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{EventBus, EventBusError, HandlerResult};
use tokio::sync::{Mutex, Notify, oneshot};

#[derive(Clone)]
struct Job;

#[derive(Clone)]
struct FollowUp;

/// The deadlock the timeout exists for: the only permit is held by a handler awaiting a spawned task that
/// publishes to the same bus. With the timeout, the spawned publish fails and the handler can finish.
#[tokio::test]
async fn spawned_publish_from_handler_times_out_instead_of_deadlocking() {
    let bus = EventBus::builder()
        .max_concurrent_async(1)
        .publish_permit_timeout(Duration::from_millis(50))
        .build()
        .expect("build bus");
    bus.subscribe(|_: FollowUp, _: EventBus| async { Ok(()) }).expect("subscribe follow-up");
    let (tx, rx) = oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    bus.subscribe(move |_: Job, bus: EventBus| {
        let tx = Arc::clone(&tx);
        async move {
            // Not a direct publish: the spawned task does not know it runs on behalf of this handler.
            let result = tokio::spawn(async move { bus.publish(FollowUp).await }).await.expect("join");
            if let Some(tx) = tx.lock().await.take() {
                tx.send(result).ok();
            }
            Ok(())
        }
    })
    .expect("subscribe job");

    bus.publish(Job).await.expect("publish job");
    let result = tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("no deadlock")
        .expect("handler reported");
    assert!(
        matches!(result, Err(EventBusError::PermitTimeout { event_name, timeout, .. })
            if event_name.ends_with("FollowUp") && timeout == Duration::from_millis(50)),
        "got {result:?}"
    );
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn zero_timeout_fails_at_once_and_skips_later_listeners() {
    let bus = EventBus::builder()
        .max_concurrent_async(1)
        .publish_permit_timeout(Duration::ZERO)
        .build()
        .expect("build bus");
    let release = Arc::new(Notify::new());
    let gate = Arc::clone(&release);
    let later = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&later);
    bus.subscribe(move |_: Job, _: EventBus| {
        let gate = Arc::clone(&gate);
        async move {
            gate.notified().await;
            Ok(())
        }
    })
    .expect("subscribe blocker");
    bus.subscribe(move |_: &Job, _: &EventBus| -> HandlerResult {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("subscribe later sync listener");

    bus.publish(Job).await.expect("first publish takes the only permit");
    assert_eq!(later.load(Ordering::SeqCst), 1);
    let err = bus.publish(Job).await.expect_err("no permit free");
    assert!(matches!(err, EventBusError::PermitTimeout { .. }), "got {err:?}");
    assert_eq!(later.load(Ordering::SeqCst), 1, "the later listener was skipped");

    release.notify_one();
    bus.wait_idle().await;
    bus.publish(Job).await.expect("permit free again");
    release.notify_one();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn free_permit_is_not_affected_by_timeout() {
    let bus = EventBus::builder()
        .max_concurrent_async(2)
        .publish_permit_timeout(Duration::ZERO)
        .build()
        .expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    bus.subscribe(move |_: Job, _: EventBus| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    })
    .expect("subscribe");
    for _ in 0..10 {
        bus.publish(Job).await.expect("publish");
        bus.wait_idle().await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 10);
}
