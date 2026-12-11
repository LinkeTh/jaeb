//! `NonRetryable` errors and `SubscriptionPolicy::retry_if` stop retries early.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jaeb::{DeadLetter, EventBus, EventBusError, HandlerResult, SubscriptionPolicy, non_retryable};

#[derive(Clone, Debug)]
struct Job;

#[derive(Debug)]
struct Declined;

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("payment declined")
    }
}

impl std::error::Error for Declined {}

fn only_io_errors(err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    err.downcast_ref::<std::io::Error>().is_some()
}

fn retries(n: usize) -> SubscriptionPolicy {
    SubscriptionPolicy::default().with_max_retries(n)
}

#[tokio::test]
async fn sync_non_retryable_fails_after_one_attempt_with_inner_error() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let _ = bus
        .subscribe_with_policy::<Job, _, _>(
            move |_: &Job, _: &EventBus| -> HandlerResult {
                c.fetch_add(1, Ordering::SeqCst);
                Err(non_retryable(Declined))
            },
            retries(3),
        )
        .expect("subscribe");

    let err = bus.publish(Job).await.expect_err("sync failure propagates");
    match err {
        EventBusError::HandlerFailed(failure) => {
            assert_eq!(failure.attempts, 1, "non-retryable error must not be retried");
            assert!(failure.permanent, "a non-retryable failure is permanent");
            let error = &failure.error;
            assert!(error.downcast_ref::<Declined>().is_some(), "marker is unwrapped, got {error}");
        }
        other => panic!("expected HandlerFailed, got {other:?}"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn async_non_retryable_dead_letters_after_one_attempt() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let _ = bus
        .subscribe_with_policy::<Job, _, _>(
            move |_: Job, _: EventBus| {
                let c = Arc::clone(&c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Err(non_retryable(Declined))
                }
            },
            retries(3),
        )
        .expect("subscribe");
    let dead = Arc::new(Mutex::new(Vec::new()));
    let d = Arc::clone(&dead);
    let _ = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _: &EventBus| -> HandlerResult {
            d.lock()
                .expect("lock dead letters")
                .push((dl.attempts, dl.error.downcast_ref::<Declined>().is_some()));
            Ok(())
        })
        .expect("subscribe dead letters");

    bus.publish(Job).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(*dead.lock().expect("lock dead letters"), vec![(1, true)]);
}

#[tokio::test]
async fn retry_if_false_stops_and_true_retries() {
    let bus = EventBus::builder().build().expect("build bus");
    let policy = SubscriptionPolicy::default()
        .with_max_retries(2)
        .with_retry_strategy(jaeb::RetryStrategy::Fixed(std::time::Duration::from_millis(1)))
        .with_retry_if(only_io_errors);

    let permanent = Arc::new(AtomicUsize::new(0));
    let p = Arc::clone(&permanent);
    let sub = bus
        .subscribe_with_policy::<Job, _, _>(
            move |_: &Job, _: &EventBus| -> HandlerResult {
                p.fetch_add(1, Ordering::SeqCst);
                Err(Declined.into())
            },
            policy,
        )
        .expect("subscribe");
    let _ = bus.publish(Job).await.expect_err("declined fails");
    assert_eq!(permanent.load(Ordering::SeqCst), 1, "predicate returned false: no retry");
    sub.unsubscribe().expect("unsubscribe");

    let transient = Arc::new(AtomicUsize::new(0));
    let t = Arc::clone(&transient);
    let _ = bus
        .subscribe_with_policy::<Job, _, _>(
            move |_: &Job, _: &EventBus| -> HandlerResult {
                t.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::other("timeout").into())
            },
            policy,
        )
        .expect("subscribe");
    let _ = bus.publish(Job).await.expect_err("io error fails after retries");
    assert_eq!(transient.load(Ordering::SeqCst), 3, "predicate returned true: 1 attempt + 2 retries");
}

#[test]
fn policies_compare_retry_if_by_function() {
    fn other(_: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
        true
    }
    let base = SubscriptionPolicy::default();
    assert_eq!(base.with_retry_if(only_io_errors), base.with_retry_if(only_io_errors));
    assert_ne!(base.with_retry_if(only_io_errors), base.with_retry_if(other));
    assert_ne!(base.with_retry_if(only_io_errors), base);
}

fn panicking_predicate(_: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    panic!("predicate bug")
}

#[tokio::test]
async fn panicking_retry_if_stops_retries_and_reports_failure() {
    let bus = EventBus::builder().build().expect("build bus");
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let _ = bus
        .subscribe_with_policy::<Job, _, _>(
            move |_: &Job, _: &EventBus| -> HandlerResult {
                c.fetch_add(1, Ordering::SeqCst);
                Err(Declined.into())
            },
            retries(3).with_retry_if(panicking_predicate),
        )
        .expect("subscribe");

    let err = bus.publish(Job).await.expect_err("failure is reported, not a panic");
    assert!(matches!(err, EventBusError::HandlerFailed(ref f) if f.attempts == 1), "got {err:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
