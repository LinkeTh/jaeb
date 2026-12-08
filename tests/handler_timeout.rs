use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jaeb::{DeadLetter, EventBus, HandlerResult, RetryStrategy, SubscriptionPolicy};
use tokio::sync::mpsc;

#[derive(Clone)]
struct Slow;

#[tokio::test]
async fn handler_timeout_cancels_slow_async_handler_and_emits_dead_letter() {
    let bus = EventBus::builder()
        .handler_timeout(Duration::from_millis(10))
        .build()
        .expect("valid config");

    let (tx, mut rx) = mpsc::unbounded_channel::<DeadLetter>();
    let _dl = bus
        .subscribe(move |dl: &DeadLetter, _bus: &EventBus| -> HandlerResult {
            tx.send(dl.clone()).expect("dead letter receiver alive");
            Ok(())
        })
        .expect("subscribe dead letters");

    let policy = SubscriptionPolicy::default()
        .with_max_retries(1)
        .with_retry_strategy(RetryStrategy::Fixed(Duration::ZERO));
    let _slow = bus
        .subscribe_with_policy(
            |_: Slow, _bus: EventBus| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(())
            },
            policy,
        )
        .expect("subscribe slow handler");

    bus.publish(Slow).await.expect("publish");

    let dead_letter = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for dead letter")
        .expect("dead letter channel closed");
    assert!(
        dead_letter.error.to_string().contains("timed out"),
        "unexpected error: {}",
        dead_letter.error
    );
    assert_eq!(dead_letter.attempts, 2, "one attempt plus one retry should both time out");

    bus.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn policy_timeout_overrides_bus_timeout() {
    let bus = EventBus::builder()
        .handler_timeout(Duration::from_secs(60))
        .build()
        .expect("valid config");

    let (tx, mut rx) = mpsc::unbounded_channel::<DeadLetter>();
    let _dl = bus
        .subscribe_dead_letters(move |dl: &DeadLetter, _bus: &EventBus| -> HandlerResult {
            tx.send(dl.clone()).expect("dead letter receiver alive");
            Ok(())
        })
        .expect("subscribe dead letters");
    let _slow = bus
        .subscribe_with_policy(
            |_: Slow, _bus: EventBus| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(())
            },
            bus.default_policy().with_timeout(Duration::from_millis(10)),
        )
        .expect("subscribe slow handler");

    bus.publish(Slow).await.expect("publish");

    let dead_letter = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("policy timeout must beat the 60s bus timeout")
        .expect("dead letter channel closed");
    assert!(
        dead_letter.error.to_string().contains("timed out after 10ms"),
        "unexpected error: {}",
        dead_letter.error
    );
    let timed_out = dead_letter
        .error
        .downcast_ref::<jaeb::HandlerTimedOut>()
        .expect("a timeout dead letter carries HandlerTimedOut");
    assert_eq!(timed_out.timeout(), Duration::from_millis(10));
    bus.shutdown().await.expect("shutdown");
}

#[tokio::test(start_paused = true)]
async fn longer_policy_timeout_overrides_shorter_bus_timeout() {
    let bus = EventBus::builder()
        .handler_timeout(Duration::from_millis(10))
        .build()
        .expect("valid config");

    let dead_letters = Arc::new(AtomicUsize::new(0));
    let _dl = bus
        .subscribe_dead_letters({
            let dead_letters = Arc::clone(&dead_letters);
            move |_: &DeadLetter, _bus: &EventBus| -> HandlerResult {
                dead_letters.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .expect("subscribe dead letters");
    let completed = Arc::new(AtomicUsize::new(0));
    let _slow = bus
        .subscribe_with_policy(
            {
                let completed = Arc::clone(&completed);
                move |_: Slow, _bus: EventBus| {
                    let completed = Arc::clone(&completed);
                    async move {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        completed.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                }
            },
            bus.default_policy().with_timeout(Duration::from_secs(1)),
        )
        .expect("subscribe slow handler");

    bus.publish(Slow).await.expect("publish");
    bus.shutdown().await.expect("shutdown");

    assert_eq!(completed.load(Ordering::SeqCst), 1, "1s policy timeout must beat the 10ms bus timeout");
    assert_eq!(dead_letters.load(Ordering::SeqCst), 0, "no HandlerTimedOut dead letter expected");
}

#[tokio::test]
async fn zero_policy_timeout_is_rejected() {
    let bus = EventBus::builder().build().expect("valid config");
    let err = bus
        .subscribe_with_policy(
            |_: Slow, _bus: EventBus| async { Ok(()) },
            SubscriptionPolicy::default().with_timeout(Duration::ZERO),
        )
        .expect_err("zero timeout must be rejected");
    assert!(
        matches!(
            err,
            jaeb::EventBusError::InvalidConfig {
                error: jaeb::ConfigError::ZeroHandlerTimeout,
                ..
            }
        ),
        "got {err:?}"
    );

    let err = EventBus::builder()
        .default_subscription_policy(SubscriptionPolicy::default().with_timeout(Duration::ZERO))
        .build()
        .expect_err("zero default-policy timeout must be rejected");
    assert!(
        matches!(
            err,
            jaeb::EventBusError::InvalidConfig {
                error: jaeb::ConfigError::ZeroHandlerTimeout,
                ..
            }
        ),
        "got {err:?}"
    );
}
