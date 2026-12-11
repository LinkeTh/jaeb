use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{ConfigError, EventBus, EventBusError, SubscriptionPolicy, WhenFull};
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
    subscribe_blocking(
        &bus,
        SubscriptionPolicy::default().with_max_concurrent(2).with_when_full(WhenFull::Drop),
        &calls,
        &release,
    );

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
    subscribe_blocking(
        &bus,
        SubscriptionPolicy::default().with_max_concurrent(1).with_when_full(WhenFull::Drop),
        &limited,
        &release,
    );
    subscribe_blocking(&bus, SubscriptionPolicy::default(), &unlimited, &release);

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
        .subscribe_with_policy(
            |_: Job, _: EventBus| async { Ok(()) },
            SubscriptionPolicy::default().with_max_concurrent(0),
        )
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
}

#[tokio::test]
async fn stats_report_limit_for_async_only() {
    let bus = EventBus::builder().build().expect("build bus");
    let policy = SubscriptionPolicy::default().with_max_concurrent(3);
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

#[tokio::test]
async fn waiting_listener_runs_one_at_a_time_in_publish_order() {
    let bus = EventBus::builder().build().expect("build bus");
    let (seen, active) = (Arc::new(std::sync::Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let (seen_in, active_in) = (Arc::clone(&seen), Arc::clone(&active));
    bus.subscribe_with_policy(
        move |n: usize, _: EventBus| {
            let (seen, active) = (Arc::clone(&seen_in), Arc::clone(&active_in));
            async move {
                assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0, "invocations overlap");
                tokio::time::sleep(Duration::from_millis(1)).await;
                seen.lock().expect("lock").push(n);
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        },
        SubscriptionPolicy::default().with_max_concurrent(1).with_name("serial"),
    )
    .expect("subscribe");

    for n in 0..20usize {
        bus.publish(n).await.expect("publish waits for the slot instead of dropping");
    }
    bus.shutdown().await.expect("shutdown");
    assert_eq!(*seen.lock().expect("lock"), (0..20).collect::<Vec<_>>());
}

#[tokio::test]
async fn permit_timeout_applies_to_listener_slot_wait() {
    let bus = EventBus::builder()
        .publish_permit_timeout(Duration::from_millis(50))
        .build()
        .expect("build bus");
    let (calls, release) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    subscribe_blocking(&bus, SubscriptionPolicy::default().with_max_concurrent(1), &calls, &release);

    bus.publish(Job).await.expect("first publish takes the only slot");
    let err = tokio::time::timeout(Duration::from_secs(5), bus.publish(Job))
        .await
        .expect("publish gives up")
        .expect_err("slot wait times out");
    assert!(
        matches!(err, EventBusError::PermitTimeout { timeout, .. } if timeout == Duration::from_millis(50)),
        "{err:?}"
    );
    release.notify_one();
    bus.shutdown().await.expect("shutdown");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct Countdown(usize);

#[tokio::test]
async fn nested_publish_to_full_listener_does_not_deadlock() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    bus.subscribe_with_policy(
        move |Countdown(n): Countdown, bus: EventBus| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if n > 0 {
                    // This listener holds its only slot: the slot wait must move into the spawned task.
                    bus.publish(Countdown(n - 1)).await?;
                }
                Ok(())
            }
        },
        SubscriptionPolicy::default().with_max_concurrent(1),
    )
    .expect("subscribe");

    bus.publish(Countdown(3)).await.expect("publish");
    tokio::time::timeout(Duration::from_secs(5), async {
        while calls.load(Ordering::SeqCst) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("every nested publish runs");
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stats_report_when_full_for_async_only() {
    let bus = EventBus::builder().build().expect("build bus");
    let policy = SubscriptionPolicy::default().with_max_concurrent(3).with_when_full(WhenFull::Drop);
    bus.subscribe_with_policy(|_: Job, _: EventBus| async { Ok(()) }, policy).expect("async");
    bus.subscribe_with_policy(|_: &Job, _: &EventBus| -> jaeb::HandlerResult { Ok(()) }, policy)
        .expect("sync");

    let stats = bus.stats();
    let modes: Vec<_> = stats.listeners_for::<Job>().iter().map(|h| h.policy.when_full).collect();
    assert_eq!(modes, vec![WhenFull::Drop, WhenFull::Wait]);
}
