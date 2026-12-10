use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{ConfigError, EventBus, EventBusError, SubscriptionPolicy};
use tokio::sync::Notify;

#[derive(Clone)]
struct Job;

/// Subscribe an async listener that counts invocations and blocks until `release` is notified.
fn subscribe_blocking(bus: &EventBus, policy: SubscriptionPolicy, calls: &Arc<AtomicUsize>, release: &Arc<Notify>) {
    let (calls, release) = (Arc::clone(calls), Arc::clone(release));
    bus.subscribe_with_policy(
        move |_: Job, _: EventBus| {
            let (calls, release) = (Arc::clone(&calls), Arc::clone(&release));
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                release.notified().await;
                Ok(())
            }
        },
        policy,
    )
    .expect("subscribe");
}

#[tokio::test]
async fn full_listener_drops_events_without_waiting() {
    let bus = EventBus::builder().build().expect("build bus");
    let (calls, release) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    subscribe_blocking(&bus, bus.default_policy().with_max_concurrent(2), &calls, &release);

    for _ in 0..5 {
        // Never waits: a full listener drops instead of applying backpressure.
        tokio::time::timeout(Duration::from_secs(1), bus.publish(Job))
            .await
            .expect("publish must not wait")
            .expect("a drop is not an error");
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while calls.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("two invocations start");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "events beyond the limit are dropped");

    // Freeing a slot accepts events again.
    release.notify_waiters();
    bus.wait_idle().await;
    bus.publish(Job).await.expect("publish");
    release.notify_one();
    bus.shutdown().await.expect("shutdown");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn limit_is_per_listener() {
    let bus = EventBus::builder().build().expect("build bus");
    let release = Arc::new(Notify::new());
    let (limited, unlimited) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    subscribe_blocking(&bus, bus.default_policy().with_max_concurrent(1), &limited, &release);
    subscribe_blocking(&bus, bus.default_policy(), &unlimited, &release);

    for _ in 0..3 {
        bus.publish(Job).await.expect("publish");
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while unlimited.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("unlimited listener gets every event");
    assert_eq!(limited.load(Ordering::SeqCst), 1);

    release.notify_waiters();
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn zero_max_concurrent_is_rejected() {
    let bus = EventBus::builder().build().expect("build bus");
    let err = bus
        .subscribe_with_policy(|_: Job, _: EventBus| async { Ok(()) }, bus.default_policy().with_max_concurrent(0))
        .expect_err("zero limit");
    assert!(
        matches!(
            err,
            EventBusError::InvalidConfig {
                error: ConfigError::ZeroConcurrency,
                ..
            }
        ),
        "{err:?}"
    );

    let err = EventBus::builder()
        .default_subscription_policy(SubscriptionPolicy::default().with_max_concurrent(0))
        .build()
        .expect_err("zero default limit");
    assert!(
        matches!(
            err,
            EventBusError::InvalidConfig {
                error: ConfigError::ZeroConcurrency,
                ..
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn stats_report_limit_for_async_only() {
    let bus = EventBus::builder().build().expect("build bus");
    let policy = bus.default_policy().with_max_concurrent(3);
    bus.subscribe_with_policy(|_: Job, _: EventBus| async { Ok(()) }, policy).expect("async");
    bus.subscribe_with_policy(|_: &Job, _: &EventBus| -> jaeb::HandlerResult { Ok(()) }, policy)
        .expect("sync");

    let stats = bus.stats();
    let limits: Vec<_> = stats
        .listeners_for::<Job>()
        .iter()
        .map(|h| (h.is_async, h.policy.max_concurrent))
        .collect();
    assert_eq!(limits, vec![(true, Some(3)), (false, None)]);
}
